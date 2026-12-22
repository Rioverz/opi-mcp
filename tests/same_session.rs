//! Changing calls on one session: one at a time from this server, a
//! second refused at once with nothing sent, while an unknown outcome
//! blocks the next target change until a read of the session answers

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::{
    BUSY_TEXT, ElfBench, Frames, HOLD_CHANGE, HeldFlashHub, LONG_WAIT_MS, MAIN_AT, Mcp, QUIET,
    READ_WAIT_MS, SHORT_WAIT_MS, TWO_PROBES, ToolResult, attach, attached, commands, flash_on,
    held_bench_with, id, is_busy, log_lines, logged_hub, merged, pair, raw_image, receipt,
    rtt_rig_reading, status, unowned_session, until_logged, url, write, write_on,
};
use opi_protocol::SessionId;
use serde_json::{Value, json};

/// Most time from a refused call sent to its answer
const OVERLAP_BOUND: Duration = Duration::from_secs(1);

/// Most time for a released flash to end
const FLASH_END_BOUND: Duration = OVERLAP_BOUND.saturating_mul(10);

/// Start deadline of the read during the held flash, well under the
/// worker's `HOLD_PROGRESS_LIMIT`, so its busy wait ends before the hold
const BUSY_READ_START_MS: u64 = 500;

/// opi-hub methods a refused change could have sent
const CHANGES: [&str; 7] = [
    "flash.program",
    "flash.erase",
    "debug.reset",
    "debug.write_memory",
    "debug.halt",
    "session.acquire_control",
    "session.detach",
];

/// Held flash bench: the worker holds each flash, the server through a
/// frame relay holds the session
struct Held {
    hub: HeldFlashHub,
    frames: Frames,
    mcp: Mcp,
    session: SessionId,
}

impl Held {
    async fn start() -> Self {
        let hub = HeldFlashHub::start().await;
        let session = unowned_session(&url(&hub.hub)).await;
        let frames = Frames::to(&hub.hub).await;
        let mut mcp = Mcp::accepting(&frames.url(), &[hub.dir.path()], &[&pair()]);
        mcp.initialize().await;
        mcp.ok("opi_session_acquire", json!({"session_id": id(session)}))
            .await;
        Self {
            hub,
            frames,
            mcp,
            session,
        }
    }

    /// Flash by id, sent and held by the worker
    async fn flashing(&mut self) -> i64 {
        let image = raw_image(self.hub.dir.path());
        let flash = flash_on(json!(id(self.session)), &image, Some(receipt()));
        let call = self.mcp.send_call("opi_flash_program", flash).await;
        until_logged(&self.hub.log, "flash_program", 1).await;
        call
    }

    /// Arguments on this session by id, or with no id so the server picks
    fn on(&self, arguments: Value, by_id: bool) -> Value {
        let mut arguments = merged(arguments, &json!({"session_id": id(self.session)}));
        if !by_id {
            arguments.as_object_mut().unwrap().remove("session_id");
        }
        arguments
    }
}

/// Raw image flash arguments with the receipt, no session
fn flash(folder: &Path) -> Value {
    flash_on(Value::Null, &raw_image(folder), Some(receipt()))
}

/// Refusal check on action, flag and message start
fn assert_refused(result: &ToolResult, action: &str, uncertain: bool, start: &str, case: &str) {
    assert!(result.is_error(), "{case}: {}", result.0);
    let failure = result.json();
    assert_eq!(failure["action"], action, "{case}: {failure}");
    assert_eq!(
        failure["target_state_uncertain"], uncertain,
        "{case}: {failure}"
    );
    let message = failure["message"].as_str().unwrap_or_default();
    assert!(message.starts_with(start), "{case}: {failure}");
}

/// Refused at once as busy, the running tool named
fn assert_busy(result: &ToolResult, running: &str, case: &str) {
    let start = format!("{running}{BUSY_TEXT}");
    assert_refused(result, "retry_later", false, &start, case);
}

