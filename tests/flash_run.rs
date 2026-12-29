//! Flash an image and read its first RTT lines, in one call

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::{
    GATHER_END, HOLD_ALWAYS, HOLD_CHANGE, HOLD_LONG, IDLE_MS, LONG_WAIT_MS, MAX_TEXT_BYTES, Mcp,
    NEVER, NEVER_TICK, NOTHING_SENT, QUIET, READ_END_BOUND, READ_FLOOR_MS, Rig, SHORT_WAIT_MS,
    TICKS, TIMEOUT_END_BOUND, assert_receipt_refused, attached, cancel_already_held,
    cancel_in_the_hold, commands, count, dead_url, drained, flash_on, held_bench_with, hub,
    log_lines, merged, next_read_on_time_and_no_answer, pick_gated_by_a_write, raw_image, refused,
    rtt_rig_reading, rtt_rig_ticking, scenario_chip, send_into_the_hold, tool_named, unanswered,
    unpicked, until_logged, url, without,
};
use serde_json::{Value, json};
use tempfile::TempDir;

/// Most bytes of the whole first-lines answer
const FIRST_LINES_BUDGET: usize = 500;
/// Control block other than the reader one, the worker takes any
const OTHER_BLOCK: u64 = 0x2000_0800;
/// Bytes of the ticks after the first line, left unread
const UNREAD_TICKS: u64 = 14;

/// Folder holding the raw test image, and the image path
fn image() -> (TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = raw_image(dir.path()).to_str().unwrap().to_owned();
    (dir, path)
}

/// RTT rig that may read the image folder
async fn rig(args: &[&str], folder: &Path) -> Rig {
    rtt_rig_reading(args, &[folder]).await
}

fn arguments(session: &str, path: &str, extra: &Value) -> Value {
    let mut call = flash_on(json!(session), Path::new(path), None);
    call["timeout_ms"] = json!(LONG_WAIT_MS);
    merged(call, extra)
}

/// Arguments of the flash alone, for the same flash
fn flash_program_arguments(session: &str, path: &str) -> Value {
    flash_on(json!(session), Path::new(path), None)
}

/// Each flash is its own operation, so its id is not compared
const OPERATION_ID: [&str; 1] = ["operation_id"];

/// Requests sent from the mark up to the flash, flash excluded
fn before_flash(sent: &[String]) -> Vec<String> {
    let at = sent
        .iter()
        .position(|method| method == "flash.program")
        .unwrap_or_else(|| panic!("no flash.program in {sent:?}"));
    sent[..at].to_vec()
}

fn rtt_only(sent: &[String]) -> Vec<String> {
    sent.iter()
        .filter(|method| method.starts_with("rtt.") || *method == "flash.program")
        .cloned()
        .collect()
}

/// Worker commands of a name logged before the first of another
fn logged_before(log: &Path, command: &str, before: &str) -> usize {
    log_lines(log)
        .iter()
        .take_while(|line| *line != before)
        .filter(|line| *line == command)
        .count()
}

/// First tick line read, the rest left unread in the ring
async fn first_line_only(rig: &mut Rig) {
    let first = rig
        .mcp
        .ok(
            "opi_rtt_read",
            json!({"session_id": rig.session, "max_bytes": 7, "timeout_ms": LONG_WAIT_MS}),
        )
        .await;
    assert_eq!(first["text"], "tick 0\n", "{first}");
    assert_eq!(first["epoch"], 1, "{first}");
    // The core runs, so the opi-hub ring took the unread ticks
    let list = rig.mcp.ok("opi_session_list", json!({})).await;
    assert_eq!(list["sessions"][0]["run_state"], "running", "{list}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_lines_of_the_new_image_come_in_one_call() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt"], dir.path()).await;
    let before = drained(&mut rig.mcp, &rig.session).await;
    assert_eq!(before["epoch"], 1, "{before}");
    let attaches = commands(&rig.log, "rtt_attach");
    let mark = rig.frames.mark();

    let result = rig
        .mcp
        .call(
            "opi_flash_and_run",
            arguments(&rig.session, &path, &json!({"idle_ms": IDLE_MS})),
        )
        .await;
    assert!(!result.is_error(), "{}", result.0);
    let reply = result.json();
    assert_eq!(reply["flash"]["outcome"], "verified", "{reply}");
    assert_eq!(reply["text"], TICKS, "{reply}");
    assert_eq!(reply["epoch"], 2, "{reply}");
    assert_eq!(reply["skipped"], 0, "{reply}");
    assert_eq!(
        reply["summary"],
        "flashed 64 bytes, verified; target running: opi_rtt_read for more, opi_debug_halt to stop"
    );
    let bytes = result.text().len();
    assert!(bytes < FIRST_LINES_BUDGET, "{bytes} bytes: {reply}");

    let sent = rtt_only(&rig.frames.since(mark));
    let early = before_flash(&sent);
    assert_eq!(early, ["rtt.subscribe"], "{sent:?}");
    assert_eq!(
        logged_before(&rig.log, "rtt_attach", "flash_program"),
        attaches,
        "{:?}",
        log_lines(&rig.log)
    );
    // One attach of the new image, as opi_flash_program then opi_rtt_read
    assert_eq!(
        commands(&rig.log, "rtt_attach"),
        attaches + 1,
        "{:?}",
        log_lines(&rig.log)
    );

    let next = rig
        .mcp
        .ok(
            "opi_rtt_read",
            json!({"session_id": rig.session, "from": reply["next"],
                "timeout_ms": SHORT_WAIT_MS, "idle_ms": IDLE_MS}),
        )
        .await;
    assert_eq!(next["text"], "", "{next}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flash_and_run_with_no_text_keeps_the_reader_for_the_next_read() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt"], dir.path()).await;
    drained(&mut rig.mcp, &rig.session).await;
    let reply = rig
        .mcp
        .ok(
            "opi_flash_and_run",
            arguments(&rig.session, &path, &json!({"idle_ms": IDLE_MS})),
        )
        .await;
    assert_eq!(reply["text"], TICKS, "{reply}");

    let mark = rig.frames.mark();
    rig.mcp
        .ok(
            "opi_rtt_read",
            json!({"session_id": rig.session, "timeout_ms": SHORT_WAIT_MS}),
        )
        .await;
    let sent = rig.frames.since(mark);
    assert_eq!(count(&sent, "rtt.subscribe"), 0, "{sent:?}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_epochs_text_never_matches() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt"], dir.path()).await;
    first_line_only(&mut rig).await;

    let reply = rig
        .mcp
        .ok(
            "opi_flash_and_run",
            arguments(&rig.session, &path, &json!({"text": "tick 1"})),
        )
        .await;
    assert_eq!(reply["found"], true, "{reply}");
    assert_eq!(reply["epoch"], 2, "{reply}");
    assert_eq!(reply["text"], "tick 0\ntick 1\n", "{reply}");
    assert_eq!(reply["skipped"], UNREAD_TICKS, "{reply}");
    assert_eq!(reply["flash"]["outcome"], "verified", "{reply}");
    assert_eq!(
        reply["summary"],
        "flashed 64 bytes, verified; \"tick 1\" seen; target running: opi_rtt_read for more, \
         opi_debug_halt to stop; halt: true stops the core on the match"
    );
    assert_eq!(commands(&rig.log, "halt"), 0);
    assert!(rig.mcp.close().await.success());
}

