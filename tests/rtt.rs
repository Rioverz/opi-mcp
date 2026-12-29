//! `opi_rtt_read` on the scripted RTT target, observer on own connection

mod common;

use std::path::Path;
use std::time::Duration;

use common::{
    BLOCK_A, BLOCK_B, Frames, GATHER_END, GATHER_END_BOUND, HELD_READ_MS, HOLD_ALWAYS, HOLD_CHANGE,
    HOLD_LONG, LONG_WAIT_MS, Mcp, PROBE, QUIET, Relay, SHORT_WAIT_MS, TARGET, TICKS, UNKNOWN,
    WAITING, attached, block_a_read, block_a_then_held_unsubscribe, client, commands, count,
    drained, id, logged_rtt_hub, merged, pick_gated_by_a_write, picking, read_block_a, rtt_hub,
    rtt_rig, send_into_the_hold, status, unanswered, unowned_session, until_closed, url,
};
use opi_client::Client;
use opi_protocol::{
    ErrorCode, RttControlBlock, RttSubscribe, RttSubscribeParams, RttUnsubscribe,
    RttUnsubscribeParams,
};
use serde_json::{Value, json};
use tokio::time::Instant;

/// First read of the kept text, idle stop included
const FIRST_READ_BOUND: Duration = Duration::from_millis(1500);
/// Shared connection answer while a read waits
const FREE_BOUND: Duration = Duration::from_millis(500);
/// Queued second read, its own 500 ms timeout plus margin
const QUEUED_BOUND: Duration = Duration::from_millis(800);
/// Read after a cancel, the first read bound plus margin
const NEXT_BOUND: Duration = Duration::from_secs(2);
/// Queued read whose turn comes first, its own timeout plus margin
const OWN_TIMEOUT_BOUND: Duration = Duration::from_millis(1800);
/// Most calls until an epoch stop is followed by the text
const EPOCH_CALLS: usize = 3;
/// opi-hub refusal of a subscribe naming another block than the session
const MISMATCH: &str = "differs from the RTT block of this session";
/// opi-hub refusal of a read that starts past the newest byte
const PAST_NEWEST: &str = "from is past the newest byte";
/// Read offset far past any text: a re-attach adds 21 bytes
const PAST_THE_TEXT: u64 = 1 << 20;

/// Server on url with an initialized client
async fn server(url: &str) -> Mcp {
    let mut mcp = Mcp::at(url);
    mcp.initialize().await;
    mcp
}

/// `opi_rtt_read` arguments for a session plus extra fields
fn read_args(session: &str, extra: &Value) -> Value {
    merged(json!({"session_id": session}), extra)
}

/// `opi_rtt_read` that must succeed, returns its answer
async fn read(mcp: &mut Mcp, session: &str, extra: &Value) -> Value {
    mcp.ok("opi_rtt_read", read_args(session, extra)).await
}

/// Arguments that read the kept text again from the oldest byte
fn again() -> Value {
    json!({"from": "oldest", "timeout_ms": 2000, "idle_ms": 300})
}

/// RTT worker command count, none means nothing was sent
fn rtt_commands(log: &Path) -> usize {
    commands(log, "rtt_attach") + commands(log, "rtt_poll")
}

