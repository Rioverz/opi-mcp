//! Semihosting text of the firmware, read as an observer

mod common;

use std::time::Duration;

use common::{
    ANSWER_BOUND, HELD_READ_MS, Mcp, NOTHING_SENT, POLL, PROBE, Rig, TARGET,
    assert_argument_refused, attach, attached, client, count, dead_url, held_bench,
    held_bench_with, id, output_schemas, refused, rtt_hub, rtt_rig_unattached, scripted_session,
    status, tool_named, unanswered, until_closed, url,
};
use opi_client::Session;
use opi_protocol::{RttFrom, RttFromWord, RttReadLimit, RttWaitMs, SemihostingText};
use serde_json::{Value, json};
use tokio::time::Instant;

const TOOL: &str = "opi_semihosting_read";
const READ: &str = "semihosting.read";
const CONSOLE: [&str; 1] = ["semihosting-console"];
const TWO_CONSOLES: [&str; 3] = [
    "success",
    "--scripted-probes",
    "semihosting-console,semihosting-console",
];
/// All the scripted firmware prints, each stream in one run
const STDOUT: &str = "WRITE0 text\nokto stdout\n";
const STDERR: &str = "to stderr\n";
const STDOUT_END: u64 = 24;
const TEXT_END: u64 = 34;
/// Read long enough for the script to reach its exit
const EXIT_WAIT_MS: u64 = 2000;
/// Another tool's answer while a read waits
const FREE_BOUND: Duration = Duration::from_millis(1500);
/// Queued read of 500 ms, its read floor and margin
const QUEUED_BOUND: Duration = Duration::from_millis(1800);
/// Longest hub wait of a read without `idle_ms`
const CAPPED_WAIT_MS: u64 = 1000;
/// One capped hub wait and margin, far below the timeout
const EXIT_SEEN_BOUND: Duration = Duration::from_millis(CAPPED_WAIT_MS + 500);
/// Idle wait of a read that gets no text, so it holds to its timeout
/// even with the exit known
const HOLD_IDLE_MS: u64 = 200;
/// Reads after a reset to reach the new run's exit, one per stream and spare
const READS_TO_THE_NEW_EXIT: usize = 4;
const LONG_TIMEOUT_MS: u64 = 25_000;
/// Offset far past the text
const PAST_THE_TEXT: u64 = 1 << 20;
const OFF: &str = "semihosting is off for this session";
const OFF_STEP: &str = "semihosting is set when a session starts: opi_session_detach (this ends \
     the session for every client), then opi_session_attach with semihosting true, then \
     opi_debug_reset";
/// Note of a read whose session is gone
const REATTACH: &str = "opi_session_attach with semihosting true, then opi_debug_reset, then this \
     tool with the new session_id";
const IN_SESSION: i64 = -32012;
const INVALID_PARAMS: i64 = -32602;

/// Rig on a hub that polls the console, attached with the option
async fn console() -> Rig {
    let mut rig = rtt_rig_unattached(&CONSOLE, &[]).await;
    rig.session = attached(&mut rig.mcp, json!({"semihosting": true})).await;
    rig
}

fn args(session: &str, extra: &Value) -> Value {
    common::merged(json!({"session_id": session}), extra)
}

async fn read(mcp: &mut Mcp, session: &str, extra: &Value) -> Value {
    mcp.ok(TOOL, args(session, extra)).await
}

async fn failure(mcp: &mut Mcp, arguments: Value) -> Value {
    let result = mcp.call(TOOL, arguments).await;
    assert!(result.is_error(), "{}", result.0);
    result.json()
}

fn next_read() -> Value {
    json!({"timeout_ms": EXIT_WAIT_MS})
}

/// Both streams and the exit, read with two calls
async fn drained(mcp: &mut Mcp, session: &str) -> (Value, Value) {
    let out = read(mcp, session, &next_read()).await;
    let err = read(mcp, session, &next_read()).await;
    assert_eq!(err["next"], TEXT_END, "{err}");
    (out, err)
}