/// The text came before the core stopped by itself, in one read
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_text_seen_on_a_core_that_then_stopped_is_not_called_running() {
    let (dir, path) = image();
    // The core halts only once its text was read
    let args = ["rtt", "--self-halt", "breakpoint", "--self-halt-after-text"];
    let mut rig = rig(&args, dir.path()).await;
    drained(&mut rig.mcp, &rig.session).await;
    let mut other = Mcp::at(&rig.frames.url());
    other.initialize().await;
    drained(&mut other, &rig.session).await;
    // The flash is answered once opi-hub has the text of the new image, so
    // the first read has it before the server asks status
    rig.frames.gate_once("flash.program", &rig.session);
    let waiting = rig
        .mcp
        .send_call(
            "opi_flash_and_run",
            arguments(&rig.session, &path, &json!({"text": "tick 1"})),
        )
        .await;
    until_logged(&rig.log, "rtt_attach", 2).await;
    let seen = other
        .ok(
            "opi_rtt_read",
            json!({"session_id": rig.session, "timeout_ms": LONG_WAIT_MS, "idle_ms": IDLE_MS}),
        )
        .await;
    assert_eq!(seen["text"], TICKS, "{seen}");
    rig.frames.open_gate();
    let reply = rig.mcp.call_answer(waiting, "opi_flash_and_run").await;
    assert!(!reply.is_error(), "{}", reply.0);
    let reply = reply.json();
    assert_eq!(reply["found"], true, "{reply}");
    assert_eq!(
        reply["summary"],
        "flashed 64 bytes, verified; \"tick 1\" seen; target halted: opi_debug_stop_reason says \
         why"
    );
    assert!(other.close().await.success());
    assert!(rig.mcp.close().await.success());
}

/// The core stopped before its text reached opi-hub: the server sees the
/// halt first, and the text read after it is still the answer
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_text_read_after_the_halt_was_seen_is_still_found() {
    let (dir, path) = image();
    // opi-hub reads no text itself: only the read after the stop brings it
    let args = ["rtt", "--self-halt", "breakpoint"];
    let mut rig = rtt_rig_ticking(&args, &[dir.path()], NEVER_TICK).await;
    rig.frames
        .answer_after_stop(&rig.session, &[json!({"text": TICKS, "next": TICKS.len()})]);
    let reply = rig
        .mcp
        .ok(
            "opi_flash_and_run",
            arguments(&rig.session, &path, &json!({"text": "tick 1"})),
        )
        .await;
    assert_eq!(reply["found"], true, "{reply}");
    assert_eq!(reply["text"], "tick 0\ntick 1\n", "{reply}");
    assert_eq!(
        reply["summary"],
        "flashed 64 bytes, verified; \"tick 1\" seen; halted (breakpoint) at 0x00000000"
    );
    assert!(rig.mcp.close().await.success());
}

/// opi-hub never says it read the text printed before the halt: the
/// halt is answered and says so
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_halt_whose_text_opi_hub_never_read_says_so() {
    let (dir, path) = image();
    let args = ["rtt", "--self-halt", "breakpoint"];
    let mut rig = rtt_rig_ticking(&args, &[dir.path()], NEVER_TICK).await;
    let reply = rig
        .mcp
        .ok(
            "opi_flash_and_run",
            arguments(&rig.session, &path, &json!({"text": "tick 1"})),
        )
        .await;
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(
        reply["summary"],
        "flashed 64 bytes, verified; halted (breakpoint) at 0x00000000; opi-hub has not said that \
         it read all text printed before the halt: opi_rtt_read on the same channel gives any \
         later lines"
    );
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_found_with_halt_halts_right_after_the_matching_read() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt"], dir.path()).await;
    first_line_only(&mut rig).await;

    let mark = rig.frames.mark();
    let reply = rig
        .mcp
        .ok(
            "opi_flash_and_run",
            arguments(
                &rig.session,
                &path,
                &json!({"text": "tick 1", "halt": true}),
            ),
        )
        .await;
    assert_eq!(reply["found"], true, "{reply}");
    assert_eq!(reply["text"], "tick 0\ntick 1\n", "{reply}");
    assert_eq!(reply["flash"]["outcome"], "verified", "{reply}");
    assert_eq!(reply["halted"], true, "{reply}");
    assert!(reply["pc"].is_string(), "{reply}");
    assert!(reply["halt_ms"].is_u64(), "{reply}");
    let summary = reply["summary"].as_str().unwrap();
    assert!(
        summary.starts_with("flashed 64 bytes, verified; \"tick 1\" seen; halted"),
        "{reply}"
    );
    assert!(!summary.contains("halt: true"), "{reply}");
    let sent = rig.frames.since(mark);
    let halt = sent.iter().position(|sent| sent == "debug.halt").unwrap();
    assert_eq!(sent[halt - 1], "rtt.read", "{sent:?}");
    assert_eq!(count(&sent, "debug.halt"), 1, "{sent:?}");
    assert_eq!(commands(&rig.log, "halt"), 1);
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_text_never_printed_times_out_and_leaves_it_running() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt-flood"], dir.path()).await;
    let reply = rig
        .mcp
        .ok(
            "opi_flash_and_run",
            arguments(
                &rig.session,
                &path,
                &json!({"text": NEVER, "timeout_ms": SHORT_WAIT_MS}),
            ),
        )
        .await;
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(reply["halted"], false, "{reply}");
    assert_eq!(
        reply["summary"],
        format!(
            "flashed 64 bytes, verified; \"{NEVER}\" not seen after {SHORT_WAIT_MS} ms; \
             target running: opi_rtt_read for more, opi_debug_halt to stop"
        )
    );
    assert_eq!(commands(&rig.log, "halt"), 0);
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_breakpoint_stop_before_the_text_answers_with_the_stop() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt-flood", "--self-halt", "breakpoint"], dir.path()).await;
    let reply = rig
        .mcp
        .ok(
            "opi_flash_and_run",
            arguments(&rig.session, &path, &json!({"text": NEVER})),
        )
        .await;
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(reply["halted"], true, "{reply}");
    assert_eq!(reply["stop_reason"], "breakpoint", "{reply}");
    let summary = reply["summary"].as_str().unwrap();
    assert!(
        summary.starts_with("flashed 64 bytes, verified; halted (breakpoint) at 0x"),
        "{reply}"
    );
    assert!(rig.mcp.close().await.success());
}