/// Refused as uncertain, the tool whose outcome is unknown named
fn assert_uncertain(result: &ToolResult, after: &str, case: &str) {
    let start = format!("the target's state after {after} is unknown");
    assert_refused(result, "check_target", true, &start, case);
}

/// Call that must be refused busy, answered within the bound
async fn refused_busy(mcp: &mut Mcp, tool: &str, arguments: Value, running: &str, case: &str) {
    let sent = Instant::now();
    let result = mcp.call(tool, arguments).await;
    let answered_in = sent.elapsed();
    assert_busy(&result, running, case);
    assert!(
        answered_in < OVERLAP_BOUND,
        "{case}: answered after {answered_in:?}"
    );
}

/// No change method among the requests sent
fn assert_no_change(sent: &[String], case: &str) {
    for method in CHANGES {
        assert!(!sent.iter().any(|sent| sent == method), "{case}: {sent:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_halt_sent_during_a_held_flash_on_its_session_is_refused_and_control_stays() {
    let mut bench = Held::start().await;
    let controller = status(&mut bench.mcp, bench.session).await["controller"].clone();
    assert!(!controller.is_null(), "not taken: {controller}");
    let flashing = bench.flashing().await;
    let mark = bench.frames.mark();
    let halt = bench.on(json!({}), true);
    refused_busy(
        &mut bench.mcp,
        "opi_debug_halt",
        halt.clone(),
        "opi_flash_program",
        "(a)",
    )
    .await;
    assert_no_change(&bench.frames.since(mark), "(a)");

    bench.hub.release();
    let flashed = bench.mcp.call_answer(flashing, "opi_flash_program").await;
    assert!(!flashed.is_error(), "(b) flash: {}", flashed.0);
    let log = &bench.hub.log;
    assert_eq!(commands(log, "halt"), 0, "(b) {:?}", log_lines(log));
    let after = status(&mut bench.mcp, bench.session).await;
    assert_eq!(after["controller"], controller, "(c) {after}");
    // The next call on the session runs
    let again = bench.mcp.call("opi_debug_halt", halt).await;
    assert!(!again.is_error(), "(d) {}", again.0);
    assert_eq!(commands(log, "halt"), 1, "(d) {:?}", log_lines(log));
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_change_during_a_held_flash_is_refused_by_id_and_by_pick() {
    let mut bench = Held::start().await;
    let flashing = bench.flashing().await;
    let mark = bench.frames.mark();
    let folder = bench.hub.dir.path().to_owned();
    for by_id in [true, false] {
        let changes = [
            ("opi_flash_program", bench.on(flash(&folder), by_id)),
            ("opi_debug_reset", bench.on(json!({}), by_id)),
            (
                "opi_memory_write",
                bench.on(write_on(Value::Null, None), by_id),
            ),
        ];
        for (tool, arguments) in changes {
            let case = format!("{tool}, by id {by_id}");
            refused_busy(&mut bench.mcp, tool, arguments, "opi_flash_program", &case).await;
        }
    }
    // The session tools take the same guard
    for tool in ["opi_session_acquire", "opi_session_detach"] {
        let arguments = bench.on(json!({}), true);
        refused_busy(&mut bench.mcp, tool, arguments, "opi_flash_program", tool).await;
    }
    assert_no_change(&bench.frames.since(mark), "refused");

    bench.hub.release();
    let flashed = bench.mcp.call_answer(flashing, "opi_flash_program").await;
    assert!(!flashed.is_error(), "{}", flashed.0);
    let log = &bench.hub.log;
    assert_eq!(commands(log, "flash_program"), 1, "{:?}", log_lines(log));
    assert_eq!(commands(log, "reset"), 0, "{:?}", log_lines(log));
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_during_a_held_flash_reach_the_hub() {
    let mut bench = Held::start().await;
    let flashing = bench.flashing().await;
    let reads = [
        (
            "opi_memory_read",
            json!({"address": MAIN_AT, "length": 4}),
            "debug.read_memory",
        ),
        ("opi_debug_stop_reason", json!({}), "session.status"),
    ];
    let mut answers = Vec::new();
    for (tool, arguments, method) in reads {
        let mark = bench.frames.mark();
        let call = bench.mcp.send_call(tool, bench.on(arguments, true)).await;
        bench.frames.until_sent(mark, method).await;
        answers.push((tool, call));
    }
    bench.hub.release();
    let flashed = bench.mcp.call_answer(flashing, "opi_flash_program").await;
    assert!(!flashed.is_error(), "{}", flashed.0);
    for (tool, call) in answers {
        let answer = bench.mcp.call_answer(call, tool).await;
        // opi-hub answer, refusal or not, never a busy refusal
        assert!(!is_busy(&answer), "{tool}: {}", answer.0);
    }
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_flash_and_run_during_the_first_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = raw_image(dir.path());
    let mut rig = rtt_rig_reading(&["rtt"], &[dir.path()]).await;
    let arguments = merged(
        flash_on(json!(rig.session), &path, None),
        &json!({"timeout_ms": LONG_WAIT_MS}),
    );
    rig.frames
        .hold_once("flash.program", &rig.session, HOLD_CHANGE);
    let mark = rig.frames.mark();
    let first = rig
        .mcp
        .send_call("opi_flash_and_run", arguments.clone())
        .await;
    rig.frames.until_sent(mark, "flash.program").await;
    let held = rig.frames.mark();
    refused_busy(
        &mut rig.mcp,
        "opi_flash_and_run",
        arguments,
        "opi_flash_and_run",
        "opi_flash_and_run",
    )
    .await;
    let reset = json!({"session_id": rig.session});
    refused_busy(
        &mut rig.mcp,
        "opi_debug_reset",
        reset,
        "opi_flash_and_run",
        "reset",
    )
    .await;
    assert_no_change(&rig.frames.since(held), "refused");

    let ran = rig.mcp.call_answer(first, "opi_flash_and_run").await;
    assert!(!ran.is_error(), "{}", ran.0);
    assert_eq!(
        commands(&rig.log, "flash_program"),
        1,
        "{:?}",
        log_lines(&rig.log)
    );
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_between_the_steps_of_run_to_is_refused() {
    let (mut bench, frames, session) = ElfBench::held_halted().await;
    // The run waits for the breakpoint set reply, so the call sits
    // between its two steps
    frames.hold_once("debug.set_breakpoint", &session, HOLD_CHANGE);
    let mark = frames.mark();
    let run_to = json!({"session_id": session, "address": MAIN_AT, "timeout_ms": READ_WAIT_MS});
    let call = bench.mcp.send_call("opi_debug_run_to", run_to).await;
    frames.until_sent(mark, "debug.set_breakpoint").await;
    let clear = json!({"session_id": session, "address": MAIN_AT});
    refused_busy(
        &mut bench.mcp,
        "opi_breakpoint_clear",
        clear,
        "opi_debug_run_to",
        "clear",
    )
    .await;
    let halt = json!({"session_id": session});
    refused_busy(
        &mut bench.mcp,
        "opi_debug_halt",
        halt,
        "opi_debug_run_to",
        "halt",
    )
    .await;
    let sent = frames.since(mark);
    for method in ["debug.clear_breakpoint", "debug.halt", "debug.run"] {
        assert!(!sent.iter().any(|sent| sent == method), "{sent:?}");
    }

    let ran = bench.mcp.call_answer(call, "opi_debug_run_to").await;
    assert!(!ran.is_error(), "{}", ran.0);
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_after_the_last_has_answered_runs() {
    let (_dir, log, hub) = logged_hub(&["success"], 0).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({})).await;
    for _ in 0..2 {
        mcp.ok("opi_debug_reset", json!({"session_id": session}))
            .await;
    }
    assert_eq!(commands(&log, "reset"), 2, "{:?}", log_lines(&log));
    assert!(mcp.close().await.success());
}

/// Held flash cut from the server, so its outcome is unknown, then a
/// read with a short start deadline the hub refuses busy during the
/// flash, the target changes refused as uncertain, the flash released
/// and control taken back
async fn uncertain_after_a_cut() -> Held {
    let mut bench = Held::start().await;
    let flashing = bench.flashing().await;
    bench.frames.cut();
    let lost = bench.mcp.call_answer(flashing, "opi_flash_program").await;
    assert!(lost.is_error(), "(a) {}", lost.0);
    assert_eq!(
        lost.json()["target_state_uncertain"],
        true,
        "(a) {}",
        lost.0
    );

    // A read with a start deadline waits behind the running flash and is
    // refused busy when the deadline passes, while the hold lasts
    bench.frames.rewrite_request_on(
        "debug.read_memory",
        &id(bench.session),
        "start_within_ms",
        json!(BUSY_READ_START_MS),
    );
    // A read that fails clears nothing, but it connects again, so the
    // session is held before a drop and a pick reaches its acquire step
    let read = bench.on(json!({"address": MAIN_AT, "length": 4}), true);
    let refused = bench.mcp.call("opi_memory_read", read).await;
    assert!(
        refused.is_error(),
        "(b) INVALID: the read during the held flash answered: {}",
        refused.0
    );
    assert_eq!(
        refused.json()["reason"],
        "operation_in_flight",
        "(b) INVALID: the read was not refused busy: {}",
        refused.0
    );
    let mark = bench.frames.mark();
    for by_id in [true, false] {
        let reset = bench
            .mcp
            .call("opi_debug_reset", bench.on(json!({}), by_id))
            .await;
        assert_uncertain(&reset, "opi_flash_program", &format!("(b) by id {by_id}"));
    }
    assert_no_change(&bench.frames.since(mark), "(b)");

    bench.hub.release();
    // Control is not the target: the mark does not block taking it back
    let acquired = bench
        .mcp
        .call("opi_session_acquire", bench.on(json!({}), true))
        .await;
    assert!(!acquired.is_error(), "(c) {}", acquired.0);
    // Taking control back leaves the mark
    let reset = bench
        .mcp
        .call("opi_debug_reset", bench.on(json!({}), true))
        .await;
    assert_uncertain(&reset, "opi_flash_program", "(c) after the acquire");
    bench
}

/// Call a session read until it answers, the flash ending meanwhile
async fn read_until_answered(bench: &mut Held, tool: &str, arguments: Value) {
    let start = Instant::now();
    loop {
        let read = bench
            .mcp
            .call(tool, bench.on(arguments.clone(), true))
            .await;
        if !read.is_error() {
            return;
        }
        assert!(start.elapsed() < FLASH_END_BOUND, "(d) {tool}: {}", read.0);
        // A failed read left the mark
        let reset = bench
            .mcp
            .call("opi_debug_reset", bench.on(json!({}), true))
            .await;
        assert_uncertain(&reset, "opi_flash_program", "(d) after a failed read");
        tokio::time::sleep(QUIET).await;
    }
}

/// The target change runs after the read and the worker resets once
async fn reset_runs(mut bench: Held) {
    let reset = bench
        .mcp
        .call("opi_debug_reset", bench.on(json!({}), true))
        .await;
    assert!(!reset.is_error(), "(e) {}", reset.0);
    let log = &bench.hub.log;
    assert_eq!(commands(log, "reset"), 1, "(e) {:?}", log_lines(log));
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_flash_outcome_blocks_the_next_reset_until_stop_info_answers() {
    let mut bench = uncertain_after_a_cut().await;
    read_until_answered(&mut bench, "opi_debug_stop_reason", json!({})).await;
    reset_runs(bench).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_flash_outcome_blocks_the_next_reset_until_a_memory_read_answers() {
    let mut bench = uncertain_after_a_cut().await;
    let read = json!({"address": MAIN_AT, "length": 4});
    read_until_answered(&mut bench, "opi_memory_read", read).await;
    reset_runs(bench).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_halt_wait_does_not_clear_the_mark() {
    let mut bench = uncertain_after_a_cut().await;
    let wait = json!({"timeout_ms": SHORT_WAIT_MS});
    read_until_answered(&mut bench, "opi_debug_wait_halt", wait).await;
    // Halted or not, a halt wait answer is no target read
    let reset = bench
        .mcp
        .call("opi_debug_reset", bench.on(json!({}), true))
        .await;
    assert_uncertain(
        &reset,
        "opi_flash_program",
        "(d) after a halt wait answered",
    );
    read_until_answered(&mut bench, "opi_debug_stop_reason", json!({})).await;
    reset_runs(bench).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_on_another_session_runs_during_a_held_flash() {
    let dir = tempfile::tempdir().unwrap();
    let image = raw_image(dir.path());
    let folder = dir.path().to_owned();
    let (_hub, frames, mut mcp) =
        held_bench_with(&TWO_PROBES, |url| Mcp::reading(url, &[&folder])).await;
    let probes = mcp.ok("opi_probe_list", json!({})).await["probes"].clone();
    let mut sessions = Vec::new();
    for probe in probes.as_array().unwrap() {
        let attached = attach(&mut mcp, json!({"probe": probe["selector"]})).await;
        sessions.push(
            attached["status"]["session_id"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    let [first, second] = &sessions[..] else {
        panic!("not two sessions: {sessions:?}");
    };
    frames.hold_once("flash.program", first, HOLD_CHANGE);
    let mark = frames.mark();
    let flashing = mcp
        .send_call("opi_flash_program", flash_on(json!(first), &image, None))
        .await;
    frames.until_sent(mark, "flash.program").await;
    let started = Instant::now();
    let reset = mcp
        .call("opi_debug_reset", json!({"session_id": second}))
        .await;
    assert!(!reset.is_error(), "{}", reset.0);
    assert!(
        started.elapsed() < HOLD_CHANGE,
        "INVALID: the flash reply was no longer held"
    );
    let flashed = mcp.call_answer(flashing, "opi_flash_program").await;
    assert!(!flashed.is_error(), "{}", flashed.0);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_cancelled_in_the_pick_wait_leaves_the_session_free() {
    let (_hub, frames, mut mcp) = held_bench_with(&["success"], Mcp::at).await;
    frames.hold_once("session.attach", "", HOLD_CHANGE);
    let first = mcp.send_call("opi_memory_write", write()).await;
    frames.until_sent(0, "session.attach").await;
    let waiting = mcp.send_call("opi_memory_write", write()).await;
    tokio::time::sleep(QUIET.min(HOLD_CHANGE / 2)).await;
    mcp.cancel(waiting).await;
    let answer = mcp.call_answer(first, "opi_memory_write").await;
    assert!(!answer.is_error(), "{}", answer.0);
    let next = mcp.call("opi_memory_write", write()).await;
    assert!(!next.is_error(), "{}", next.0);
    let sent = frames.sent();
    assert_eq!(common::count(&sent, "debug.write_memory"), 2, "{sent:?}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_cancelled_before_its_send_leaves_the_session_free() {
    let dir = tempfile::tempdir().unwrap();
    let image = raw_image(dir.path());
    let folder = dir.path().to_owned();
    let (_hub, frames, mut mcp) =
        held_bench_with(&["success"], |url| Mcp::reading(url, &[&folder])).await;
    let session = attached(&mut mcp, json!({})).await;
    // Hold flash read before its send
    frames.hold_once("session.status", &session, HOLD_CHANGE);
    let mark = frames.mark();
    let flashing = mcp
        .send_call("opi_flash_program", flash_on(json!(session), &image, None))
        .await;
    frames.until_sent(mark, "session.status").await;
    mcp.cancel(flashing).await;
    tokio::time::sleep(HOLD_CHANGE + QUIET).await;
    let flashes = frames.flashes_since(mark);
    assert!(flashes.is_empty(), "{flashes:?}");
    let reset = mcp
        .call("opi_debug_reset", json!({"session_id": session}))
        .await;
    assert!(!reset.is_error(), "{}", reset.0);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_cancelled_after_its_send_holds_the_session_until_answered() {
    let (_hub, frames, mut mcp) = held_bench_with(&["success"], Mcp::at).await;
    let session = attached(&mut mcp, json!({})).await;
    frames.hold_once("debug.write_memory", &session, HOLD_CHANGE);
    let mark = frames.mark();
    let started = Instant::now();
    let writing = mcp
        .send_call("opi_memory_write", write_on(json!(session), None))
        .await;
    frames.until_sent(mark, "debug.write_memory").await;
    mcp.cancel(writing).await;
    let reset = json!({"session_id": session});
    refused_busy(
        &mut mcp,
        "opi_debug_reset",
        reset.clone(),
        "opi_memory_write",
        "sent",
    )
    .await;
    assert!(
        started.elapsed() < HOLD_CHANGE,
        "INVALID: the write reply was no longer held"
    );
    tokio::time::sleep((HOLD_CHANGE + QUIET).saturating_sub(started.elapsed())).await;
    let after = mcp.call("opi_debug_reset", reset).await;
    assert!(!after.is_error(), "{}", after.0);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_that_fails_before_its_first_change_leaves_the_session_free() {
    let mut bench = Held::start().await;
    // A receipt that matches no pair is refused after the pick, before
    // any change is sent
    let image = raw_image(bench.hub.dir.path());
    let wrong = json!({"target": "x", "checks": ["regions_overlap"], "probe": "x"});
    let flash = flash_on(json!(id(bench.session)), &image, Some(wrong));
    let mark = bench.frames.mark();
    let refused = bench.mcp.call("opi_flash_program", flash).await;
    assert!(refused.is_error(), "{}", refused.0);
    assert_eq!(
        refused.json()["argument"],
        "accept_failed_checks",
        "{}",
        refused.0
    );
    assert_no_change(&bench.frames.since(mark), "refused");
    let next = bench
        .mcp
        .call("opi_debug_reset", bench.on(json!({}), true))
        .await;
    assert!(!next.is_error(), "{}", next.0);
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_read_leaves_the_mark() {
    let mut bench = uncertain_after_a_cut().await;
    let session = id(bench.session);
    bench
        .frames
        .hold_once("session.status", &session, HOLD_CHANGE);
    let mark = bench.frames.mark();
    let reading = bench
        .mcp
        .send_call("opi_debug_stop_reason", bench.on(json!({}), true))
        .await;
    bench.frames.until_sent(mark, "session.status").await;
    bench.mcp.cancel(reading).await;
    tokio::time::sleep(HOLD_CHANGE + QUIET).await;
    let reset = bench
        .mcp
        .call("opi_debug_reset", bench.on(json!({}), true))
        .await;
    assert_uncertain(&reset, "opi_flash_program", "after a cancelled read");
    read_until_answered(&mut bench, "opi_debug_stop_reason", json!({})).await;
    reset_runs(bench).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_detach_is_not_blocked_and_takes_the_mark_with_its_session() {
    let mut bench = uncertain_after_a_cut().await;
    let start = Instant::now();
    // opi-hub refuses the detach, after waiting within its own start
    // deadline, while the released flash still ends
    let detached = loop {
        let detached = bench
            .mcp
            .call("opi_session_detach", bench.on(json!({}), true))
            .await;
        if detached.json()["reason"] != "operation_in_flight" {
            break detached;
        }
        assert!(start.elapsed() < FLASH_END_BOUND, "{}", detached.0);
        tokio::time::sleep(QUIET).await;
    };
    assert!(!detached.is_error(), "{}", detached.0);
    // opi-hub answers for the detached session, not the server mark
    let reset = bench
        .mcp
        .call("opi_debug_reset", bench.on(json!({}), true))
        .await;
    assert!(reset.is_error(), "{}", reset.0);
    assert_ne!(reset.json()["action"], "check_target", "{}", reset.0);
    assert!(
        reset.json()["code"].is_number(),
        "not the Hub's: {}",
        reset.0
    );
    assert!(bench.mcp.close().await.success());
}