/// What the hub has now, asked past the server
async fn hub_text(session: &Session<'_>) -> SemihostingText {
    session
        .semihosting_read(
            RttFrom::Word(RttFromWord::Latest),
            RttReadLimit::new(1).unwrap(),
            RttWaitMs::new(0).unwrap(),
            None,
        )
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_answer_holds_one_stream_and_the_next_goes_on_after_it() {
    let mut rig = console().await;
    let (out, err) = drained(&mut rig.mcp, &rig.session).await;
    assert_eq!(out["text"], STDOUT, "{out}");
    assert_eq!(out["stream"], "stdout", "{out}");
    assert_eq!(out["next"], STDOUT_END, "{out}");
    assert_eq!(out["lost"], 0, "{out}");
    assert_eq!(out["stopped"], "epoch", "{out}");
    assert_eq!(
        err,
        json!({
            "text": STDERR,
            "stream": "stderr",
            "next": TEXT_END,
            "lost": 0,
            "unsupported": 3,
            "exit": {"success": true},
            "stopped": "timeout",
        })
    );
    let stop = json!({"session_id": rig.session});
    let stop = rig.mcp.ok("opi_debug_stop_reason", stop).await;
    assert_eq!(stop["halted"], true, "{stop}");
    assert_eq!(stop["stop_reason"], "semihosting_exit", "{stop}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn from_picks_the_start_and_next_follows_the_last_answer() {
    let mut rig = console().await;
    drained(&mut rig.mcp, &rig.session).await;
    let quick = 300;
    for (from, text, stream, next) in [
        (json!("oldest"), STDOUT, "stdout", STDOUT_END),
        (json!("next"), STDERR, "stderr", TEXT_END),
        (json!(12), &STDOUT[12..], "stdout", STDOUT_END),
        (json!(0), STDOUT, "stdout", STDOUT_END),
        (json!("latest"), "", "stderr", TEXT_END),
        (json!("next"), "", "stderr", TEXT_END),
    ] {
        let extra = json!({"from": from, "timeout_ms": quick});
        let answer = read(&mut rig.mcp, &rig.session, &extra).await;
        assert_eq!(answer["text"], text, "{from}: {answer}");
        assert_eq!(answer["stream"], stream, "{from}: {answer}");
        assert_eq!(answer["next"], next, "{from}: {answer}");
    }
    assert!(rig.mcp.close().await.success());
}

/// The exit is known but text is left, so the call must not end on it
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn text_past_max_bytes_is_left_for_the_next_call_even_after_the_exit() {
    let mut rig = console().await;
    drained(&mut rig.mcp, &rig.session).await;
    for (from, text, next) in [
        (json!("oldest"), "WRIT", 4),
        (json!("next"), "E0 t", 8),
        (json!(STDOUT_END), "to s", 28),
    ] {
        let extra = json!({"from": from, "max_bytes": 4, "timeout_ms": 1000});
        let answer = read(&mut rig.mcp, &rig.session, &extra).await;
        assert_eq!(answer["text"], text, "{answer}");
        assert_eq!(answer["next"], next, "{answer}");
        assert_eq!(answer["stopped"], "bytes", "{answer}");
        assert_eq!(answer["exit"]["success"], true, "{answer}");
    }
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_wait_ends_the_read_and_a_long_one_ends_at_the_exit() {
    let mut rig = console().await;
    drained(&mut rig.mcp, &rig.session).await;
    let started = Instant::now();
    let extra = json!({"from": STDOUT_END, "timeout_ms": LONG_TIMEOUT_MS, "idle_ms": 200});
    let mark = rig.frames.mark();
    let answer = read(&mut rig.mcp, &rig.session, &extra).await;
    // With idle_ms each hub wait runs past the cap
    for sent in rig.frames.params_since(mark, READ) {
        assert!(sent["wait_ms"].as_u64().unwrap() > CAPPED_WAIT_MS, "{sent}");
    }
    assert_eq!(answer["stopped"], "idle", "{answer}");
    assert_eq!(answer["text"], STDERR, "{answer}");
    assert!(started.elapsed() < FREE_BOUND, "{:?}", started.elapsed());

    // No text comes after the exit, the call ends with its hub read
    let started = Instant::now();
    let extra = json!({"timeout_ms": LONG_TIMEOUT_MS});
    let mark = rig.frames.mark();
    let answer = read(&mut rig.mcp, &rig.session, &extra).await;
    let took = started.elapsed();
    // Without idle_ms each hub wait is capped, so the exit shows soon
    for sent in rig.frames.params_since(mark, READ) {
        assert!(
            sent["wait_ms"].as_u64().unwrap() <= CAPPED_WAIT_MS,
            "{sent}"
        );
    }
    assert_eq!(answer["text"], "", "{answer}");
    assert_eq!(answer["exit"]["success"], true, "{answer}");
    assert!(took < EXIT_SEEN_BOUND, "{took:?}");
    assert!(rig.mcp.close().await.success());
}

/// Hub that reads the core only when asked, so the exit stays unread
///
/// Its replies all claim the time ran out, as after a full hub wait
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_read_never_joins_two_streams_and_keeps_its_limit() {
    let (hub, frames, mut mcp) = held_bench(&CONSOLE).await;
    let session = attached(&mut mcp, json!({"semihosting": true})).await;
    let observer = client(&url(&hub), "observer").await;
    let watched = observer.session(session.parse().unwrap());
    let start = Instant::now();
    loop {
        let now = hub_text(&watched).await;
        assert!(now.exit.is_none(), "{now:?}");
        if now.next == TEXT_END {
            break;
        }
        assert!(start.elapsed() < ANSWER_BOUND, "{now:?}");
        mcp.ok("opi_session_list", json!({})).await;
        tokio::time::sleep(POLL).await;
    }
    frames.answer_with(READ, &session, Value::Null, "stopped", json!("timeout"));

    let mark = frames.mark();
    let out = read(&mut mcp, &session, &json!({"timeout_ms": 3000})).await;
    assert!(count(&frames.since(mark), READ) >= 2);
    assert_eq!(out["text"], STDOUT, "{out}");
    assert_eq!(out["stream"], "stdout", "{out}");
    assert_eq!(out["next"], STDOUT_END, "{out}");
    assert_eq!(out["stopped"], "epoch", "{out}");
    assert!(out.get("exit").is_none(), "{out}");
    let err = read(&mut mcp, &session, &json!({"timeout_ms": 500})).await;
    assert_eq!(err["text"], STDERR, "{err}");
    assert_eq!(err["stream"], "stderr", "{err}");
    assert_eq!(err["next"], TEXT_END, "{err}");

    for from in [json!("oldest"), json!(0)] {
        let extra = json!({"from": from, "max_bytes": 4, "timeout_ms": 1000});
        let answer = read(&mut mcp, &session, &extra).await;
        assert_eq!(answer["text"], "WRIT", "{from}: {answer}");
        assert_eq!(answer["next"], 4, "{from}: {answer}");
    }
    observer.close().await;
    assert!(mcp.close().await.success());
}

/// The script is shorter than the hub's ring, so the relay sets it
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lost_bytes_and_an_unknown_stop_word_come_through() {
    let mut rig = console().await;
    drained(&mut rig.mcp, &rig.session).await;
    rig.frames
        .answer_with(READ, &rig.session, Value::Null, "lost", json!(5));
    let extra = json!({"from": "oldest", "timeout_ms": 1000});
    let answer = read(&mut rig.mcp, &rig.session, &extra).await;
    assert_eq!(answer["lost"], 5, "{answer}");
    assert_eq!(answer["text"], STDOUT, "{answer}");
    assert!(rig.mcp.close().await.success());

    let mut rig = console().await;
    drained(&mut rig.mcp, &rig.session).await;
    rig.frames
        .answer_with(READ, &rig.session, Value::Null, "stopped", json!("later"));
    let mark = rig.frames.mark();
    let answer = read(&mut rig.mcp, &rig.session, &extra).await;
    assert_eq!(answer["stopped"], "later", "{answer}");
    assert_eq!(count(&rig.frames.since(mark), READ), 1);
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_without_the_option_says_how_to_attach_with_it() {
    let hub = rtt_hub(&CONSOLE).await;
    let owner = client(&url(&hub), "owner").await;
    let held = scripted_session(&owner).await;
    let session = id(held.id());
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;

    let read = failure(&mut mcp, args(&session, &json!({"timeout_ms": 500}))).await;
    assert_eq!(read["code"], INVALID_PARAMS, "{read}");
    assert_eq!(read["message"], OFF, "{read}");
    assert_eq!(read["next_step"], OFF_STEP, "{read}");
    // The attach holds, so the hub refuses it before any check of the option
    let joined = attach_with_the_option(&mut mcp).await;
    assert_eq!(joined["code"], IN_SESSION, "{joined}");
    assert_eq!(joined["reason"], "probe_in_session", "{joined}");
    owner.close().await;
    assert!(mcp.close().await.success());
}

async fn attach_with_the_option(mcp: &mut Mcp) -> Value {
    let joining = json!({"probe": PROBE, "target": TARGET, "semihosting": true});
    let joined = mcp.call("opi_session_attach", joining).await;
    assert!(joined.is_error(), "{}", joined.0);
    joined.json()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn while_another_client_holds_control_each_step_names_the_holder_or_the_way_on() {
    let hub = rtt_hub(&CONSOLE).await;
    let owner = client(&url(&hub), "owner").await;
    let held = scripted_session(&owner).await;
    let session = id(held.id());
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;

    let joined = attach_with_the_option(&mut mcp).await;
    assert_eq!(joined["reason"], "probe_in_session", "{joined}");
    let acquire = mcp
        .call("opi_session_acquire", json!({"session_id": session}))
        .await;
    assert!(acquire.is_error(), "{}", acquire.0);
    assert_eq!(
        acquire.json()["data"]["holder"]["client_id"],
        "owner",
        "{}",
        acquire.0
    );
    let refused = failure(&mut mcp, args(&session, &json!({"timeout_ms": 500}))).await;
    assert_eq!(refused["next_step"], OFF_STEP, "{refused}");
    let detach = mcp
        .call("opi_session_detach", json!({"session_id": session}))
        .await;
    assert!(
        detach.is_error(),
        "a client without control detached: {}",
        detach.0
    );
    let detach = detach.json();
    assert_eq!(detach["data"]["holder"]["client_id"], "owner", "{detach}");
    assert!(
        detach["next_step"]
            .as_str()
            .is_some_and(|step| step.contains("opi_session_list")),
        "{detach}"
    );
    held.detach().await.unwrap();
    let on = attached(&mut mcp, json!({"semihosting": true})).await;
    assert_ne!(on, session);
    let text = read(&mut mcp, &on, &next_read()).await;
    assert_eq!(text["text"], STDOUT, "{text}");
    owner.close().await;
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_the_holder_lets_go_the_steps_lead_to_a_session_that_serves_the_text() {
    let hub = rtt_hub(&CONSOLE).await;
    let owner = client(&url(&hub), "owner").await;
    let held = scripted_session(&owner).await;
    let session = id(held.id());
    held.release_control().await.unwrap();
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;

    let joined = attach_with_the_option(&mut mcp).await;
    assert_eq!(joined["reason"], "probe_in_session", "{joined}");
    mcp.ok("opi_session_acquire", json!({"session_id": session}))
        .await;
    let refused = failure(&mut mcp, args(&session, &json!({"timeout_ms": 500}))).await;
    assert_eq!(refused["next_step"], OFF_STEP, "{refused}");
    mcp.ok("opi_session_detach", json!({"session_id": session}))
        .await;
    // At once after the detach, with no wait for the old worker
    let on = attached(&mut mcp, json!({"semihosting": true})).await;
    assert_ne!(on, session);
    let text = read(&mut mcp, &on, &next_read()).await;
    assert_eq!(text["text"], STDOUT, "{text}");
    let gone = failure(&mut mcp, args(&session, &json!({"timeout_ms": 500}))).await;
    assert_eq!(gone["note"], REATTACH, "{gone}");
    owner.close().await;
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn any_other_refusal_has_no_step_about_the_option() {
    let mut rig = console().await;
    drained(&mut rig.mcp, &rig.session).await;
    let past = json!({"from": PAST_THE_TEXT, "timeout_ms": 500});
    let refusal = failure(&mut rig.mcp, args(&rig.session, &past)).await;
    assert_eq!(refusal["code"], INVALID_PARAMS, "{refusal}");
    assert_ne!(refusal["message"], OFF, "{refusal}");
    assert!(!refusal["next_step"].to_string().contains("semihosting"));

    // The refused start is not kept
    let next = read(&mut rig.mcp, &rig.session, &json!({"timeout_ms": 300})).await;
    assert_eq!(next["next"], TEXT_END, "{next}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_argument_is_named_and_never_sent() {
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;
    for (bad, name) in [
        (json!({"timeout_ms": 0}), "timeout_ms"),
        (json!({}), "timeout_ms"),
        (json!({"timeout_ms": 500, "max_bytes": 0}), "max_bytes"),
        (
            json!({"timeout_ms": 500, "max_bytes": 1 << 30}),
            "max_bytes",
        ),
        (json!({"timeout_ms": 500, "idle_ms": 0}), "idle_ms"),
        (json!({"timeout_ms": 500, "idle_ms": 501}), "idle_ms"),
        (json!({"timeout_ms": 500, "channel": 0}), "channel"),
    ] {
        refused(&mut mcp, TOOL, bad.clone(), name, NOTHING_SENT).await;
        let failure = failure(&mut mcp, bad).await;
        assert_ne!(failure["next_step"], OFF_STEP, "{failure}");
    }
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_true_semihosting_argument_reaches_the_hub() {
    let mut rig = rtt_rig_unattached(&CONSOLE, &[]).await;
    for (options, sent) in [
        (json!({}), None),
        (json!({"semihosting": false}), None),
        (json!({"semihosting": true}), Some(true)),
    ] {
        let mark = rig.frames.mark();
        let answer = attach(&mut rig.mcp, options.clone()).await;
        let attaches = rig.frames.params_since(mark, "session.attach");
        assert_eq!(attaches.len(), 1, "{options}");
        let given = attaches[0].get("semihosting").and_then(Value::as_bool);
        assert_eq!(given, sent, "{options}");
        let session = json!({"session_id": common::attached_id(&answer)});
        rig.mcp.ok("opi_session_detach", session).await;
    }
    assert!(rig.mcp.close().await.success());
}

/// A session this read opened could never serve it
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_no_session_open_it_attaches_nothing_and_says_how_to() {
    let mut rig = rtt_rig_unattached(&CONSOLE, &[]).await;
    let result = rig.mcp.call(TOOL, json!({"timeout_ms": 500})).await;
    assert_argument_refused(&result, "session_id");
    let told = result.text();
    for part in ["opi_session_attach", "semihosting"] {
        assert!(told.contains(part), "{part:?} not in {told}");
    }
    let sent = rig.frames.sent();
    assert_eq!(count(&sent, "session.attach"), 0, "{sent:?}");
    assert_eq!(count(&sent, READ), 0, "{sent:?}");

    // The right attach is free, and the one open session is picked
    attached(&mut rig.mcp, json!({"semihosting": true})).await;
    let answer = rig.mcp.ok(TOOL, next_read()).await;
    assert_eq!(answer["text"], STDOUT, "{answer}");
    assert!(rig.mcp.close().await.success());
}

/// The firmware exits with success only on its first run
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_reset_the_read_goes_on_to_the_new_run_exit_never_the_old_one() {
    let mut rig = console().await;
    let (_, err) = drained(&mut rig.mcp, &rig.session).await;
    assert_eq!(err["exit"]["success"], true, "{err}");
    let reset = json!({"session_id": rig.session});
    rig.mcp.ok("opi_debug_reset", reset).await;
    let mut exit = None;
    for _ in 0..READS_TO_THE_NEW_EXIT {
        let answer = read(&mut rig.mcp, &rig.session, &next_read()).await;
        assert_ne!(answer["exit"]["success"], true, "{answer}");
        // The exit can come with stdout, before stderr is read
        if answer.get("exit").is_some() && answer["next"] == 2 * TEXT_END {
            exit = Some(answer["exit"].clone());
            break;
        }
    }
    let exit = exit.expect("the new run's exit");
    assert_eq!(exit["success"], false, "{exit}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_session_keeps_its_own_next() {
    let mut rig = rtt_rig_unattached(&TWO_CONSOLES, &[]).await;
    let mut sessions = Vec::new();
    for probe in ["scripted-probe-0", "scripted-probe-1"] {
        let options = json!({"probe": probe, "semihosting": true});
        sessions.push(attached(&mut rig.mcp, options).await);
    }
    for session in &sessions {
        let (out, _) = drained(&mut rig.mcp, session).await;
        assert_eq!(out["text"], STDOUT, "{out}");
    }
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_read_holds_up_neither_other_tools_nor_an_rtt_read() {
    let mut rig = console().await;
    drained(&mut rig.mcp, &rig.session).await;
    let mark = rig.frames.mark();
    let held = json!({"timeout_ms": HELD_READ_MS, "idle_ms": HOLD_IDLE_MS});
    let waiting = args(&rig.session, &held);
    let waiting = rig.mcp.send_call(TOOL, waiting).await;
    rig.frames.until_sent(mark, READ).await;
    let started = Instant::now();
    rig.mcp.ok("opi_hub_status", json!({})).await;
    let rtt = args(&rig.session, &json!({"timeout_ms": 200}));
    rig.mcp.call("opi_rtt_read", rtt).await;
    let took = started.elapsed();
    assert!(took < FREE_BOUND, "{took:?}");
    let answer = rig.mcp.call_answer(waiting, TOOL).await;
    assert_eq!(answer.json()["next"], TEXT_END, "{}", answer.0);
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_read_of_a_session_waits_its_turn_within_its_timeout() {
    let mut rig = console().await;
    drained(&mut rig.mcp, &rig.session).await;
    let mark = rig.frames.mark();
    let held = json!({"timeout_ms": HELD_READ_MS, "idle_ms": HOLD_IDLE_MS});
    let first = args(&rig.session, &held);
    let first = rig.mcp.send_call(TOOL, first).await;
    rig.frames.until_sent(mark, READ).await;
    let started = Instant::now();
    let queued = args(&rig.session, &json!({"timeout_ms": 500}));
    let queued = failure(&mut rig.mcp, queued).await;
    let took = started.elapsed();
    assert!(took < QUEUED_BOUND, "{took:?}");
    assert_eq!(queued["timeout_ms"], 500, "{queued}");
    assert_eq!(
        queued["note"], "another opi_semihosting_read of this session was running",
        "{queued}"
    );
    assert_eq!(count(&rig.frames.since(mark), READ), 1);

    // One with time left gets its turn
    let turn = args(&rig.session, &json!({"from": "oldest", "timeout_ms": 5000}));
    let turn = rig.mcp.send_call(TOOL, turn).await;
    let first = rig.mcp.call_answer(first, TOOL).await;
    assert_eq!(first.json()["text"], "", "{}", first.0);
    let turn = rig.mcp.call_answer(turn, TOOL).await;
    assert_eq!(turn.json()["text"], STDOUT, "{}", turn.0);
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_way_out_of_a_read_leaves_its_connection_open() {
    let mut rig = console().await;
    let session = rig.session.clone();
    drained(&mut rig.mcp, &session).await;
    until_closed(|| rig.frames.open() == 1).await;
    assert_eq!(rig.frames.open(), 1, "after an answer");

    let past = json!({"from": PAST_THE_TEXT, "timeout_ms": 500});
    failure(&mut rig.mcp, args(&session, &past)).await;
    until_closed(|| rig.frames.open() == 1).await;
    assert_eq!(rig.frames.open(), 1, "after a refusal");

    let mark = rig.frames.mark();
    rig.frames.gate_once(READ, &session);
    let waiting = json!({"from": STDOUT_END, "timeout_ms": LONG_TIMEOUT_MS});
    let waiting = rig.mcp.send_call(TOOL, args(&session, &waiting)).await;
    rig.frames.until_sent(mark, READ).await;
    assert_eq!(rig.frames.open(), 2);
    rig.mcp.cancel(waiting).await;
    until_closed(|| rig.frames.open() == 1).await;
    assert_eq!(rig.frames.open(), 1, "after a cancel");
    rig.frames.open_gate();

    // The cancelled read moved nothing and holds nothing
    let next = read(&mut rig.mcp, &session, &json!({"timeout_ms": 300})).await;
    assert_eq!(next["text"], "", "{next}");
    assert_eq!(next["next"], TEXT_END, "{next}");
    unanswered(&mut rig.mcp, waiting, TOOL).await;
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_dropped_link_the_next_read_goes_on_where_the_last_ended() {
    let mut rig = console().await;
    let out = read(&mut rig.mcp, &rig.session, &next_read()).await;
    assert_eq!(out["next"], STDOUT_END, "{out}");
    rig.frames.cut();
    let err = read(&mut rig.mcp, &rig.session, &next_read()).await;
    assert_eq!(err["text"], STDERR, "{err}");
    assert_eq!(err["next"], TEXT_END, "{err}");
    assert!(rig.mcp.close().await.success());
}

/// A read changes nothing, so its loss asks for no look at the target
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_read_is_read_again_from_the_same_place() {
    let mut rig = console().await;
    let session = rig.session.clone();
    let out = read(&mut rig.mcp, &session, &next_read()).await;
    assert_eq!(out["next"], STDOUT_END, "{out}");
    rig.frames.drop_on(READ, &session);
    let error = failure(&mut rig.mcp, args(&session, &next_read())).await;
    assert_eq!(error["message"], common::READ_LOST, "{error}");
    assert_eq!(error["action"], "retry_later", "{error}");
    let err = read(&mut rig.mcp, &session, &next_read()).await;
    assert_eq!(err["text"], STDERR, "{err}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_only_server_reads_a_session_another_client_controls() {
    let (hub, frames, mut mcp) = held_bench_with(&CONSOLE, |url| {
        Mcp::start(&["--hub", url, "--read-only"], &[])
    })
    .await;
    let owner = client(&url(&hub), "owner").await;
    let (held, _) = owner
        .attach_semihosting(PROBE, Some(TARGET), None, false, None)
        .await
        .unwrap();
    // This hub reads the core only when its controller asks
    let start = Instant::now();
    while hub_text(&held).await.next < STDOUT_END {
        assert!(start.elapsed() < ANSWER_BOUND);
        owner.call::<opi_protocol::SessionList>(()).await.unwrap();
    }
    let answer = read(&mut mcp, &id(held.id()), &json!({"timeout_ms": 1000})).await;
    assert_eq!(answer["text"], STDOUT, "{answer}");
    let sent = frames.sent();
    assert_eq!(count(&sent, "session.acquire_control"), 0, "{sent:?}");
    let session = status(&mut mcp, held.id()).await;
    assert_eq!(session["controller"]["client_id"], "owner", "{session}");
    owner.close().await;
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tool_is_listed_as_a_typed_read_and_the_attach_warns() {
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;
    let tools = mcp.tools().await;
    let tool = tool_named(&tools, TOOL);
    let rtt_read = tool_named(&tools, "opi_rtt_read");
    assert_eq!(tool["annotations"], rtt_read["annotations"], "{tool}");
    assert_eq!(tool["inputSchema"]["required"], json!(["timeout_ms"]));
    let schemas = output_schemas(&tools);
    assert_eq!(
        schemas[TOOL].as_ref().unwrap().members(),
        [
            "exit.exit_status?: integer",
            "exit.reason?: integer",
            "exit.subcode?: integer",
            "exit.success: boolean",
            "exit?: object",
            "lost: integer",
            "next: integer",
            "stopped: string",
            "stream: string",
            "text: string",
            "unsupported: integer",
        ]
    );
    let description = tool["description"].as_str().unwrap();
    assert!(description.len() <= 500, "{}", description.len());
    for part in ["stdout", "stderr", "unsupported", "exit", "halted"] {
        assert!(description.contains(part), "{part:?}: {description}");
    }

    let attach = tool_named(&tools, "opi_session_attach");
    let option = &attach["inputSchema"]["properties"]["semihosting"];
    assert_eq!(option["type"], "boolean", "{option}");
    let warning = option["description"].as_str().unwrap();
    assert!(warning.contains("debug builds only"), "{warning}");
    let required = attach["inputSchema"]["required"].to_string();
    assert!(!required.contains("semihosting"), "{required}");
    assert!(mcp.close().await.success());
}