/// The last lines come in a later read after the halt
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_text_among_the_last_lines_before_a_halt_is_found() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt-flood", "--self-halt", "breakpoint"], dir.path()).await;
    let last = json!({"read_halt_seq": 7, "text": format!("{NEVER}\n")});
    rig.frames
        .answer_after_stop(&rig.session, &[json!({}), last]);
    let reply = rig
        .mcp
        .ok(
            "opi_flash_and_run",
            arguments(&rig.session, &path, &json!({"text": NEVER})),
        )
        .await;
    assert_eq!(reply["found"], true, "{reply}");
    assert_eq!(reply["stop_reason"], "breakpoint", "{reply}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_pc_read_after_the_stop_keeps_the_text_and_the_flash() {
    let (dir, path) = image();
    // The core halts only once a read took text, so the pc is read after text
    let args = [
        "rtt-flood",
        "--self-halt",
        "breakpoint",
        "--self-halt-after-text",
    ];
    let mut rig = rig(&args, dir.path()).await;
    rig.frames.refuse_a_pc_read(&rig.session);
    let reply = rig
        .mcp
        .ok(
            "opi_flash_and_run",
            arguments(&rig.session, &path, &json!({"text": NEVER})),
        )
        .await;
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(reply["halted"], true, "{reply}");
    assert_eq!(reply["stop_reason"], "breakpoint", "{reply}");
    assert_ne!(reply["text"], "", "{reply}");
    assert!(reply["ended_by"].is_string(), "{reply}");
    assert_eq!(reply["flash"]["outcome"], "verified", "{reply}");
    assert!(rig.mcp.close().await.success());
}

/// Text read before the read that is lost is answered, with what ended it
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_lost_after_the_flash_answers_the_text_it_read() {
    // Enough for the first of them to have taken flood lines
    const READS: usize = 4;
    // opi-hub ends each read this soon: a call without a text sends one
    // read for its whole wait otherwise
    const READ_WAIT_MS: u64 = 200;
    for extra in [json!({"text": NEVER}), json!({"max_bytes": 65536})] {
        let (dir, path) = image();
        let mut rig = rig(&["rtt-flood"], dir.path()).await;
        for _ in 0..LONG_WAIT_MS / READ_WAIT_MS {
            rig.frames
                .rewrite_on("rtt.read", &rig.session, "wait_ms", json!(READ_WAIT_MS));
        }
        // Each read brings a line, whatever opi-hub has read by then
        let line = json!("a line\n");
        rig.frames
            .answer_with("rtt.read", &rig.session, Value::Null, "text", line);
        let mark = rig.frames.mark();
        let call = rig
            .mcp
            .send_call("opi_flash_and_run", arguments(&rig.session, &path, &extra))
            .await;
        rig.frames.until_sent_times(mark, "rtt.read", READS).await;
        rig.frames.lose_a_read(&rig.session);
        let result = rig.mcp.call_answer(call, "opi_flash_and_run").await;
        let reply = result.json();
        assert!(!result.is_error(), "{extra}: {reply}");
        assert_ne!(reply["text"], "", "{extra}: {reply}");
        assert_eq!(reply["ended_by"], common::READ_LOST, "{extra}: {reply}");
        assert_eq!(reply["flash"]["outcome"], "verified", "{extra}: {reply}");
        assert!(rig.mcp.close().await.success());
    }
}

