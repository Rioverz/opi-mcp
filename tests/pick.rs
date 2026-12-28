//! Calls that name no session: the server picks the held one, the one
//! open or the one free probe, and refuses a real choice with the list

mod common;

use std::time::Instant;

use common::{
    ANY_SESSION, BUSY_TEXT, CRASHES, HOLD_CHANGE, HOLD_LONG, Mcp, PROBE, QUIET, RAM, TARGET,
    TWO_PROBES, assert_argument_refused, count, held_bench, held_bench_with, id, is_busy,
    raw_image, send_into_the_hold, status, unnamed, unowned_session, until_unheld, url, write,
};
use opi_client::{Client, ClientError};
use opi_hub::HubServerTask;
use opi_protocol::{ErrorCode, ForceApproval, ProbeList, SessionId};
use serde_json::{Value, json};

/// Another opi-hub client, as GDB or a TUI would be
async fn other(hub: &HubServerTask) -> Client {
    common::client(&url(hub), "other").await
}

fn read() -> Value {
    json!({"address": RAM, "length": 4})
}

/// The hub's sessions as the server lists them
async fn sessions(mcp: &mut Mcp) -> Vec<Value> {
    mcp.ok("opi_session_list", json!({})).await["sessions"]
        .as_array()
        .unwrap()
        .clone()
}

/// A refused call's choice failure, with the argument it names
async fn choice(mcp: &mut Mcp, tool: &str, arguments: Value, argument: &str) -> Value {
    let refused = mcp.call(tool, arguments).await;
    assert!(refused.is_error(), "{tool}: {}", refused.0);
    let failure = refused.json();
    assert_eq!(failure["argument"], argument, "{failure}");
    assert_eq!(failure["action"], "fix_request", "{failure}");
    assert!(failure["candidates"].is_array(), "{failure}");
    failure
}

/// Second half of a choice message of the session pick
const GIVE: &str =
    "; give session_id, or opi_session_attach with probe; nothing was changed on opi-hub";