/// Calls until a stop that is not an epoch stop, returns that last answer
async fn past_epoch(mcp: &mut Mcp, session: &str) -> Value {
    for _ in 0..EPOCH_CALLS {
        let answer = read(mcp, session, &json!({"timeout_ms": 3000, "idle_ms": 300})).await;
        if answer["stopped"] != "epoch" {
            return answer;
        }
    }
    panic!("an epoch stop every time in {EPOCH_CALLS} calls")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_read_gives_the_kept_text_and_a_next_read_waits_at_its_cursor() {
    let data = tempfile::tempdir().unwrap();
    let log = data.path().join("worker.log");
    let hub = rtt_hub(&["rtt", "--command-log", log.to_str().unwrap()]).await;
    let relay = Relay::to(&hub).await;
    let mut mcp = server(&relay.url()).await;
    let session = attached(&mut mcp, json!({})).await;
    let before = relay.accepted();

    let started = Instant::now();
    let first = read(
        &mut mcp,
        &session,
        &json!({"timeout_ms": 2000, "idle_ms": 300}),
    )
    .await;
    let took = started.elapsed();
    assert_eq!(first["text"], TICKS, "{first}");
    assert_eq!(first["next"], 21, "{first}");
    assert_eq!(first["lost"], 0, "{first}");
    assert_eq!(first["stopped"], "idle", "{first}");
    assert_eq!(first["attached"], true, "{first}");
    assert!(first.get("start").is_none(), "{first}");
    assert!(took < FIRST_READ_BOUND, "{took:?}");

    let second = read(&mut mcp, &session, &json!({"timeout_ms": 500})).await;
    assert_eq!(second["text"], "", "{second}");
    assert_eq!(second["next"], 21, "{second}");
    assert_eq!(second["stopped"], "timeout", "{second}");
    // One reader connection, subscribed once
    assert_eq!(relay.accepted() - before, 1);
    assert_eq!(commands(&log, "rtt_attach"), 1);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_detach_closes_the_reader_connection_of_its_session() {
    let hub = rtt_hub(&["rtt"]).await;
    let relay = Relay::to(&hub).await;
    let mut mcp = server(&relay.url()).await;
    let session = attached(&mut mcp, json!({})).await;
    let shared = relay.open();
    read(
        &mut mcp,
        &session,
        &json!({"timeout_ms": 2000, "idle_ms": 300}),
    )
    .await;
    assert_eq!(relay.open(), shared + 1);

    mcp.ok("opi_session_detach", json!({"session_id": session}))
        .await;
    until_closed(|| relay.open() <= shared).await;
    assert_eq!(relay.open(), shared, "reader still open after detach");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn from_and_max_bytes_pick_what_a_read_gives_and_the_cursor_follows() {
    let hub = rtt_hub(&["rtt"]).await;
    let mut mcp = server(&url(&hub)).await;
    let session = attached(&mut mcp, json!({})).await;
    drained(&mut mcp, &session).await;
    let short = json!({"timeout_ms": 500, "idle_ms": 100});

    let oldest = read(
        &mut mcp,
        &session,
        &json!({"from": "oldest", "timeout_ms": 500, "idle_ms": 100}),
    )
    .await;
    assert_eq!(oldest["text"], TICKS, "{oldest}");
    let offset = read(
        &mut mcp,
        &session,
        &json!({"from": 7, "timeout_ms": 500, "idle_ms": 100}),
    )
    .await;
    assert_eq!(offset["text"], "tick 1\ntick 2\n", "{offset}");
    let bytes = read(
        &mut mcp,
        &session,
        &json!({"from": "oldest", "max_bytes": 7, "timeout_ms": 500, "idle_ms": 100}),
    )
    .await;
    assert_eq!(bytes["text"], "tick 0\n", "{bytes}");
    assert_eq!(bytes["next"], 7, "{bytes}");
    assert_eq!(bytes["stopped"], "bytes", "{bytes}");
    let next = read(&mut mcp, &session, &short).await;
    assert!(
        next["text"].as_str().unwrap().starts_with("tick 1\n"),
        "{next}"
    );
    assert!(mcp.close().await.success());
}

// Raw bytes come with a character split between two reads broken in the text
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_read_for_text_asks_for_raw_bytes() {
    let mut rig = rtt_rig(&["rtt"]).await;
    let session = rig.session.clone();
    let quick = json!({"session_id": session, "timeout_ms": 300, "idle_ms": 100});
    let until = json!({"session_id": session, "text": "never printed", "timeout_ms": 300});
    for (tool, arguments) in [("opi_rtt_read", quick), ("opi_debug_run_to_text", until)] {
        let mark = rig.frames.mark();
        rig.mcp.ok(tool, arguments).await;
        let reads = rig.frames.params_since(mark, "rtt.read");
        assert!(!reads.is_empty(), "{tool}");
        for read in reads {
            assert!(
                matches!(read["raw"].as_bool(), None | Some(false)),
                "{tool}: {read}"
            );
        }
    }
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_read_leaves_the_shared_connection_free() {
    let hub = rtt_hub(&["rtt"]).await;
    let frames = Frames::to(&hub).await;
    let mut mcp = server(&frames.url()).await;
    let session = attached(&mut mcp, json!({})).await;
    drained(&mut mcp, &session).await;

    let mark = frames.mark();
    let waiting = mcp
        .send_call(
            "opi_rtt_read",
            read_args(&session, &json!({"timeout_ms": 3000})),
        )
        .await;
    frames.until_sent(mark, "rtt.read").await;
    let started = Instant::now();
    let status = mcp.send_call("opi_hub_status", json!({})).await;
    let answer = mcp.call_answer(status, "opi_hub_status").await;
    let took = started.elapsed();
    assert!(!answer.is_error(), "{}", answer.0);
    assert!(
        took < FREE_BOUND,
        "opi_hub_status took {took:?} beside a waiting read"
    );

    let read = mcp.call_answer(waiting, "opi_rtt_read").await;
    assert!(!read.is_error(), "{}", read.0);
    assert_eq!(read.json()["stopped"], "timeout", "{}", read.0);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_read_of_the_same_channel_waits_its_turn_within_its_own_bound() {
    let hub = rtt_hub(&["rtt"]).await;
    let frames = Frames::to(&hub).await;
    let mut mcp = server(&frames.url()).await;
    let session = attached(&mut mcp, json!({})).await;
    drained(&mut mcp, &session).await;

    let mark = frames.mark();
    let first = mcp
        .send_call(
            "opi_rtt_read",
            read_args(&session, &json!({"timeout_ms": HELD_READ_MS})),
        )
        .await;
    frames.until_sent(mark, "rtt.read").await;
    let started = Instant::now();
    let second = mcp
        .send_call(
            "opi_rtt_read",
            read_args(&session, &json!({"timeout_ms": 500})),
        )
        .await;
    let queued = mcp.call_answer(second, "opi_rtt_read").await;
    let took = started.elapsed();
    assert!(!queued.is_error(), "{}", queued.0);
    assert_eq!(queued.json()["stopped"], "timeout", "{}", queued.0);
    assert_eq!(queued.json()["text"], "", "{}", queued.0);
    assert_eq!(queued.json()["busy"], true, "{}", queued.0);
    // Cursor of the drain read
    assert_eq!(queued.json()["next"], 21, "{}", queued.0);
    assert!(took < QUEUED_BOUND, "queued read took {took:?}");

    let held = mcp.call_answer(first, "opi_rtt_read").await;
    assert!(!held.is_error(), "{}", held.0);
    assert_eq!(held.json()["stopped"], "timeout", "{}", held.0);
    assert_eq!(held.json()["next"], 21, "{}", held.0);
    assert!(held.json().get("busy").is_none(), "{}", held.0);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queued_read_counts_its_wait_for_the_reader_in_its_timeout() {
    let hub = rtt_hub(&["rtt"]).await;
    let frames = Frames::to(&hub).await;
    let mut mcp = server(&frames.url()).await;
    let session = attached(&mut mcp, json!({})).await;
    drained(&mut mcp, &session).await;

    let mark = frames.mark();
    let first = mcp
        .send_call(
            "opi_rtt_read",
            read_args(&session, &json!({"timeout_ms": 1000})),
        )
        .await;
    frames.until_sent(mark, "rtt.read").await;
    let started = Instant::now();
    let second = mcp
        .send_call(
            "opi_rtt_read",
            read_args(&session, &json!({"timeout_ms": 1500})),
        )
        .await;
    let queued = mcp.call_answer(second, "opi_rtt_read").await;
    let took = started.elapsed();
    assert!(!queued.is_error(), "{}", queued.0);
    assert_eq!(queued.json()["stopped"], "timeout", "{}", queued.0);
    assert!(queued.json().get("busy").is_none(), "{}", queued.0);
    assert!(took < OWN_TIMEOUT_BOUND, "queued read took {took:?}");
    let held = mcp.call_answer(first, "opi_rtt_read").await;
    assert!(!held.is_error(), "{}", held.0);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_reset_the_text_comes_again_past_the_old_offsets() {
    let hub = rtt_hub(&["rtt"]).await;
    let mut mcp = server(&url(&hub)).await;
    let session = attached(&mut mcp, json!({})).await;
    let before = drained(&mut mcp, &session).await;

    mcp.ok("opi_debug_reset", json!({"session_id": session}))
        .await;
    let after = past_epoch(&mut mcp, &session).await;
    assert_eq!(after["text"], TICKS, "{after}");
    assert!(
        after["epoch"].as_u64() > before["epoch"].as_u64(),
        "{before} then {after}"
    );
    assert!(after["next"].as_u64() > Some(21), "{after}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_after_a_dropped_link_subscribes_again_and_keeps_its_cursor() {
    let hub = rtt_hub(&["rtt"]).await;
    let relay = Relay::to(&hub).await;
    let mut mcp = server(&relay.url()).await;
    let session = attached(&mut mcp, json!({})).await;
    drained(&mut mcp, &session).await;
    let before = relay.accepted();

    relay.cut();
    let result = mcp
        .call(
            "opi_rtt_read",
            read_args(&session, &json!({"timeout_ms": 3000, "idle_ms": 300})),
        )
        .await;
    assert!(!result.is_error(), "{}", result.0);
    let answer = result.json();
    assert!(answer["next"].as_u64() > Some(21), "{answer}");
    assert!(relay.accepted() > before, "no new reader connection");
    let after = read(
        &mut mcp,
        &session,
        &json!({"timeout_ms": 1000, "idle_ms": 300}),
    )
    .await;
    assert_eq!(after["text"], "", "{after}");
    assert_eq!(after["next"], answer["next"], "{after}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ordinary_refusal_of_a_read_keeps_the_reader_and_its_subscription() {
    let data = tempfile::tempdir().unwrap();
    let log = data.path().join("worker.log");
    let hub = rtt_hub(&["rtt", "--command-log", log.to_str().unwrap()]).await;
    let relay = Relay::to(&hub).await;
    let mut mcp = server(&relay.url()).await;
    let session = attached(&mut mcp, json!({})).await;
    drained(&mut mcp, &session).await;
    let before = relay.accepted();

    let refused = mcp
        .call(
            "opi_rtt_read",
            read_args(&session, &json!({"from": PAST_THE_TEXT, "timeout_ms": 500})),
        )
        .await;
    assert!(refused.is_error(), "{}", refused.0);
    let error = refused.json();
    assert_eq!(error["code"], ErrorCode::InvalidParams.code(), "{error}");
    assert_eq!(error["message"], PAST_NEWEST, "{error}");

    let after = read(&mut mcp, &session, &json!({"timeout_ms": 500})).await;
    assert_eq!(
        relay.accepted(),
        before,
        "the refusal closed the reader connection"
    );
    assert_eq!(after["text"], "", "{after}");
    assert_eq!(after["next"], 21, "{after}");
    assert_eq!(after["stopped"], "timeout", "{after}");
    assert_eq!(commands(&log, "rtt_attach"), 1);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_waiting_read_frees_the_reader_and_the_next_read_is_on_time() {
    let hub = rtt_hub(&["rtt"]).await;
    let frames = Frames::to(&hub).await;
    let mut mcp = server(&frames.url()).await;
    let session = attached(&mut mcp, json!({})).await;
    drained(&mut mcp, &session).await;

    let mark = frames.mark();
    let waiting = mcp
        .send_call(
            "opi_rtt_read",
            read_args(&session, &json!({"timeout_ms": 9000})),
        )
        .await;
    frames.until_sent(mark, "rtt.read").await;
    let started = Instant::now();
    mcp.cancel(waiting).await;
    let next = read(&mut mcp, &session, &again()).await;
    let took = started.elapsed();
    assert_eq!(next["text"], TICKS, "{next}");
    assert!(took < NEXT_BOUND, "next read took {took:?}");
    unanswered(&mut mcp, waiting, "opi_rtt_read").await;
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_read_queued_behind_another_never_takes_the_reader() {
    let hub = rtt_hub(&["rtt"]).await;
    let frames = Frames::to(&hub).await;
    let mut mcp = server(&frames.url()).await;
    let session = attached(&mut mcp, json!({})).await;
    drained(&mut mcp, &session).await;
    let mark = frames.mark();

    let first = mcp
        .send_call(
            "opi_rtt_read",
            read_args(&session, &json!({"timeout_ms": HELD_READ_MS})),
        )
        .await;
    frames.until_sent(mark, "rtt.read").await;
    let queued = mcp
        .send_call(
            "opi_rtt_read",
            read_args(&session, &json!({"timeout_ms": 5000})),
        )
        .await;
    tokio::time::sleep(WAITING).await;
    mcp.cancel(queued).await;

    // The held read keeps its connection
    let held = mcp.call_answer(first, "opi_rtt_read").await;
    assert!(!held.is_error(), "{}", held.0);
    assert_eq!(held.json()["stopped"], "timeout", "{}", held.0);

    // The cancelled read never takes the reader after it
    let started = Instant::now();
    let next = read(&mut mcp, &session, &again()).await;
    let took = started.elapsed();
    assert_eq!(next["text"], TICKS, "{next}");
    assert!(took < NEXT_BOUND, "next read took {took:?}");
    unanswered(&mut mcp, queued, "opi_rtt_read").await;
    // Nothing closed: a new reader connection would subscribe
    assert_eq!(count(&frames.since(mark), "rtt.subscribe"), 0);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_observer_reads_a_session_another_client_controls() {
    let hub = rtt_hub(&["rtt"]).await;
    let url = url(&hub);
    let owner = client(&url, "gdb-user").await;
    let (held, _) = owner
        .attach(PROBE, Some(TARGET), None, false, None)
        .await
        .unwrap();
    let session = id(held.id());
    let mut mcp = server(&url).await;

    let answer = read(
        &mut mcp,
        &session,
        &json!({"timeout_ms": 2000, "idle_ms": 300}),
    )
    .await;
    assert_eq!(answer["text"], TICKS, "{answer}");
    assert_eq!(answer["next"], 21, "{answer}");
    let held_status = status(&mut mcp, held.id()).await;
    assert_eq!(
        held_status["controller"]["client_id"], "gdb-user",
        "{held_status}"
    );
    assert!(mcp.close().await.success());
    owner.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_session_and_a_target_without_rtt_are_the_hubs_refusals() {
    let hub = rtt_hub(&["success"]).await;
    let url = url(&hub);
    let session = id(unowned_session(&url).await);
    let mut mcp = server(&url).await;

    for target in [UNKNOWN.to_string(), session] {
        let result = mcp
            .call(
                "opi_rtt_read",
                read_args(&target, &json!({"timeout_ms": 500})),
            )
            .await;
        assert!(result.is_error(), "{target}: {}", result.0);
        let error = result.json();
        assert!(error["code"].is_i64(), "the Hub refused {target}: {error}");
        assert!(error.get("argument").is_none(), "{error}");
    }
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_numbers_are_argument_errors_and_send_nothing() {
    let data = tempfile::tempdir().unwrap();
    let log = data.path().join("worker.log");
    let hub = rtt_hub(&["rtt", "--command-log", log.to_str().unwrap()]).await;
    let mut mcp = server(&url(&hub)).await;
    let session = attached(&mut mcp, json!({})).await;

    let cases = [
        (json!({"timeout_ms": 0}), "timeout_ms"),
        (json!({"timeout_ms": 500, "max_bytes": 0}), "max_bytes"),
        (json!({"timeout_ms": 500, "idle_ms": 501}), "idle_ms"),
    ];
    for (extra, name) in cases {
        let result = mcp.call("opi_rtt_read", read_args(&session, &extra)).await;
        assert!(result.is_error(), "{extra}: {}", result.0);
        assert_eq!(result.json()["argument"], name, "{extra}: {}", result.0);
    }
    assert_eq!(rtt_commands(&log), 0, "{:?}", common::log_lines(&log));
    assert!(mcp.close().await.success());
}

/// Probe subscribed to channel 0 with block, or the hub refusal
async fn subscribed_probe(url: &str, session: &str, block: Option<u64>) -> Result<Client, String> {
    let probe = client(url, "probe").await;
    let params = RttSubscribeParams {
        session_id: session.parse().unwrap(),
        channel: 0,
        control_block: block.map(|address| RttControlBlock::Exact { address }),
    };
    match probe.call::<RttSubscribe>(params).await {
        Ok(_) => Ok(probe),
        Err(error) => {
            probe.close().await;
            Err(error.to_string())
        }
    }
}

/// Unsubscribe a probe and close it, so it leaves no block behind
async fn unsubscribed(probe: Client, session: &str) {
    let params = RttUnsubscribeParams {
        session_id: session.parse().unwrap(),
        channel: 0,
    };
    probe.call::<RttUnsubscribe>(params).await.unwrap();
    probe.close().await;
}

/// Whether a second client may subscribe with block, else the mismatch
async fn probe(url: &str, session: &str, block: Option<u64>) -> bool {
    match subscribed_probe(url, session, block).await {
        Ok(probe) => {
            unsubscribed(probe, session).await;
            true
        }
        Err(refused) => {
            assert!(refused.contains(MISMATCH), "{block:?}: {refused}");
            false
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_with_a_control_block_subscribes_with_that_exact_block() {
    let hub = rtt_hub(&["rtt"]).await;
    let url = url(&hub);
    let mut mcp = server(&url).await;
    let session = attached(&mut mcp, json!({})).await;

    let answer = read(
        &mut mcp,
        &session,
        &json!({"control_block": "0x24000000", "timeout_ms": 2000, "idle_ms": 300}),
    )
    .await;
    assert_eq!(answer["text"], TICKS, "{answer}");
    assert!(
        !probe(&url, &session, None).await,
        "a full scan was accepted"
    );
    assert!(
        probe(&url, &session, Some(BLOCK_A)).await,
        "block A refused"
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_without_a_control_block_subscribes_with_none() {
    let hub = rtt_hub(&["rtt"]).await;
    let url = url(&hub);
    let mut mcp = server(&url).await;
    let session = attached(&mut mcp, json!({})).await;

    drained(&mut mcp, &session).await;
    assert!(probe(&url, &session, None).await, "a full scan was refused");
    assert!(
        !probe(&url, &session, Some(BLOCK_A)).await,
        "block A accepted"
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_control_block_as_an_integer_is_the_same_block_as_its_hex() {
    let hub = rtt_hub(&["rtt"]).await;
    let url = url(&hub);
    let mut mcp = server(&url).await;
    let session = attached(&mut mcp, json!({})).await;

    read(
        &mut mcp,
        &session,
        &json!({"control_block": 603_979_776_u64, "timeout_ms": 2000, "idle_ms": 300}),
    )
    .await;
    assert!(
        probe(&url, &session, Some(BLOCK_A)).await,
        "0x24000000 refused"
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_control_block_resubscribes_with_it_and_keeps_the_cursor() {
    let hub = rtt_hub(&["rtt"]).await;
    let url = url(&hub);
    let mut mcp = server(&url).await;
    let session = attached(&mut mcp, json!({})).await;
    let first = read(&mut mcp, &session, &block_a_read()).await;
    assert_eq!(first["next"], 21, "{first}");

    let second = read(
        &mut mcp,
        &session,
        &json!({"control_block": BLOCK_B, "timeout_ms": 3000, "idle_ms": 300}),
    )
    .await;
    assert!(
        second["next"].as_u64() > first["next"].as_u64(),
        "{first} then {second}"
    );
    assert!(
        !probe(&url, &session, Some(BLOCK_A)).await,
        "block A still held"
    );
    assert!(
        probe(&url, &session, Some(BLOCK_B)).await,
        "block B refused"
    );

    let third = read(
        &mut mcp,
        &session,
        &json!({"timeout_ms": 1000, "idle_ms": 300}),
    )
    .await;
    assert_eq!(third["text"], "", "{third}");
    assert_eq!(third["next"], second["next"], "{third}");
    assert!(
        probe(&url, &session, Some(BLOCK_B)).await,
        "block B dropped"
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_control_block_is_tried_again_and_never_swapped_for_another() {
    let hub = rtt_hub(&["rtt"]).await;
    let relay = Relay::to(&hub).await;
    let mut mcp = server(&relay.url()).await;
    let session = attached(&mut mcp, json!({})).await;
    let shared = relay.open();
    let holder = subscribed_probe(&url(&hub), &session, Some(BLOCK_B))
        .await
        .unwrap();

    for extra in [
        json!({"control_block": BLOCK_A, "timeout_ms": 1000}),
        json!({"timeout_ms": 1000}),
    ] {
        let result = mcp.call("opi_rtt_read", read_args(&session, &extra)).await;
        assert!(result.is_error(), "{extra}: {}", result.0);
        let message = result.json()["message"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        assert!(message.contains(MISMATCH), "{extra}: {}", result.0);
        until_closed(|| relay.open() <= shared).await;
        assert_eq!(
            relay.open(),
            shared,
            "{extra}: the refused reader kept a connection"
        );
    }

    unsubscribed(holder, &session).await;
    let answer = read(
        &mut mcp,
        &session,
        &json!({"timeout_ms": 2000, "idle_ms": 300}),
    )
    .await;
    assert_eq!(answer["text"], TICKS, "{answer}");
    assert!(
        probe(&url(&hub), &session, Some(BLOCK_A)).await,
        "block A not used"
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resubscribe_after_a_dropped_link_names_the_kept_block() {
    let hub = rtt_hub(&["rtt"]).await;
    let relay = Relay::to(&hub).await;
    let mut mcp = server(&relay.url()).await;
    let session = attached(&mut mcp, json!({})).await;
    read(&mut mcp, &session, &block_a_read()).await;
    let before = relay.accepted();

    relay.cut();
    let answer = read(
        &mut mcp,
        &session,
        &json!({"timeout_ms": 3000, "idle_ms": 300}),
    )
    .await;
    assert!(answer["next"].as_u64() > Some(21), "{answer}");
    assert!(relay.accepted() > before, "no new reader connection");
    assert!(
        probe(&url(&hub), &session, Some(BLOCK_A)).await,
        "block A not kept"
    );
    assert!(
        !probe(&url(&hub), &session, None).await,
        "resubscribed with no block"
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_read_ends_the_call_one_read_floor_after_timeout_ms() {
    let mut rig = rtt_rig(&["rtt"]).await;
    rig.frames.hold("rtt.read", &rig.session, HOLD_ALWAYS);
    let started = Instant::now();
    let cut = read(
        &mut rig.mcp,
        &rig.session,
        &json!({"from": "oldest", "timeout_ms": SHORT_WAIT_MS}),
    )
    .await;
    let took = started.elapsed();
    assert!(took >= GATHER_END, "{took:?}: {cut}");
    assert!(
        took < GATHER_END_BOUND,
        "{took:?}: {cut}{}",
        rig.frames.times(started)
    );
    assert_eq!(cut["stopped"], "timeout", "{cut}");
    assert_eq!(cut["text"], "", "{cut}");
    assert!(cut.get("busy").is_none(), "{cut}");

    rig.frames.release();
    let next = read(
        &mut rig.mcp,
        &rig.session,
        &json!({"from": "next", "timeout_ms": 2000, "idle_ms": 300}),
    )
    .await;
    assert_eq!(next["text"], TICKS, "{next}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_cut_at_its_read_end_keeps_its_connection() {
    let mut rig = rtt_rig(&["rtt"]).await;
    rig.frames.hold("rtt.read", &rig.session, HOLD_LONG);
    let cut = read(
        &mut rig.mcp,
        &rig.session,
        &json!({"from": "oldest", "timeout_ms": SHORT_WAIT_MS}),
    )
    .await;
    assert_eq!(cut["stopped"], "timeout", "{cut}");

    rig.frames.release();
    let mark = rig.frames.mark();
    let next = read(
        &mut rig.mcp,
        &rig.session,
        &json!({"from": "next", "timeout_ms": 2000, "idle_ms": 300}),
    )
    .await;
    assert_eq!(next["text"], TICKS, "{next}");
    // The cut read left the subscribed connection to this one
    let sent = rig.frames.since(mark);
    assert_eq!(count(&sent, "rtt.subscribe"), 0, "{sent:?}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_quiet_read_of_one_second_twice_keeps_one_connection() {
    let (_data, log, hub) = logged_rtt_hub(&["rtt"]).await;
    let relay = Relay::to(&hub).await;
    let mut mcp = server(&relay.url()).await;
    let session = attached(&mut mcp, json!({})).await;
    let before = relay.accepted();
    drained(&mut mcp, &session).await;

    for round in 0..2 {
        let quiet = read(&mut mcp, &session, &json!({"timeout_ms": 1000})).await;
        assert_eq!(quiet["text"], "", "{round}: {quiet}");
        assert_eq!(quiet["stopped"], "timeout", "{round}: {quiet}");
    }
    // One reader connection, subscribed once
    assert_eq!(relay.accepted() - before, 1);
    assert_eq!(commands(&log, "rtt_attach"), 1);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_subscribe_held_through_the_search_answers_a_timeout_naming_control_block() {
    let mut rig = rtt_rig(&["rtt"]).await;
    rig.frames.hold("rtt.subscribe", &rig.session, HOLD_ALWAYS);
    let started = Instant::now();
    let result = rig
        .mcp
        .call(
            "opi_rtt_read",
            read_args(&rig.session, &json!({"timeout_ms": SHORT_WAIT_MS})),
        )
        .await;
    let took = started.elapsed();
    assert!(result.is_error(), "{}", result.0);
    let error = result.json();
    assert_eq!(error["action"], "retry_later", "{error}");
    assert_eq!(error["timeout_ms"], SHORT_WAIT_MS, "{error}");
    let note = error["note"].as_str().unwrap_or_default();
    assert!(note.contains("search of RAM for the RTT block"), "{error}");
    assert!(note.contains("control_block"), "{error}");
    assert!(
        took < GATHER_END_BOUND,
        "{took:?}{}",
        rig.frames.times(started)
    );
    rig.frames.release();
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_held_unsubscribe_of_a_new_block_frees_the_reader() {
    let mut rig = rtt_rig(&["rtt"]).await;
    let first = read_block_a(&mut rig).await;
    assert_eq!(first["text"], TICKS, "{first}");
    rig.frames.gate_once("rtt.unsubscribe", &rig.session);
    let arguments = read_args(
        &rig.session,
        &json!({"control_block": BLOCK_B, "timeout_ms": 9000}),
    );
    let (_, waiting) =
        send_into_the_hold(&mut rig, "opi_rtt_read", arguments, "rtt.unsubscribe").await;
    let after = rig.frames.mark();
    rig.mcp.cancel(waiting).await;
    tokio::time::sleep(QUIET).await;
    let sent = rig.frames.since(after);
    assert!(sent.is_empty(), "sent after the cancel: {sent:?}");

    // A call left in the unsubscribe would hold the reader until the gate opens
    let next = read(&mut rig.mcp, &rig.session, &again()).await;
    assert_eq!(next["text"], TICKS, "{next}");
    let sent = rig.frames.since(after);
    assert_eq!(count(&sent, "rtt.unsubscribe"), 0, "{sent:?}");
    rig.frames.open_gate();
    unanswered(&mut rig.mcp, waiting, "opi_rtt_read").await;
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_unsubscribe_of_a_new_block_ends_the_read_one_read_floor_after_timeout_ms() {
    let mut rig = rtt_rig(&["rtt"]).await;
    let first = block_a_then_held_unsubscribe(&mut rig).await;
    assert_eq!(first["text"], TICKS, "{first}");
    let started = Instant::now();
    let cut = read(
        &mut rig.mcp,
        &rig.session,
        &json!({"control_block": BLOCK_B, "timeout_ms": SHORT_WAIT_MS}),
    )
    .await;
    let took = started.elapsed();
    assert!(took >= GATHER_END, "{took:?}: {cut}");
    assert!(
        took < GATHER_END_BOUND,
        "{took:?}: {cut}{}",
        rig.frames.times(started)
    );
    assert_eq!(cut["stopped"], "timeout", "{cut}");
    assert_eq!(cut["text"], "", "{cut}");
    assert!(cut.get("busy").is_none(), "{cut}");
    rig.frames.release();

    // B is the kept block: no unsubscribe, a subscribe on a new connection
    let mark = rig.frames.mark();
    let next = read(
        &mut rig.mcp,
        &rig.session,
        &json!({"from": "oldest", "timeout_ms": 2000, "idle_ms": 300}),
    )
    .await;
    assert_eq!(next["text"], TICKS, "{next}");
    let sent = rig.frames.since(mark);
    assert_eq!(count(&sent, "rtt.subscribe"), 1, "{sent:?}");
    assert_eq!(count(&sent, "rtt.unsubscribe"), 0, "{sent:?}");
    let url = rig.frames.url();
    assert!(
        !probe(&url, &rig.session, Some(BLOCK_A)).await,
        "block A held"
    );
    assert!(
        probe(&url, &rig.session, Some(BLOCK_B)).await,
        "block B refused"
    );
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_session_list_in_the_pick_is_cut_at_the_read_end() {
    common::pick_cut_at_the_read_end("opi_rtt_read").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_pick_sends_nothing_after_it() {
    common::pick_cancel_sends_nothing("opi_rtt_read").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pick_held_by_another_call_is_cut_as_a_timeout_error() {
    let (mut rig, _) = picking("opi_rtt_read").await;
    // The pick lock is still taken at the read end
    let writing = pick_gated_by_a_write(&mut rig).await;
    let started = Instant::now();
    let result = rig
        .mcp
        .call("opi_rtt_read", json!({"timeout_ms": SHORT_WAIT_MS}))
        .await;
    let took = started.elapsed();
    common::assert_pick_timed_out(&result, took, &rig.frames.times(started));
    rig.frames.open_gate();
    let written = rig.mcp.call_answer(writing, "opi_memory_write").await;
    assert!(!written.is_error(), "{}", written.0);
    assert!(rig.mcp.close().await.success());
}

/// The attach is a change, so it is waited for past the pick's window; the read's window starts after it
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_attach_that_takes_the_whole_pick_window_still_gives_the_text() {
    let (mut rig, _) = picking("opi_rtt_read").await;
    rig.frames.hold_once("session.attach", "", HOLD_CHANGE);
    let started = Instant::now();
    let answer = rig
        .mcp
        .call("opi_rtt_read", json!({"timeout_ms": SHORT_WAIT_MS}))
        .await;
    let took = started.elapsed();
    let window = Duration::from_millis(SHORT_WAIT_MS);
    assert!(!answer.is_error(), "{}", answer.0);
    let gathered = answer.json();
    assert_eq!(gathered["text"], TICKS, "{gathered}");
    assert_eq!(gathered["stopped"], "timeout", "{gathered}");
    assert!(took >= HOLD_CHANGE + window, "{took:?}: {gathered}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_dropped_twice_is_sent_once_more_only() {
    let mut rig = common::rtt_rig(&["rtt"]).await;
    rig.frames.hold("rtt.read", &rig.session, HOLD_LONG);
    let mark = rig.frames.mark();
    let arguments = json!({"session_id": rig.session, "timeout_ms": LONG_WAIT_MS});
    let read = rig.mcp.send_call("opi_rtt_read", arguments).await;
    rig.frames.until_sent(mark, "rtt.read").await;
    let resent = rig.frames.mark();
    rig.frames.cut();
    rig.frames.until_sent(resent, "rtt.read").await;
    rig.frames.cut();
    let result = rig.mcp.call_answer(read, "opi_rtt_read").await;
    assert!(result.is_error(), "{}", result.0);
    let error = result.json();
    assert_eq!(error["message"], common::READ_LOST, "{error}");
    assert_eq!(error["action"], "retry_later", "{error}");
    assert_eq!(count(&rig.frames.since(mark), "rtt.read"), 2);
    assert!(rig.mcp.close().await.success());
}