/// The same flash failure from both tools, no RTT request after it
async fn fails_as_flash_program(scenario: &str) {
    let (dir, path) = image();
    let (_hub, frames, mut mcp) =
        held_bench_with(&[scenario], |url| Mcp::reading(url, &[dir.path()])).await;
    let session = attached(&mut mcp, scenario_chip()).await;
    let expected = mcp
        .call(
            "opi_flash_program",
            flash_program_arguments(&session, &path),
        )
        .await;
    assert!(expected.is_error(), "{}", expected.0);

    let mark = frames.mark();
    let result = mcp
        .call("opi_flash_and_run", arguments(&session, &path, &json!({})))
        .await;
    assert!(result.is_error(), "{}", result.0);
    let (mut got, mut want) = (result.json(), expected.json());
    for error in [&mut got, &mut want] {
        for at in ["result", "data"] {
            without(&mut error[at], &OPERATION_ID);
        }
    }
    assert_eq!(got, want, "{scenario}");
    // A refusal other than a failed check passes through: no board
    assert!(want.get("board").is_none(), "{want}");
    let sent = frames.since(mark);
    assert_eq!(count(&sent, "rtt.read"), 0, "{sent:?}");
    assert_eq!(count(&sent, "rtt.subscribe"), 0, "{sent:?}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_reset_after_the_write_answers_as_flash_program_and_reads_nothing() {
    fails_as_flash_program("reset-fails-after-program").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_readback_that_differs_answers_as_flash_program_and_reads_nothing() {
    fails_as_flash_program("verify-failed-on-program").await;
}

/// A good flash, then no RTT block: the refusal keeps the flash
async fn fails_after_the_flash(extra: &Value) {
    let hub = hub(&["success"]).await;
    let (dir, path) = image();
    let mut mcp = Mcp::reading(&url(&hub), &[dir.path()]);
    mcp.initialize().await;
    let session = attached(&mut mcp, scenario_chip()).await;
    let mut expected = mcp
        .ok(
            "opi_flash_program",
            flash_program_arguments(&session, &path),
        )
        .await;

    let result = mcp
        .call("opi_flash_and_run", arguments(&session, &path, extra))
        .await;
    assert!(result.is_error(), "{}", result.0);
    let mut error = result.json();
    for flash in [&mut error["flash"], &mut expected] {
        without(flash, &OPERATION_ID);
    }
    assert_eq!(error["flash"], expected, "{error}");

    let read = mcp
        .call(
            "opi_rtt_read",
            json!({"session_id": session, "timeout_ms": SHORT_WAIT_MS}),
        )
        .await;
    assert!(read.is_error(), "{}", read.0);
    let read = read.json();
    for member in [
        "code",
        "reason",
        "action",
        "target_state_uncertain",
        "origin",
    ] {
        assert_eq!(error[member], read[member], "{member}: {error}");
    }
    assert_eq!(error["data"]["code"], "rtt_not_found", "{error}");
    let detail = &read["data"]["detail"];
    assert!(detail.is_string(), "{read}");
    assert_eq!(&error["data"]["detail"], detail, "{error}");
    let step = error["next_step"].as_str().unwrap_or_default();
    assert!(
        step.contains("opi_rtt_read") && step.contains("control block"),
        "{error}"
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_rtt_read_failure_after_the_flash_keeps_the_flash_and_names_the_control_block() {
    fails_after_the_flash(&json!({})).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_text_wait_failure_after_the_flash_keeps_the_flash_and_names_the_control_block() {
    fails_after_the_flash(&json!({"text": "ready"})).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_arguments_are_refused_before_any_hub_call() {
    let (dir, path) = image();
    let outside = tempfile::tempdir().unwrap();
    let elsewhere = raw_image(outside.path());
    let mut mcp = Mcp::reading(&dead_url(), &[dir.path()]);
    mcp.initialize().await;
    let session = common::id(common::UNKNOWN);
    let long = "x".repeat(MAX_TEXT_BYTES + 1);
    let over = format!(
        "{} bytes is not from 1 to {MAX_TEXT_BYTES}",
        MAX_TEXT_BYTES + 1
    );
    let empty = format!("0 bytes is not from 1 to {MAX_TEXT_BYTES}");
    let cases = [
        (
            json!({"path": elsewhere.to_str().unwrap()}),
            "path",
            "not a file inside the folders",
        ),
        (
            json!({"text": "ready", "idle_ms": 100}),
            "idle_ms",
            "not with text",
        ),
        (json!({"halt": true}), "halt", "only with text"),
        (json!({"halt": false}), "halt", "only with text"),
        (json!({"text": ""}), "text", empty.as_str()),
        (json!({"text": long}), "text", over.as_str()),
        (json!({"max_bytes": 0}), "max_bytes", "0 is not from 1 to"),
        (
            json!({"idle_ms": 0}),
            "idle_ms",
            "0 is not from 1 to timeout_ms",
        ),
        (json!({"timeout_ms": 0}), "timeout_ms", "0 is not from 1 to"),
    ];
    for (extra, name, problem) in cases {
        let call = arguments(&session, &path, &extra);
        refused(&mut mcp, "opi_flash_and_run", call, name, problem).await;
    }
    let result = mcp
        .call(
            "opi_flash_and_run",
            arguments(&session, &path, &json!({"text": ""})),
        )
        .await;
    assert!(result.text().contains(NOTHING_SENT), "{}", result.0);
    assert!(mcp.close().await.success());
}

/// Receipt for a probe and target no session has
fn wrong_receipt() -> Value {
    json!({"target": "x", "checks": ["regions_overlap"], "probe": "x"})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unread_text_behind_a_kept_cursor_is_skipped() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt"], dir.path()).await;
    first_line_only(&mut rig).await;

    // A refused receipt sends only the reads of the guard and leaves the
    // reader as it was
    let mark = rig.frames.mark();
    let receipt = wrong_receipt();
    let refused = rig
        .mcp
        .call(
            "opi_flash_and_run",
            arguments(
                &rig.session,
                &path,
                &json!({"accept_failed_checks": receipt}),
            ),
        )
        .await;
    assert_receipt_refused(&refused);
    assert_eq!(rig.frames.since(mark), ["session.status", "probe.list"]);

    let reply = rig
        .mcp
        .ok(
            "opi_flash_and_run",
            arguments(&rig.session, &path, &json!({"idle_ms": IDLE_MS})),
        )
        .await;
    assert_eq!(reply["text"], TICKS, "{reply}");
    assert_eq!(reply["epoch"], 2, "{reply}");
    assert_eq!(reply["skipped"], UNREAD_TICKS, "{reply}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_no_read_before_only_the_epoch_after_the_flash_is_taken() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt"], dir.path()).await;
    // A second client reads epoch 1 and stays subscribed
    let mut other = Mcp::at(&rig.frames.url());
    other.initialize().await;
    let old = drained(&mut other, &rig.session).await;
    assert_eq!(old["epoch"], 1, "{old}");
    let mark = rig.frames.mark();

    let reply = rig
        .mcp
        .ok(
            "opi_flash_and_run",
            arguments(&rig.session, &path, &json!({"idle_ms": IDLE_MS})),
        )
        .await;
    assert_eq!(reply["text"], TICKS, "{reply}");
    assert_eq!(reply["epoch"], 2, "{reply}");
    let sent = rtt_only(&rig.frames.since(mark));
    assert!(before_flash(&sent).is_empty(), "{sent:?}");
    assert!(other.close().await.success());
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_rtt_wait_frees_the_reader_and_the_next_read_is_on_time() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt"], dir.path()).await;
    drained(&mut rig.mcp, &rig.session).await;
    let mark = rig.frames.mark();
    let waiting = rig
        .mcp
        .send_call(
            "opi_flash_and_run",
            arguments(&rig.session, &path, &json!({"text": NEVER})),
        )
        .await;
    rig.frames.until_sent(mark, "rtt.read").await;
    let started = Instant::now();
    rig.mcp.cancel(waiting).await;
    let next =
        next_read_on_time_and_no_answer(&mut rig, "opi_flash_and_run", waiting, started).await;
    assert!(next["epoch"].as_u64() >= Some(2), "{next}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_client_reading_first_takes_none_of_the_new_lines_away() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt"], dir.path()).await;
    drained(&mut rig.mcp, &rig.session).await;
    let mut other = Mcp::at(&rig.frames.url());
    other.initialize().await;
    drained(&mut other, &rig.session).await;
    // The flash answer waits while the second client reads the new image
    rig.frames.gate_once("flash.program", &rig.session);
    let waiting = rig
        .mcp
        .send_call(
            "opi_flash_and_run",
            arguments(&rig.session, &path, &json!({"idle_ms": IDLE_MS})),
        )
        .await;
    until_logged(&rig.log, "rtt_attach", 2).await;
    let seen = other
        .ok(
            "opi_rtt_read",
            json!({"session_id": rig.session, "timeout_ms": LONG_WAIT_MS, "idle_ms": IDLE_MS}),
        )
        .await;
    assert_eq!(seen["epoch"], 2, "{seen}");
    assert_eq!(seen["text"], TICKS, "{seen}");
    // Read before the flash answer, and so before the first read of the tool
    rig.frames.open_gate();
    let reply = rig.mcp.call_answer(waiting, "opi_flash_and_run").await;
    assert!(!reply.is_error(), "{}", reply.0);
    let reply = reply.json();
    assert_eq!(reply["text"], TICKS, "{reply}");
    assert_eq!(reply["epoch"], 2, "{reply}");
    assert!(other.close().await.success());
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_flash_answer_does_not_eat_the_rtt_wait() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt"], dir.path()).await;
    drained(&mut rig.mcp, &rig.session).await;
    rig.frames.hold("flash.program", &rig.session, HOLD_CHANGE);
    let started = Instant::now();
    let reply = rig
        .mcp
        .ok(
            "opi_flash_and_run",
            arguments(
                &rig.session,
                &path,
                &json!({"idle_ms": IDLE_MS, "timeout_ms": SHORT_WAIT_MS}),
            ),
        )
        .await;
    assert!(started.elapsed() >= HOLD_CHANGE, "{reply}");
    assert_eq!(reply["flash"]["outcome"], "verified", "{reply}");
    assert_eq!(reply["text"], TICKS, "{reply}");
    rig.frames.release();
    assert!(rig.mcp.close().await.success());
}

/// Flash whose answer is held for `HOLD_CHANGE`, then a search for text
///
/// The verified reply and the time from the send
async fn slow_flash_searching(text: &str) -> (Value, Duration, String) {
    let (dir, path) = image();
    let mut rig = rig(&["rtt"], dir.path()).await;
    drained(&mut rig.mcp, &rig.session).await;
    rig.frames.hold("flash.program", &rig.session, HOLD_CHANGE);
    let call = arguments(
        &rig.session,
        &path,
        &json!({"text": text, "timeout_ms": SHORT_WAIT_MS}),
    );
    let started = Instant::now();
    let reply = rig.mcp.ok("opi_flash_and_run", call).await;
    let (elapsed, times) = (started.elapsed(), rig.frames.times(started));
    assert_eq!(reply["flash"]["outcome"], "verified", "{reply}");
    rig.frames.release();
    assert!(rig.mcp.close().await.success());
    (reply, elapsed, times)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_flash_answer_does_not_eat_the_text_wait() {
    let (reply, elapsed, _) = slow_flash_searching("tick 1").await;
    assert!(elapsed >= HOLD_CHANGE, "{reply}");
    assert_eq!(reply["found"], true, "{reply}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_no_text_a_held_rtt_read_is_cut_one_read_floor_after_timeout_ms() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt"], dir.path()).await;
    drained(&mut rig.mcp, &rig.session).await;
    rig.frames.hold("rtt.read", &rig.session, HOLD_LONG);
    let started = Instant::now();
    let reply = rig
        .mcp
        .ok(
            "opi_flash_and_run",
            arguments(&rig.session, &path, &json!({"timeout_ms": SHORT_WAIT_MS})),
        )
        .await;
    // The read is cut at its read end, the flash result kept
    let took = started.elapsed();
    assert!(took >= GATHER_END, "{took:?}: {reply}");
    assert!(took < HOLD_LONG, "{took:?}: {reply}");
    assert_eq!(reply["text"], "", "{reply}");
    assert_eq!(reply["stopped"], "timeout", "{reply}");
    assert_eq!(reply["flash"]["outcome"], "verified", "{reply}");
    rig.frames.release();
    assert!(rig.mcp.close().await.success());
}

/// Summary of a flash and read with no text on a target with args
///
///   held: the status read after the text gets no answer in time
async fn summary_of_a_read(args: &[&str], held: bool) -> Value {
    let (dir, path) = image();
    let mut rig = rig(args, dir.path()).await;
    if held {
        // The guard and then the flash each send a status first
        rig.frames
            .hold_after("session.status", &rig.session, 2, HOLD_LONG);
    }
    let reply = rig
        .mcp
        .ok(
            "opi_flash_and_run",
            arguments(&rig.session, &path, &json!({"idle_ms": IDLE_MS})),
        )
        .await;
    assert_eq!(reply["flash"]["outcome"], "verified", "{reply}");
    assert!(rig.mcp.close().await.success());
    reply["summary"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_with_no_text_says_the_core_halted_or_that_its_state_is_unknown() {
    assert_eq!(
        summary_of_a_read(&["rtt", "--self-halt", "breakpoint"], false).await,
        "flashed 64 bytes, verified; target halted: opi_debug_stop_reason says why"
    );
    assert_eq!(
        summary_of_a_read(&["rtt"], true).await,
        "flashed 64 bytes, verified; target state not known: opi_debug_stop_reason"
    );
}

/// The text wait with replies to method held long from its first read on
async fn held_ends_on_time(method: &str) {
    let (dir, path) = image();
    let mut rig = rig(&["rtt-flood"], dir.path()).await;
    drained_flood(&mut rig).await;
    let arguments = arguments(
        &rig.session,
        &path,
        &json!({"text": NEVER, "timeout_ms": SHORT_WAIT_MS}),
    );
    let state = if method == "session.status" {
        common::STATE_NOT_KNOWN
    } else {
        "target running: opi_rtt_read for more, opi_debug_halt to stop"
    };
    let summary = format!(
        "flashed 64 bytes, verified; \"{NEVER}\" not seen after {SHORT_WAIT_MS} ms; {state}"
    );
    // How many statuses go out before the first read depends on the reader's connection,
    // so a status hold starts while that read is at the gate and takes every poll and the
    // end read after it
    let read_held = method == "rtt.read";
    if read_held {
        rig.frames.hold(method, &rig.session, HOLD_ALWAYS);
    } else {
        rig.frames.gate_once("rtt.read", &rig.session);
    }
    let started = Instant::now();
    let (_, waiting) =
        send_into_the_hold(&mut rig, "opi_flash_and_run", arguments, "rtt.read").await;
    if !read_held {
        rig.frames.hold(method, &rig.session, HOLD_ALWAYS);
        rig.frames.open_gate();
    }
    let held_from = rig.frames.mark();
    let result = rig.mcp.call_answer(waiting, "opi_flash_and_run").await;
    let elapsed = started.elapsed();
    assert!(!result.is_error(), "{}", result.0);
    let reply = result.json();
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(reply["summary"], summary);
    // A cut status read leaves the state unknown, and the answer reads it once more with a
    // fresh floor (docs/rtt.md: "can take up to 1 s"): one floor more, never two
    let bound = if method == "session.status" {
        READ_END_BOUND + Duration::from_millis(READ_FLOOR_MS)
    } else {
        READ_END_BOUND
    };
    assert!(
        elapsed < bound,
        "{method}: {elapsed:?}{}",
        rig.frames.times(started)
    );
    // One reader connection through the wait, so no status of a new subscribe was held
    let sent = rig.frames.since(held_from);
    assert_eq!(count(&sent, "rtt.subscribe"), 0, "{sent:?}");
    rig.frames.release();
    assert!(rig.mcp.close().await.success());
}

/// One read of the flood so the reader holds a live subscription
async fn drained_flood(rig: &mut Rig) {
    rig.mcp
        .ok(
            "opi_rtt_read",
            json!({"session_id": rig.session, "max_bytes": 64, "timeout_ms": LONG_WAIT_MS}),
        )
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_rtt_read_gives_the_timeout_answer() {
    held_ends_on_time("rtt.read").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_status_gives_the_timeout_answer() {
    held_ends_on_time("session.status").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_epoch_query_closes_the_reader_before_the_flash() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt"], dir.path()).await;
    drained(&mut rig.mcp, &rig.session).await;
    rig.frames.drop_on("rtt.subscribe", &rig.session);
    let mark = rig.frames.mark();

    let reply = rig
        .mcp
        .ok(
            "opi_flash_and_run",
            arguments(&rig.session, &path, &json!({"idle_ms": IDLE_MS})),
        )
        .await;
    assert_eq!(reply["text"], TICKS, "{reply}");
    assert!(reply["epoch"].as_u64() > Some(1), "{reply}");
    let sent = rtt_only(&rig.frames.since(mark));
    assert_eq!(
        sent[..3],
        ["rtt.subscribe", "flash.program", "rtt.subscribe"],
        "{sent:?}"
    );
    assert!(rig.mcp.close().await.success());
}

/// First read left open, only the next subscribe held for `hold`, then
/// the flash and run call with no text sent, until its held subscribe is
/// sent: the mark before it, its start and id
async fn flash_with_the_epoch_query_held(
    rig: &mut Rig,
    path: &str,
    hold: Duration,
) -> (usize, Instant, i64) {
    drained(&mut rig.mcp, &rig.session).await;
    rig.frames.hold_once("rtt.subscribe", &rig.session, hold);
    let call = arguments(&rig.session, path, &json!({"idle_ms": IDLE_MS}));
    let started = Instant::now();
    let (mark, id) = send_into_the_hold(rig, "opi_flash_and_run", call, "rtt.subscribe").await;
    (mark, started, id)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_epoch_query_is_cut_one_read_floor_after_the_start_and_the_flash_runs() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt"], dir.path()).await;
    let (mark, started, flashing) =
        flash_with_the_epoch_query_held(&mut rig, &path, HOLD_ALWAYS).await;
    until_logged(&rig.log, "flash_program", 1).await;
    let took = started.elapsed();
    assert!(took >= Duration::from_millis(READ_FLOOR_MS), "{took:?}");
    assert!(
        took < READ_END_BOUND,
        "{took:?}{}",
        rig.frames.times(started)
    );
    let result = rig.mcp.call_answer(flashing, "opi_flash_and_run").await;
    assert!(!result.is_error(), "{}", result.0);
    let reply = result.json();
    assert_eq!(reply["flash"]["outcome"], "verified", "{reply}");
    assert_eq!(reply["text"], TICKS, "{reply}");
    assert!(reply["epoch"].as_u64() > Some(1), "{reply}");
    let sent = rtt_only(&rig.frames.since(mark));
    assert_eq!(
        sent[..3],
        ["rtt.subscribe", "flash.program", "rtt.subscribe"],
        "{sent:?}"
    );
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_while_the_epoch_query_is_held_flashes_nothing_and_frees_the_reader() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt"], dir.path()).await;
    let (mark, _, waiting) = flash_with_the_epoch_query_held(&mut rig, &path, HOLD_ALWAYS).await;
    let held = Instant::now();
    rig.mcp.cancel(waiting).await;

    // Past the cut, so a call that missed the cancel has flashed by now
    tokio::time::sleep(READ_END_BOUND.saturating_sub(held.elapsed())).await;
    let sent = rig.frames.since(mark);
    assert_eq!(count(&sent, "flash.program"), 0, "{sent:?}");
    assert_eq!(
        commands(&rig.log, "flash_program"),
        0,
        "{:?}",
        log_lines(&rig.log)
    );
    let next =
        next_read_on_time_and_no_answer(&mut rig, "opi_flash_and_run", waiting, Instant::now())
            .await;
    assert_eq!(next["stopped"], "idle", "{next}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_connect_before_the_flash_flashes_nothing_and_keeps_the_reader() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt"], dir.path()).await;
    // Flash connects into held subscribe after the connection drops
    drained(&mut rig.mcp, &rig.session).await;
    rig.frames.gate_once("rtt.subscribe", &rig.session);
    let call = arguments(&rig.session, &path, &json!({"idle_ms": IDLE_MS}));
    let (mark, flashing) =
        send_into_the_hold(&mut rig, "opi_flash_and_run", call, "rtt.subscribe").await;
    // Drop server connection only, reader connection stays
    rig.frames.gate_once("session.subscribe", "");
    rig.frames.cut_where_sent("session.attach");
    // Time for the server to see the closed connection
    tokio::time::sleep(QUIET).await;
    rig.frames.open_gate();
    rig.frames.until_sent(mark, "session.subscribe").await;
    cancel_already_held(&mut rig, flashing).await;
    // Reader kept, so next read sends no subscribe before its read
    let next_mark = rig.frames.mark();
    next_read_on_time_and_no_answer(&mut rig, "opi_flash_and_run", flashing, Instant::now()).await;
    let sent = rtt_only(&rig.frames.since(next_mark));
    assert_eq!(
        sent.first().map(String::as_str),
        Some("rtt.read"),
        "{sent:?}"
    );
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cut_first_read_keeps_the_first_epoch_of_the_new_image() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt"], dir.path()).await;
    // Held subscribe keeps first epoch ticks, the cut read drops the only
    // subscriber, so the hub detaches, next subscribe gets a later epoch
    rig.frames.hold("rtt.subscribe", &rig.session, QUIET);
    rig.frames.drop_on("rtt.read", &rig.session);
    let mark = rig.frames.mark();

    let reply = rig
        .mcp
        .ok(
            "opi_flash_and_run",
            arguments(&rig.session, &path, &json!({"idle_ms": IDLE_MS})),
        )
        .await;
    rig.frames.release();
    assert_eq!(reply["text"], TICKS, "{reply}");
    assert_eq!(reply["skipped"], 0, "{reply}");
    let sent = rtt_only(&rig.frames.since(mark));
    assert_eq!(count(&sent, "rtt.subscribe"), 2, "{sent:?}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_refused_first_read_next_gives_the_new_image_and_oldest_the_old_then_the_new() {
    for (read_before, dropped) in [(true, false), (false, false), (true, true), (false, true)] {
        let (dir, path) = image();
        let mut rig = rig(&["rtt"], dir.path()).await;
        // A second client keeps the text of the old image in the ring, on
        // its own way to opi-hub, so the cut leaves it connected
        let Rig { _hub: hub, .. } = &rig;
        let mut other = Mcp::at(&url(hub));
        other.initialize().await;
        drained(&mut other, &rig.session).await;
        if read_before {
            first_line_only(&mut rig).await;
        }
        // No session id at all, so opi-hub refuses the read after the flash
        rig.frames
            .rewrite_on("rtt.read", &rig.session, "session_id", json!("none"));
        let result = rig
            .mcp
            .call(
                "opi_flash_and_run",
                arguments(&rig.session, &path, &json!({"idle_ms": IDLE_MS})),
            )
            .await;
        assert!(result.is_error(), "{}", result.0);
        let error = result.json();
        assert_eq!(error["flash"]["outcome"], "verified", "{error}");

        let mark = rig.frames.mark();
        if dropped {
            rig.frames.cut_where_sent("rtt.read");
        }
        let next =
            json!({"session_id": rig.session, "idle_ms": IDLE_MS, "timeout_ms": LONG_WAIT_MS});
        let read = rig.mcp.ok("opi_rtt_read", next.clone()).await;
        assert_eq!(read["text"], TICKS, "{read_before} {dropped}: {read}");
        assert_eq!(read["epoch"], 2, "{read_before} {dropped}: {read}");
        let oldest = merged(next.clone(), &json!({"from": "oldest"}));
        let read = rig.mcp.ok("opi_rtt_read", oldest).await;
        // Text never spans two epochs, so this is the old image alone
        assert_eq!(read["text"], TICKS, "{read_before} {dropped}: {read}");
        assert_eq!(read["epoch"], 1, "{read_before} {dropped}: {read}");
        let rest = merged(next, &json!({"from": read["next"]}));
        let read = rig.mcp.ok("opi_rtt_read", rest).await;
        assert_eq!(read["text"], TICKS, "{read_before} {dropped}: {read}");
        assert_eq!(read["epoch"], 2, "{read_before} {dropped}: {read}");
        assert_eq!(read["lost"], 0, "{read_before} {dropped}: {read}");
        let subscribed = count(&rig.frames.since(mark), "rtt.subscribe");
        assert_eq!(subscribed, usize::from(dropped), "{read_before} {dropped}");
        assert!(other.close().await.success());
        assert!(rig.mcp.close().await.success());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_block_sends_nothing_before_the_flash() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt"], dir.path()).await;
    drained(&mut rig.mcp, &rig.session).await;
    let mark = rig.frames.mark();

    let reply = rig
        .mcp
        .ok(
            "opi_flash_and_run",
            arguments(
                &rig.session,
                &path,
                &json!({"idle_ms": IDLE_MS, "control_block": OTHER_BLOCK}),
            ),
        )
        .await;
    assert_eq!(reply["text"], TICKS, "{reply}");
    assert!(reply["epoch"].as_u64() > Some(1), "{reply}");
    let sent = rtt_only(&rig.frames.since(mark));
    assert_eq!(sent[..2], ["flash.program", "rtt.subscribe"], "{sent:?}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tool_is_listed_with_the_flash_arguments() {
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let tools = mcp.tools().await;
    let tool = tool_named(&tools, "opi_flash_and_run");
    let required = &tool["inputSchema"]["required"];
    assert_eq!(*required, json!(["path", "format", "timeout_ms"]), "{tool}");
    assert_eq!(tool["annotations"]["destructiveHint"], true, "{tool}");
    assert!(mcp.close().await.success());
}

/// Arguments with no session named, so the server picks
fn picked(path: &str, timeout_ms: u64) -> Value {
    let mut call = arguments(
        "",
        path,
        &json!({"idle_ms": IDLE_MS, "timeout_ms": timeout_ms}),
    );
    call.as_object_mut().unwrap().remove("session_id");
    call
}

/// Call cut before the flash, its timeout failure
///
/// Cut one read end after the send, nothing changed or flashed
async fn cut_before_the_flash(rig: &mut Rig, arguments: Value) -> Value {
    let mark = rig.frames.mark();
    let started = Instant::now();
    let result = rig.mcp.call("opi_flash_and_run", arguments).await;
    let took = started.elapsed();
    assert!(took >= Duration::from_millis(READ_FLOOR_MS), "{took:?}");
    assert!(
        took < READ_END_BOUND,
        "{took:?}{}",
        rig.frames.times(started)
    );
    assert!(result.is_error(), "{}", result.0);
    let error = result.json();
    assert_eq!(error["action"], "retry_later", "{error}");
    assert_eq!(error["timeout_ms"], SHORT_WAIT_MS, "{error}");
    let sent = rig.frames.since(mark);
    for change in ["session.acquire_control", "session.attach", "flash.program"] {
        assert_eq!(count(&sent, change), 0, "{change}: {sent:?}");
    }
    assert_eq!(commands(&rig.log, "flash_program"), 0);
    rig.frames.release();
    error
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_guard_status_is_cut_at_the_read_end_and_flashes_nothing() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt"], dir.path()).await;
    rig.frames
        .hold_once("session.status", &rig.session, HOLD_ALWAYS);
    let call = arguments(&rig.session, &path, &json!({"timeout_ms": SHORT_WAIT_MS}));
    let error = cut_before_the_flash(&mut rig, call).await;
    assert!(error.get("note").is_none(), "{error}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_session_list_is_cut_at_the_read_end_and_acquires_nothing() {
    let (dir, path) = image();
    let (mut rig, hub_url) = unpicked(&[dir.path()]).await;
    common::unowned_session(&hub_url).await;
    rig.frames.hold_once("session.list", "", HOLD_ALWAYS);
    let error = cut_before_the_flash(&mut rig, picked(&path, SHORT_WAIT_MS)).await;
    assert!(error.get("note").is_none(), "{error}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_probe_list_is_cut_at_the_read_end_and_attaches_nothing() {
    let (dir, path) = image();
    let (mut rig, _) = unpicked(&[dir.path()]).await;
    rig.frames.hold_once("probe.list", "", HOLD_ALWAYS);
    let error = cut_before_the_flash(&mut rig, picked(&path, SHORT_WAIT_MS)).await;
    assert!(error.get("note").is_none(), "{error}");
    assert!(rig.mcp.close().await.success());
}

/// Hold the pick in the attach of a write call, its call id
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pick_held_by_another_call_is_cut_at_the_read_end_with_a_note() {
    let (dir, path) = image();
    let (mut rig, _) = unpicked(&[dir.path()]).await;
    let writing = pick_gated_by_a_write(&mut rig).await;
    let error = cut_before_the_flash(&mut rig, picked(&path, SHORT_WAIT_MS)).await;
    let note = error["note"].as_str().unwrap_or_default();
    assert!(note.contains("another call's session pick"), "{error}");
    assert!(note.contains("session_id"), "{error}");
    rig.frames.open_gate();
    let written = rig.mcp.call_answer(writing, "opi_memory_write").await;
    assert!(!written.is_error(), "{}", written.0);
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_guard_status_flashes_nothing() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt"], dir.path()).await;
    rig.frames.gate_once("session.status", &rig.session);
    // Receipt makes the guard read probe list after the status
    let receipt = wrong_receipt();
    let call = arguments(
        &rig.session,
        &path,
        &json!({"accept_failed_checks": receipt}),
    );
    let waiting = cancel_in_the_hold(&mut rig, "opi_flash_and_run", call, "session.status").await;
    next_read_on_time_and_no_answer(&mut rig, "opi_flash_and_run", waiting, Instant::now()).await;
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_session_list_acquires_nothing() {
    let (dir, path) = image();
    let (mut rig, hub_url) = unpicked(&[dir.path()]).await;
    let session = common::unowned_session(&hub_url).await;
    rig.session = common::id(session);
    rig.frames.gate_once("session.list", "");
    let waiting = cancel_in_the_hold(
        &mut rig,
        "opi_flash_and_run",
        picked(&path, LONG_WAIT_MS),
        "session.list",
    )
    .await;
    next_read_on_time_and_no_answer(&mut rig, "opi_flash_and_run", waiting, Instant::now()).await;
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_probe_list_attaches_nothing() {
    let (dir, path) = image();
    let (rig, hub_url) = unpicked(&[dir.path()]).await;
    let arguments = picked(&path, LONG_WAIT_MS);
    common::cancel_in_a_held_pick(rig, &hub_url, "opi_flash_and_run", arguments, "probe.list")
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_while_another_call_holds_the_pick_flashes_nothing() {
    let (dir, path) = image();
    let (mut rig, _) = unpicked(&[dir.path()]).await;
    let writing = pick_gated_by_a_write(&mut rig).await;
    let mark = rig.frames.mark();
    let flashing = rig
        .mcp
        .send_call("opi_flash_and_run", picked(&path, LONG_WAIT_MS))
        .await;
    tokio::time::sleep(QUIET).await;
    rig.mcp.cancel(flashing).await;
    tokio::time::sleep(QUIET).await;
    rig.frames.open_gate();
    let written = rig.mcp.call_answer(writing, "opi_memory_write").await;
    assert!(!written.is_error(), "{}", written.0);
    tokio::time::sleep(QUIET).await;
    // One status, from the write call, and no flash
    let sent = rig.frames.since(mark);
    assert_eq!(count(&sent, "session.status"), 1, "{sent:?}");
    assert_eq!(count(&sent, "flash.program"), 0, "{sent:?}");
    assert_eq!(commands(&rig.log, "flash_program"), 0);
    let sessions = rig.mcp.ok("opi_session_list", json!({})).await;
    rig.session = sessions["sessions"][0]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    next_read_on_time_and_no_answer(&mut rig, "opi_flash_and_run", flashing, Instant::now()).await;
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_attach_lets_it_complete_and_the_next_call_keeps_the_session() {
    let (dir, path) = image();
    let (mut rig, _) = unpicked(&[dir.path()]).await;
    rig.frames.gate_once("session.attach", "");
    // Attach answered, guard heard cancel before its read
    let waiting = cancel_in_the_hold(
        &mut rig,
        "opi_flash_and_run",
        picked(&path, LONG_WAIT_MS),
        "session.attach",
    )
    .await;

    let mark = rig.frames.mark();
    let reply = rig
        .mcp
        .ok("opi_flash_and_run", picked(&path, LONG_WAIT_MS))
        .await;
    assert_eq!(reply["text"], TICKS, "{reply}");
    let sent = rig.frames.since(mark);
    assert_eq!(count(&sent, "session.list"), 0, "{sent:?}");
    assert_eq!(count(&sent, "session.attach"), 0, "{sent:?}");
    unanswered(&mut rig.mcp, waiting, "opi_flash_and_run").await;
    assert!(rig.mcp.close().await.success());
}

/// Arguments with a receipt the guard takes after its probe list read
fn with_receipt(rig: &Rig, path: &str, timeout_ms: u64) -> Value {
    let extra = json!({"accept_failed_checks": common::receipt(), "timeout_ms": timeout_ms});
    arguments(&rig.session, path, &extra)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_receipt_probe_list_is_cut_at_the_read_end_and_flashes_nothing() {
    let (dir, path) = image();
    let mut rig = common::rtt_rig_accepting(&["rtt"], &[dir.path()], &[&common::pair()]).await;
    rig.frames.hold_once("probe.list", "", HOLD_ALWAYS);
    let call = with_receipt(&rig, &path, SHORT_WAIT_MS);
    let error = cut_before_the_flash(&mut rig, call).await;
    assert!(error.get("note").is_none(), "{error}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_receipt_probe_list_flashes_nothing() {
    let (dir, path) = image();
    let mut rig = common::rtt_rig_accepting(&["rtt"], &[dir.path()], &[&common::pair()]).await;
    rig.frames.gate_once("probe.list", "");
    let call = with_receipt(&rig, &path, LONG_WAIT_MS);
    let waiting = cancel_in_the_hold(&mut rig, "opi_flash_and_run", call, "probe.list").await;
    next_read_on_time_and_no_answer(&mut rig, "opi_flash_and_run", waiting, Instant::now()).await;
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_flash_answer_leaves_a_whole_text_window_after_it() {
    let (reply, elapsed, times) = slow_flash_searching(NEVER).await;
    assert_eq!(reply["found"], false, "{reply}");
    // The window starts at the flash answer, held past timeout_ms
    assert!(
        elapsed >= HOLD_CHANGE + Duration::from_millis(SHORT_WAIT_MS),
        "{elapsed:?}"
    );
    assert!(
        elapsed < HOLD_CHANGE + TIMEOUT_END_BOUND,
        "{elapsed:?}{times}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flash_and_run_with_erase_erases_before_the_program() {
    let (dir, path) = image();
    let mut rig = rig(&["rtt"], dir.path()).await;
    let mark = rig.frames.mark();
    let extra = json!({"idle_ms": IDLE_MS, "erase": true});
    let result = rig
        .mcp
        .call("opi_flash_and_run", arguments(&rig.session, &path, &extra))
        .await;
    assert!(!result.is_error(), "{}", result.0);
    assert_eq!(result.json()["flash"]["erased"], true, "{}", result.0);
    let flashes = rig.frames.flashes_since(mark);
    assert_eq!(flashes, ["flash.erase", "flash.program"]);
    assert!(rig.mcp.close().await.success());
}