/// Selectors of the probes the hub lists
async fn selectors(client: &Client) -> Vec<String> {
    let listed = client.call::<ProbeList>(()).await.unwrap();
    listed
        .probes
        .into_iter()
        .map(|probe| probe.selector)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_probe_a_change_attaches_and_holds_it() {
    let (_hub, frames, mut mcp) = held_bench(&["success"]).await;
    mcp.ok("opi_memory_write", write()).await;
    let listed = sessions(&mut mcp).await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(
        listed[0]["controller"]["client_id"], "opi-mcp",
        "{listed:?}"
    );
    let sent = frames.sent();
    assert_eq!(count(&sent, "session.list"), 2, "{sent:?}");
    assert_eq!(count(&sent, "probe.list"), 1, "{sent:?}");
    assert_eq!(count(&sent, "session.attach"), 1, "{sent:?}");

    // Held now: no list, no attach, the same session
    let mark = frames.mark();
    mcp.ok("opi_memory_write", write()).await;
    assert_eq!(frames.since(mark), ["session.status", "debug.write_memory"]);
    assert_eq!(sessions(&mut mcp).await.len(), 1);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_probe_a_read_watches_and_a_later_change_acquires() {
    let (_hub, frames, mut mcp) = held_bench(&["success"]).await;
    mcp.ok("opi_memory_read", read()).await;
    let listed = sessions(&mut mcp).await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert!(listed[0]["controller"].is_null(), "{listed:?}");

    let mark = frames.mark();
    mcp.ok("opi_memory_write", write()).await;
    let sent = frames.since(mark);
    assert_eq!(
        sent,
        [
            "session.list",
            "session.acquire_control",
            "session.status",
            "debug.write_memory"
        ]
    );
    let listed = sessions(&mut mcp).await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(
        listed[0]["controller"]["client_id"], "opi-mcp",
        "{listed:?}"
    );
    // The own acquire event leaves the session held
    let acquired = |event: &Value| {
        event["method"] == "session.control_changed" && event["params"]["how"] == "acquire"
    };
    let (events, _) = mcp.events_until(acquired).await;
    assert!(events.iter().any(acquired), "{events:?}");
    let mark = frames.mark();
    mcp.ok("opi_memory_write", write()).await;
    assert_eq!(frames.since(mark), ["session.status", "debug.write_memory"]);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_probes_are_a_choice() {
    let (_hub, _frames, mut mcp) = held_bench(&TWO_PROBES).await;
    let failure = choice(&mut mcp, "opi_memory_write", write(), "session_id").await;
    let candidates = failure["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 2, "{failure}");
    assert_ne!(candidates[0]["selector"], candidates[1]["selector"]);
    assert!(candidates[0]["selector"].is_string(), "{failure}");

    let failure = choice(&mut mcp, "opi_session_attach", json!({}), "probe").await;
    assert_eq!(
        failure["candidates"].as_array().unwrap().len(),
        2,
        "{failure}"
    );
    assert!(sessions(&mut mcp).await.is_empty());
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_open_sessions_are_a_choice() {
    let (hub, _frames, mut mcp) = held_bench(&TWO_PROBES).await;
    let other = other(&hub).await;
    for selector in selectors(&other).await {
        other
            .attach_to_watch(&selector, Some(TARGET), None, None)
            .await
            .unwrap();
    }
    for (tool, arguments) in [("opi_memory_write", write()), ("opi_memory_read", read())] {
        let failure = choice(&mut mcp, tool, arguments, "session_id").await;
        let candidates = failure["candidates"].as_array().unwrap();
        assert_eq!(candidates.len(), 2, "{failure}");
        assert!(candidates[0]["session_id"].is_string(), "{failure}");
    }
    let listed = sessions(&mut mcp).await;
    assert_eq!(listed.len(), 2, "{listed:?}");
    assert!(listed.iter().all(|status| status["controller"].is_null()));
    other.close().await;
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_session_beats_a_listed_one() {
    let (hub, frames, mut mcp) = held_bench(&TWO_PROBES).await;
    let other = other(&hub).await;
    let probes = selectors(&other).await;
    let held = mcp
        .ok(
            "opi_session_attach",
            json!({"probe": probes[0], "target": TARGET}),
        )
        .await;
    other
        .attach(&probes[1], Some(TARGET), None, false, None)
        .await
        .unwrap();

    let mark = frames.mark();
    mcp.ok("opi_memory_write", write()).await;
    let data = mcp.ok("opi_memory_read", read()).await;
    assert_eq!(data["data"], "a1b2c3d4", "{data}");
    assert_eq!(
        frames.since(mark),
        ["session.status", "debug.write_memory", "debug.read_memory"]
    );
    let named = json!({"session_id": held["status"]["session_id"], "address": RAM, "length": 4});
    assert_eq!(mcp.ok("opi_memory_read", named).await["data"], "a1b2c3d4");
    other.close().await;
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn someone_elses_session_reads_but_does_not_change() {
    let (hub, frames, mut mcp) = held_bench(&["success"]).await;
    let other = other(&hub).await;
    let (session, _) = other
        .attach(PROBE, Some(TARGET), None, false, None)
        .await
        .unwrap();
    let session = session.id().to_string();
    mcp.ok("opi_memory_read", read()).await;

    let mark = frames.mark();
    let failure = choice(&mut mcp, "opi_memory_write", write(), "session_id").await;
    assert_eq!(frames.since(mark), ["session.list", "probe.list"]);
    let candidates = failure["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 2, "{failure}");
    assert_eq!(candidates[0]["session_id"], session, "{failure}");
    assert_eq!(candidates[0]["controller"], "other", "{failure}");
    assert_eq!(candidates[1]["selector"], PROBE, "{failure}");
    assert_eq!(candidates[1]["session_id"], session, "{failure}");
    other.close().await;
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_stops_at_another_clients_session_and_attaches_no_free_probe() {
    let dir = tempfile::tempdir().unwrap();
    let image = raw_image(dir.path());
    let (hub, frames, mut mcp) =
        held_bench_with(&TWO_PROBES, |url| Mcp::reading(url, &[dir.path()])).await;
    let other = other(&hub).await;
    let probes = selectors(&other).await;
    let (session, _) = other
        .attach(&probes[0], Some(TARGET), None, false, None)
        .await
        .unwrap();
    let session = session.id().to_string();
    // First call connects, so the marks see only the pick
    assert_eq!(sessions(&mut mcp).await.len(), 1);

    let mut flash = unnamed("opi_flash_program", 0);
    flash["path"] = json!(image);
    for (tool, arguments) in [("opi_memory_write", write()), ("opi_flash_program", flash)] {
        let mark = frames.mark();
        let failure = choice(&mut mcp, tool, arguments, "session_id").await;
        assert_eq!(frames.since(mark), ["session.list", "probe.list"], "{tool}");
        assert_eq!(
            failure["message"],
            format!("1 session is held by another client and 2 probes listed, 1 free{GIVE}"),
            "{failure}"
        );
        let candidates = failure["candidates"].as_array().unwrap();
        assert_eq!(candidates.len(), 3, "{failure}");
        assert_eq!(candidates[0]["session_id"], session, "{failure}");
        assert_eq!(candidates[0]["controller"], "other", "{failure}");
        assert_eq!(candidates[1]["selector"], probes[0], "{failure}");
        assert_eq!(candidates[2]["selector"], probes[1], "{failure}");
        assert!(candidates[2]["session_id"].is_null(), "{failure}");
        assert_eq!(candidates[2]["attaching"], false, "{failure}");
    }

    // A read still runs on the session another client controls
    let mark = frames.mark();
    mcp.ok("opi_memory_read", read()).await;
    assert_eq!(frames.since(mark), ["session.list", "debug.read_memory"]);
    assert_eq!(sessions(&mut mcp).await.len(), 1);
    other.close().await;
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_stops_at_another_clients_session_and_leaves_a_free_one_alone() {
    let (hub, frames, mut mcp) = held_bench(&TWO_PROBES).await;
    let other = other(&hub).await;
    let probes = selectors(&other).await;
    let (controlled, _) = other
        .attach(&probes[0], Some(TARGET), None, false, None)
        .await
        .unwrap();
    let controlled = controlled.id().to_string();
    let (free, _) = other
        .attach_to_watch(&probes[1], Some(TARGET), None, None)
        .await
        .unwrap();
    let free = free.id();
    // First call connects, so the mark sees only the pick
    assert_eq!(sessions(&mut mcp).await.len(), 2);

    let mark = frames.mark();
    let failure = choice(&mut mcp, "opi_memory_write", write(), "session_id").await;
    assert_eq!(frames.since(mark), ["session.list", "probe.list"]);
    assert_eq!(
        failure["message"],
        format!(
            "1 session is held by another client and 1 session is open and 2 probes listed, \
             none free{GIVE}"
        ),
        "{failure}"
    );
    let candidates = failure["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 4, "{failure}");
    assert_eq!(candidates[0]["session_id"], controlled, "{failure}");
    assert_eq!(candidates[1]["session_id"], id(free), "{failure}");
    assert!(candidates[1]["controller"].is_null(), "{failure}");
    let listed = status(&mut mcp, free).await;
    assert!(listed["controller"].is_null(), "{listed}");
    other.close().await;
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_drop_a_change_runs_without_taking_control_back() {
    let (_hub, frames, mut mcp) = held_bench(&["success"]).await;
    mcp.ok("opi_memory_write", write()).await;
    let session: SessionId =
        serde_json::from_value(sessions(&mut mcp).await[0]["session_id"].clone()).unwrap();
    // A read the drop cuts off is sent once more on a new connection
    frames.drop_on("debug.read_memory", &id(session));
    mcp.ok("opi_memory_read", read()).await;
    until_unheld(&mut mcp, session).await;

    let mark = frames.mark();
    mcp.ok("opi_memory_write", write()).await;
    let sent = frames.since(mark);
    assert_eq!(count(&sent, "session.acquire_control"), 0, "{sent:?}");
    assert_eq!(count(&sent, "debug.write_memory"), 1, "{sent:?}");
    let listed = sessions(&mut mcp).await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert!(listed[0]["controller"].is_null(), "{listed:?}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_calls_without_an_id_pick_once() {
    let (_hub, frames, mut mcp) = held_bench(&["success"]).await;
    // The first write is still running when the second picks
    frames.hold("debug.write_memory", ANY_SESSION, HOLD_CHANGE);
    let first = mcp.send_call("opi_memory_write", write()).await;
    frames.until_sent(0, "debug.write_memory").await;
    let second = mcp.call("opi_memory_write", write()).await;
    assert!(is_busy(&second), "{}", second.0);
    assert_eq!(
        second.json()["message"],
        format!("opi_memory_write{BUSY_TEXT}"),
        "{}",
        second.0
    );
    let answer = mcp.call_answer(first, "opi_memory_write").await;
    assert!(!answer.is_error(), "{}", answer.0);
    assert_eq!(count(&frames.sent(), "session.attach"), 1);
    assert_eq!(count(&frames.sent(), "debug.write_memory"), 1);
    assert_eq!(sessions(&mut mcp).await.len(), 1);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_call_waits_for_the_first_attach() {
    let (_hub, frames, mut mcp) = held_bench(&["success"]).await;
    frames.hold("session.attach", "", HOLD_CHANGE);
    let started = Instant::now();
    let first = mcp.send_call("opi_memory_write", write()).await;
    frames.until_sent(0, "session.attach").await;
    let mark = frames.mark();
    let second = mcp.send_call("opi_memory_read", read()).await;
    tokio::time::sleep(QUIET).await;
    assert!(
        started.elapsed() < HOLD_CHANGE,
        "the wait outlasted the hold"
    );
    assert!(frames.since(mark).is_empty(), "{:?}", frames.sent());

    let answer = mcp.call_answer(first, "opi_memory_write").await;
    assert!(!answer.is_error(), "{}", answer.0);
    assert!(started.elapsed() >= HOLD_CHANGE);
    let answer = mcp.call_answer(second, "opi_memory_read").await;
    assert!(!answer.is_error(), "{}", answer.0);
    let mut sent = frames.since(mark);
    sent.sort();
    assert_eq!(
        sent,
        ["debug.read_memory", "debug.write_memory", "session.status"]
    );
    assert_eq!(sessions(&mut mcp).await.len(), 1);
    frames.release();
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_attach_keeps_the_hub_answer_and_its_own_step() {
    let (hub, _frames, mut mcp) = held_bench(&["attach-locked"]).await;
    let other = other(&hub).await;
    let probe = &selectors(&other).await[0];
    let Err(ClientError::Hub { code, data, .. }) =
        other.attach(probe, None, None, false, None).await
    else {
        panic!("the Hub attached a chip it cannot name");
    };
    let refused = mcp.call("opi_memory_write", write()).await;
    assert!(refused.is_error(), "{}", refused.0);
    let failure = refused.json();
    assert_eq!(failure["code"], code.code(), "{failure}");
    assert_eq!(failure["data"], json!(data), "{failure}");
    // A locked chip is no detection failure, so naming a target would not help
    assert!(failure.get("note").is_none(), "{failure}");
    assert!(failure["next_step"].is_string(), "{failure}");
    assert!(sessions(&mut mcp).await.is_empty());
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_named_session_sends_no_list() {
    let (hub, frames, mut mcp) = held_bench(&["success"]).await;
    // Not held here, so a pick would list before it found the session
    let session = &id(unowned_session(&url(&hub)).await);
    let mark = frames.mark();
    mcp.ok(
        "opi_memory_write",
        json!({"session_id": session, "address": RAM, "data": "a1b2c3d4"}),
    )
    .await;
    mcp.ok(
        "opi_memory_read",
        json!({"session_id": session, "address": RAM, "length": 4}),
    )
    .await;
    // The first call connects, so the handshake is sent too
    let sent = frames.since(mark);
    assert_eq!(count(&sent, "session.list"), 0, "{sent:?}");
    assert_eq!(count(&sent, "probe.list"), 0, "{sent:?}");
    assert_eq!(count(&sent, "session.attach"), 0, "{sent:?}");
    assert_eq!(count(&sent, "debug.write_memory"), 1, "{sent:?}");
    assert_eq!(count(&sent, "debug.read_memory"), 1, "{sent:?}");
    let listed = sessions(&mut mcp).await;
    assert!(listed[0]["controller"].is_null(), "{listed:?}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_forced_away_is_picked_no_more() {
    let (hub, frames, mut mcp) = held_bench(&["success"]).await;
    mcp.ok("opi_memory_write", write()).await;
    let session = sessions(&mut mcp).await[0]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let other = other(&hub).await;
    let forced = other.session(serde_json::from_value(json!(session)).unwrap());
    forced
        .force_control(ForceApproval::Interactive, "a test takes over")
        .await
        .unwrap();
    // The event path: the held id is forgotten when the feed has it
    mcp.events_until(|event| {
        event["method"] == "session.control_changed"
            && event["params"]["how"] == "force"
            && event["params"]["session_id"] == session.as_str()
    })
    .await;

    let mark = frames.mark();
    let failure = choice(&mut mcp, "opi_memory_write", write(), "session_id").await;
    assert_eq!(frames.since(mark), ["session.list", "probe.list"]);
    assert_eq!(failure["candidates"][0]["session_id"], session, "{failure}");
    assert_eq!(failure["candidates"][0]["controller"], "other", "{failure}");

    // Free again, the next change acquires it
    forced.release_control().await.unwrap();
    let mark = frames.mark();
    mcp.ok("opi_memory_write", write()).await;
    assert_eq!(
        frames.since(mark),
        [
            "session.list",
            "session.acquire_control",
            "session.status",
            "debug.write_memory"
        ]
    );
    other.close().await;
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_worker_forgets_the_session_and_a_detached_one_is_never_picked() {
    // No restart budget, so the lost worker leaves the session detached
    let (_hub, frames, mut mcp) = held_bench(&CRASHES).await;
    mcp.ok("opi_memory_write", write()).await;
    let session = sessions(&mut mcp).await[0]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let lost = mcp.call("opi_memory_read", read()).await;
    assert!(lost.is_error(), "{}", lost.0);
    mcp.events_until(|event| {
        event["method"] == "session.control_changed" && event["params"]["how"] == "loss"
    })
    .await;
    let listed = sessions(&mut mcp).await;
    assert_eq!(listed[0]["run_state"], "detached", "{listed:?}");

    // The detached session freed its probe, so the pick attaches it anew
    let mark = frames.mark();
    mcp.ok("opi_memory_write", write()).await;
    assert_eq!(
        frames.since(mark),
        [
            "session.list",
            "probe.list",
            "session.attach",
            "session.status",
            "debug.write_memory"
        ]
    );
    // Attach ended the detached record, only the new one is listed
    let listed = sessions(&mut mcp).await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_ne!(listed[0]["session_id"], session.as_str(), "{listed:?}");
    assert_eq!(listed[0]["run_state"], "running", "{listed:?}");
    assert_eq!(
        listed[0]["controller"]["client_id"], "opi-mcp",
        "{listed:?}"
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_acquired_by_the_pick_is_held_for_the_next_change() {
    let (_hub, frames, mut mcp) = held_bench(&["success"]).await;
    mcp.ok("opi_memory_read", read()).await;
    mcp.ok("opi_memory_write", write()).await;

    // Held since the acquire, so the next change sends no list
    let mark = frames.mark();
    mcp.ok("opi_memory_write", write()).await;
    assert_eq!(frames.since(mark), ["session.status", "debug.write_memory"]);
    let listed = sessions(&mut mcp).await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(
        listed[0]["controller"]["client_id"], "opi-mcp",
        "{listed:?}"
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_pick_of_debug_halt_sends_nothing() {
    common::pick_cancel_sends_nothing("opi_debug_halt").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_pick_of_register_read_sends_nothing() {
    common::pick_cancel_sends_nothing("opi_register_read").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_pick_of_memory_read_sends_nothing() {
    common::pick_cancel_sends_nothing("opi_memory_read").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_pick_of_memory_write_sends_nothing() {
    common::pick_cancel_sends_nothing("opi_memory_write").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_pick_of_flash_program_sends_nothing() {
    common::pick_cancel_sends_nothing("opi_flash_program").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_pick_of_breakpoint_set_sends_nothing() {
    common::pick_cancel_sends_nothing("opi_breakpoint_set").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_pick_of_debug_stop_reason_sends_nothing() {
    common::pick_cancel_sends_nothing("opi_debug_stop_reason").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_pick_lets_go_of_the_pick_lock() {
    let (mut rig, _) = common::picking("opi_debug_halt").await;
    rig.frames.hold_once("session.list", "", HOLD_LONG);
    let (_, first) =
        send_into_the_hold(&mut rig, "opi_debug_halt", json!({}), "session.list").await;
    rig.mcp.cancel(first).await;
    // A send during the held list proves the lock was let go
    let started = Instant::now();
    let (_, second) =
        send_into_the_hold(&mut rig, "opi_debug_halt", json!({}), "session.list").await;
    let elapsed = started.elapsed();
    assert!(elapsed < QUIET, "second list sent after {elapsed:?}");
    rig.frames.release();
    let answer = rig.mcp.call_answer(second, "opi_debug_halt").await;
    assert!(!answer.is_error(), "{}", answer.0);
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_acquire_of_the_pick_sends_no_halt() {
    let (mut rig, _) = common::picking("opi_debug_halt").await;
    // The acquire names the unowned session the pick finds
    let session = rig.session.clone();
    rig.frames
        .hold_once("session.acquire_control", &session, HOLD_CHANGE);
    let waiting = common::cancel_in_the_hold(
        &mut rig,
        "opi_debug_halt",
        json!({}),
        "session.acquire_control",
    )
    .await;
    common::next_read_on_time_and_no_answer(&mut rig, "opi_debug_halt", waiting, Instant::now())
        .await;
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_probe_list_of_an_attach_attaches_nothing() {
    let (rig, hub_url) = common::unpicked(&[]).await;
    common::cancel_in_a_held_pick(rig, &hub_url, "opi_session_attach", json!({}), "probe.list")
        .await;
}

/// The clock the speed tests ask for
const ASKED_KHZ: u32 = 4000;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_attach_sends_the_asked_speed_and_answers_it() {
    let (_hub, frames, mut mcp) = held_bench(&["success"]).await;
    let mark = frames.mark();
    let attached = mcp
        .ok(
            "opi_session_attach",
            json!({"target": TARGET, "speed_khz": ASKED_KHZ}),
        )
        .await;
    let sent = frames.params_since(mark, "session.attach");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["speed_khz"], ASKED_KHZ, "{sent:?}");
    assert_eq!(attached["status"]["speed_khz"], ASKED_KHZ, "{attached}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_attach_without_a_speed_sends_no_speed_member() {
    let (_hub, frames, mut mcp) = held_bench(&["success"]).await;
    let mark = frames.mark();
    mcp.ok("opi_session_attach", json!({"target": TARGET}))
        .await;
    let sent = frames.params_since(mark, "session.attach");
    assert_eq!(sent.len(), 1, "{sent:?}");
    // Params read, so the absent member below is not a missing object
    assert_eq!(sent[0]["target"], TARGET, "{sent:?}");
    assert!(sent[0].get("speed_khz").is_none(), "{sent:?}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_speed_the_hub_or_the_arguments_refuse_holds_no_session() {
    let (_hub, frames, mut mcp) = held_bench(&["success"]).await;
    let refused = mcp
        .call(
            "opi_session_attach",
            json!({"target": TARGET, "speed_khz": 0}),
        )
        .await;
    assert!(refused.is_error(), "{}", refused.0);
    let failure = refused.json();
    assert_eq!(
        failure["code"],
        ErrorCode::InvalidParams.code(),
        "{failure}"
    );
    assert!(sessions(&mut mcp).await.is_empty());

    let mark = frames.mark();
    let refused = mcp
        .call(
            "opi_session_attach",
            json!({"target": TARGET, "speed_khz": "4000"}),
        )
        .await;
    assert_argument_refused(&refused, "speed_khz");
    assert_eq!(count(&frames.since(mark), "session.attach"), 0);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_speed_the_probe_refuses_is_the_hubs_error_and_holds_no_session() {
    let (_hub, _frames, mut mcp) = held_bench(&["refuses-speed"]).await;
    let refused = mcp
        .call("opi_session_attach", json!({"speed_khz": ASKED_KHZ}))
        .await;
    assert!(refused.is_error(), "{}", refused.0);
    let failure = refused.json();
    assert_eq!(
        failure["code"],
        ErrorCode::DetectionFailed.code(),
        "{failure}"
    );
    assert_eq!(failure["data"]["code"], "unsupported_speed", "{failure}");
    assert!(sessions(&mut mcp).await.is_empty());
    assert!(mcp.close().await.success());
}
