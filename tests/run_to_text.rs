//! Run until a text shows on RTT, in one call

mod common;

use std::time::{Duration, Instant};

use common::{
    ANSWER_BOUND, ANSWER_BYTES, BLOCK_B, CRASHES, ElfBench, FILLER, Frames, HOLD_ALWAYS,
    HOLD_CHANGE, HOLD_LONG, LOCKS, LONG_WAIT_MS, Mcp, NEVER, NEVER_TICK, QUIET, READ_END_BOUND,
    READ_FLOOR_MS, Rig, SHORT_WAIT_MS, TICKS, TIMEOUT_END_BOUND, UNKNOWN,
    block_a_then_held_unsubscribe, call_until, cancel_already_held, cancel_in_the_hold,
    cancel_in_the_status_after_the_halt, client, commands, count, dead_url, drained,
    logged_rtt_hub, next_read_on_time_and_no_answer, read_block_a, refused, rtt_rig,
    rtt_rig_ticking, scripted_session, send_into_the_hold, unanswered, until_all_text_read,
    until_closed, until_statuses, url,
};
use opi_protocol::ForceApproval;
use serde_json::{Value, json};

/// Flood lines ahead of the newest read, 300 ms at 240 lines a second
const AHEAD_LINES: u64 = 72;
/// Flood lines no test waits long enough for
const FAR_LINES: u64 = 100_000;
/// Most bytes of a found answer, the whole reply
const FOUND_BUDGET: usize = 400;
/// Timeout under the read floor of the call
const SHORT_DEADLINE_MS: u64 = 300;
/// Read hold past the deadline and before the call read floor ends
const PAST_DEADLINE: Duration = Duration::from_millis(600);

/// Statuses before the wait of a call whose reader is not connected yet:
/// one of the call, one of the reader's connection
const START_STATUSES: usize = 2;

impl Rig {
    async fn halt(&mut self) {
        self.mcp
            .ok("opi_debug_halt", json!({"session_id": self.session}))
            .await;
    }

    /// Newest whole flood line number, read from latest
    async fn newest_line(&mut self) -> u64 {
        let read = self
            .mcp
            .ok(
                "opi_rtt_read",
                json!({"session_id": self.session, "from": "latest", "max_bytes": 640,
                    "timeout_ms": LONG_WAIT_MS}),
            )
            .await;
        last_line(read["text"].as_str().unwrap()).unwrap_or_else(|| panic!("no line: {read}"))
    }

    /// Halt, then the newest whole flood line opi-hub has: with all text
    /// before the halt read, every later line comes after the next run
    async fn newest_line_at_a_halt(&mut self) -> u64 {
        self.newest_line().await;
        self.halt().await;
        let Rig { _hub: hub, .. } = &*self;
        until_all_text_read(&url(hub), &self.session).await;
        let mut ask = json!({"session_id": self.session, "from": "oldest", "max_bytes": 65536,
            "timeout_ms": SHORT_WAIT_MS});
        let mut text = String::new();
        loop {
            let read = self.mcp.ok("opi_rtt_read", ask.clone()).await;
            text.push_str(read["text"].as_str().unwrap());
            // Cut at its size, so more is kept
            if read["stopped"] != "bytes" {
                return last_line(&text).unwrap_or_else(|| panic!("no line: {read}"));
            }
            ask["from"] = json!("next");
        }
    }

    /// Call id of an RTT read that holds the reader
    async fn reading(&mut self) -> i64 {
        let mark = self.frames.mark();
        let read = json!({"session_id": self.session, "timeout_ms": 3000});
        let id = self.mcp.send_call("opi_rtt_read", read).await;
        self.frames.until_sent(mark, "rtt.read").await;
        id
    }

    fn arguments(&self, text: &str, timeout_ms: u64) -> Value {
        json!({"session_id": self.session, "text": text, "timeout_ms": timeout_ms})
    }
}

/// Number of a flood line as the needle, ten digits
fn needle(number: u64) -> String {
    format!("{number:010}")
}

/// Number of the last whole flood line in the text
fn last_line(text: &str) -> Option<u64> {
    text.split_inclusive('\n')
        .filter(|line| line.ends_with('\n'))
        .rev()
        .find_map(line_number)
}

fn line_number(line: &str) -> Option<u64> {
    line.get(..10)?.parse().ok()
}

/// State and step of a text tool on a core read as running
const RUNNING: &str = "target running: opi_rtt_read for more, opi_debug_halt to stop";

fn timed_out_summary(text: &str, timeout_ms: u64) -> String {
    format!("\"{text}\" not seen after {timeout_ms} ms; {RUNNING}")
}

fn no_run_summary(timeout_ms: u64) -> String {
    format!(
        "{timeout_ms} ms passed before the run: nothing was run, the target is halted; \
         opi_debug_run lets it run"
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flood_line_is_found_after_the_run_in_one_call() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    let wanted = rig.newest_line_at_a_halt().await + AHEAD_LINES;
    let mark = rig.frames.mark();
    let mut arguments = rig.arguments(&needle(wanted), LONG_WAIT_MS);
    arguments["max_bytes"] = json!(ANSWER_BYTES);
    arguments["halt"] = json!(false);
    let result = rig.mcp.call("opi_debug_run_to_text", arguments).await;
    assert!(!result.is_error(), "{}", result.0);
    let reply = result.json();
    assert_eq!(reply["found"], true, "{reply}");
    let text = reply["text"].as_str().unwrap();
    assert!(text.len() as u64 <= ANSWER_BYTES, "{reply}");
    let ended = text.ends_with('\n');
    let last = if ended {
        text.trim_end_matches('\n').rsplit('\n').next().unwrap()
    } else {
        text
    };
    assert!(
        last.starts_with(&needle(wanted)) || text.ends_with(&needle(wanted)),
        "{reply}"
    );
    assert!(reply["skipped"].as_u64().unwrap() > 0, "{reply}");
    assert_eq!(
        reply["summary"],
        format!(
            "\"{}\" seen; target running: opi_rtt_read for more, opi_debug_halt to stop",
            needle(wanted)
        )
    );
    assert!(result.text().len() < FOUND_BUDGET, "{}", result.text());
    // The start offset is read before the one run, nothing halted
    let sent = rig.frames.since(mark);
    let read = sent.iter().position(|method| method == "rtt.read");
    let run = sent.iter().position(|method| method == "debug.run");
    assert!(read.is_some() && read < run, "{sent:?}");
    assert_eq!(count(&sent, "debug.run"), 1, "{sent:?}");
    assert_eq!(count(&sent, "debug.halt"), 0, "{sent:?}");
    assert_eq!(commands(&rig.log, "run"), 1);
    // A later read continues right after the returned text
    let after = rig
        .mcp
        .ok(
            "opi_rtt_read",
            json!({"session_id": rig.session, "max_bytes": 64, "timeout_ms": LONG_WAIT_MS}),
        )
        .await;
    let after = after["text"].as_str().unwrap();
    if ended {
        assert!(after.starts_with(&needle(wanted + 1)), "{after}");
    } else {
        assert!(after.starts_with(' '), "{after}");
    }
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_start_is_not_run_or_halted() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    let mark = rig.frames.mark();
    let mut arguments = rig.arguments(NEVER, LONG_WAIT_MS);
    arguments["halt"] = json!(false);
    let id = rig.mcp.send_call("opi_debug_run_to_text", arguments).await;
    // The text comes once the wait has acted on one status and asked again
    until_statuses(&rig.frames, mark, START_STATUSES + 2).await;
    let line = json!(format!("{NEVER}\n"));
    rig.frames
        .answer_with("rtt.read", &rig.session, Value::Null, "text", line);
    let result = rig.mcp.call_answer(id, "opi_debug_run_to_text").await;
    assert!(!result.is_error(), "{}", result.0);
    let reply = result.json();
    assert_eq!(reply["found"], true, "{reply}");
    let sent = rig.frames.since(mark);
    assert_eq!(count(&sent, "debug.run"), 0, "{sent:?}");
    assert_eq!(count(&sent, "debug.halt"), 0, "{sent:?}");
    assert_eq!(commands(&rig.log, "run"), 0);
    assert_eq!(commands(&rig.log, "halt"), 0);
    assert!(rig.mcp.close().await.success());
}

/// Index of the first request of the method, and of the last `rtt.read`
/// before it
fn after_read(sent: &[String], method: &str) -> (usize, usize) {
    let at = sent
        .iter()
        .position(|sent| sent == method)
        .unwrap_or_else(|| panic!("no {method}: {sent:?}"));
    let read = sent[..at]
        .iter()
        .rposition(|sent| sent == "rtt.read")
        .unwrap_or_else(|| panic!("no rtt.read before {method}: {sent:?}"));
    (at, read)
}

/// Halted answer of a found: the stop, the pc and the time to the halt
fn assert_halted(reply: &Value, text: &str) {
    assert_eq!(reply["found"], true, "{reply}");
    assert_eq!(reply["halted"], true, "{reply}");
    assert!(reply["stop_reason"].is_string(), "{reply}");
    assert!(reply["pc"].is_string(), "{reply}");
    assert!(reply["halt_ms"].is_u64(), "{reply}");
    let seen = format!("\"{text}\" seen; halted");
    assert!(
        reply["summary"].as_str().unwrap().starts_with(&seen),
        "{reply}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_found_halts_right_after_the_matching_read() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    // The start read passes, the reads of the wait bring other text
    let other = json!("other line\n");
    rig.frames
        .answer_with_after("rtt.read", &rig.session, 1, Value::Null, "text", other);
    let mark = rig.frames.mark();
    let mut arguments = rig.arguments(NEVER, LONG_WAIT_MS);
    arguments["max_bytes"] = json!(ANSWER_BYTES);
    let id = rig.mcp.send_call("opi_debug_run_to_text", arguments).await;
    rig.frames.until_sent_times(mark, "rtt.read", 3).await;
    // Then one brings the match behind more text than fits in the answer
    let matching = json!(format!(
        "{}{NEVER}\n",
        "other line\n".repeat(FOUND_BUDGET / 10)
    ));
    rig.frames
        .answer_instead("rtt.read", &rig.session, Value::Null, "text", matching);
    let result = rig.mcp.call_answer(id, "opi_debug_run_to_text").await;
    assert!(!result.is_error(), "{}", result.0);
    let reply = result.json();
    assert_halted(&reply, NEVER);
    let text = reply["text"].as_str().unwrap();
    assert!(text.ends_with(&format!("{NEVER}\n")), "{reply}");
    assert_eq!(text.len() as u64, ANSWER_BYTES, "{reply}");
    assert!(result.text().len() < FOUND_BUDGET, "{}", result.text());
    let sent = rig.frames.since(mark);
    let (halt, read) = after_read(&sent, "debug.halt");
    assert_eq!(halt, read + 1, "{sent:?}");
    // The start read and two with other text came before the match
    assert!(count(&sent[..halt], "rtt.read") > 3, "{sent:?}");
    assert_eq!(
        sent[halt..],
        ["debug.halt", "session.status", "debug.read_register"],
        "{sent:?}"
    );
    assert_eq!(count(&sent, "debug.run"), 0, "{sent:?}");
    assert_eq!(commands(&rig.log, "halt"), 1);
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_found_after_the_run_halts_right_after_the_matching_read() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    let wanted = needle(rig.newest_line_at_a_halt().await + AHEAD_LINES);
    let mark = rig.frames.mark();
    let reply = rig
        .mcp
        .ok(
            "opi_debug_run_to_text",
            rig.arguments(&wanted, LONG_WAIT_MS),
        )
        .await;
    assert_halted(&reply, &wanted);
    let sent = rig.frames.since(mark);
    let (halt, read) = after_read(&sent, "debug.halt");
    assert_eq!(halt, read + 1, "{sent:?}");
    assert!(sent[..halt].contains(&"debug.run".to_owned()), "{sent:?}");
    assert_eq!(count(&sent, "debug.halt"), 1, "{sent:?}");
    // The halt before the call and the one on the match
    assert_eq!(commands(&rig.log, "halt"), 2);
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_match_read_after_the_deadline_still_halts() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    rig.newest_line().await;
    // Start read passes, the first wait read brings a line and answers
    // after the deadline, inside the read end
    let line = json!(format!("{FILLER}\n"));
    rig.frames
        .answer_with_after("rtt.read", &rig.session, 1, Value::Null, "text", line);
    rig.frames
        .hold_after("rtt.read", &rig.session, 1, PAST_DEADLINE);
    let mark = rig.frames.mark();
    let started = Instant::now();
    let reply = rig
        .mcp
        .ok(
            "opi_debug_run_to_text",
            rig.arguments(FILLER, SHORT_DEADLINE_MS),
        )
        .await;
    let took = started.elapsed();
    let sent = rig.frames.since(mark);
    // Read waits and took show where the deadline cut the wait
    let reads = rig.frames.params_since(mark, "rtt.read");
    assert_eq!(
        reply["found"], true,
        "reply {reply} sent {sent:?} reads {reads:?} took {took:?}"
    );
    assert!(took >= PAST_DEADLINE, "{took:?}");
    assert_halted(&reply, FILLER);
    let (halt, read) = after_read(&sent, "debug.halt");
    assert_eq!(halt, read + 1, "{sent:?}");
    assert_eq!(count(&sent[halt..], "session.status"), 1, "{sent:?}");
    rig.frames.release();
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_halt_on_a_session_never_held_names_acquire_control() {
    // No rig: its attach would hold the one probe. The hub gives a change
    // on a session with no controller its control: another client holds it
    let (_dir, log, hub) = logged_rtt_hub(&["rtt-flood"]).await;
    let frames = Frames::to(&hub).await;
    let holder = client(&frames.url(), "holder").await;
    let session = scripted_session(&holder).await.id().to_string();
    let mut mcp = Mcp::at(&frames.url());
    mcp.initialize().await;
    let result = mcp
        .call(
            "opi_debug_run_to_text",
            json!({"session_id": session, "text": FILLER, "timeout_ms": LONG_WAIT_MS}),
        )
        .await;
    assert!(result.is_error(), "{}", result.0);
    let error = result.json();
    assert_eq!(error["found"], true, "{error}");
    assert!(error["text"].as_str().unwrap().contains(FILLER), "{error}");
    assert!(error.get("note").is_none(), "{error}");
    assert!(error.get("halt_ms").is_none(), "{error}");
    assert!(
        error["next_step"]
            .as_str()
            .is_some_and(|step| step.starts_with("opi_session_acquire")),
        "{error}"
    );
    assert_eq!(commands(&log, "halt"), 0);
    assert!(mcp.close().await.success());
    holder.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_halt_on_a_session_taken_by_force_names_acquire_control() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    rig.newest_line().await;
    rig.frames.gate_once_after("rtt.read", &rig.session, 1);
    let mark = rig.frames.mark();
    let waiting = rig
        .mcp
        .send_call("opi_debug_run_to_text", rig.arguments(FILLER, LONG_WAIT_MS))
        .await;
    // The matching read is held: another client takes the session
    rig.frames.until_sent_times(mark, "rtt.read", 2).await;
    let other = client(&rig.frames.url(), "seizer").await;
    other
        .session(rig.session.parse().unwrap())
        .force_control(ForceApproval::Interactive, "a test takes over")
        .await
        .unwrap();
    // The force event of the hub makes this server forget the session
    let forced = |event: &Value| {
        event["method"] == "session.control_changed" && event["params"]["how"] == "force"
    };
    rig.mcp.events_until(forced).await;
    rig.frames.open_gate();
    let result = rig.mcp.call_answer(waiting, "opi_debug_run_to_text").await;
    assert!(result.is_error(), "{}", result.0);
    let error = result.json();
    assert_eq!(error["found"], true, "{error}");
    assert!(error["text"].as_str().unwrap().contains(FILLER), "{error}");
    assert!(error.get("halt_ms").is_none(), "{error}");
    assert!(error.get("note").is_none(), "{error}");
    assert_eq!(error["reason"], "no_controller", "{error}");
    assert!(
        error["next_step"]
            .as_str()
            .is_some_and(|step| step.starts_with("opi_session_acquire")),
        "{error}"
    );
    assert_eq!(commands(&rig.log, "halt"), 0);
    rig.frames.release();
    other.close().await;
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_before_the_match_sends_no_halt() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    rig.newest_line().await;
    rig.frames.gate_once_after("rtt.read", &rig.session, 1);
    let mark = rig.frames.mark();
    let waiting = rig
        .mcp
        .send_call("opi_debug_run_to_text", rig.arguments(FILLER, LONG_WAIT_MS))
        .await;
    rig.frames.until_sent_times(mark, "rtt.read", 2).await;
    rig.mcp.cancel(waiting).await;
    tokio::time::sleep(QUIET).await;
    // The matching read is answered, a halt would follow it at once
    rig.frames.open_gate();
    tokio::time::sleep(QUIET).await;
    let sent = rig.frames.since(mark);
    assert_eq!(count(&sent, "debug.halt"), 0, "{sent:?}");
    assert_eq!(commands(&rig.log, "halt"), 0);
    unanswered(&mut rig.mcp, waiting, "opi_debug_run_to_text").await;
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_halt_then_held_status_answers_timed_out_with_found() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    rig.newest_line().await;
    rig.frames.gate_once("debug.halt", &rig.session);
    let arguments = rig.arguments(FILLER, HELD_MATCH_WAIT_MS);
    let started = Instant::now();
    let (_, waiting) =
        send_into_the_hold(&mut rig, "opi_debug_run_to_text", arguments, "debug.halt").await;
    let halted = Instant::now();
    // Only the status after the halt is held, not the polls before it
    rig.frames.hold("session.status", &rig.session, HOLD_ALWAYS);
    // The halt is answered past the deadline of the call
    tokio::time::sleep(HOLD_CHANGE).await;
    rig.frames.open_gate();
    let result = rig.mcp.call_answer(waiting, "opi_debug_run_to_text").await;
    let took = started.elapsed();
    let since_halt = halted.elapsed();
    assert!(result.is_error(), "{}", result.0);
    let error = result.json();
    assert_eq!(error["timeout_ms"], HELD_MATCH_WAIT_MS, "{error}");
    assert_eq!(error["found"], true, "{error}");
    assert!(error["text"].as_str().unwrap().contains(FILLER), "{error}");
    assert!(error["halt_ms"].is_u64(), "{error}");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .ends_with("but this call halted the core after the match"),
        "{error}"
    );
    assert!(took >= HOLD_CHANGE, "{took:?}");
    assert!(
        since_halt < HOLD_CHANGE + READ_END_BOUND,
        "{since_halt:?}{}",
        rig.frames.times(halted)
    );
    assert_eq!(commands(&rig.log, "halt"), 1);
    rig.frames.release();
    assert!(rig.mcp.close().await.success());
}

/// Status reply lag after the halt, inside `READ_FLOOR` (1 s)
const STATUS_LAG: Duration = Duration::from_millis(300);

/// First match window on a busy host
const HELD_MATCH_WAIT_MS: u64 = 1000;

/// Halt answered past the deadline, the status inside `READ_FLOOR`:
/// the status read has its own bound, so the answer is the stop
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_status_after_a_late_halt_inside_the_read_floor_gives_the_stop() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    rig.newest_line().await;
    rig.frames.gate_once("debug.halt", &rig.session);
    let arguments = rig.arguments(FILLER, HELD_MATCH_WAIT_MS);
    let started = Instant::now();
    let (_, waiting) =
        send_into_the_hold(&mut rig, "opi_debug_run_to_text", arguments, "debug.halt").await;
    rig.frames.hold("session.status", &rig.session, STATUS_LAG);
    // The halt is answered past the deadline of the call
    tokio::time::sleep(HOLD_CHANGE).await;
    rig.frames.open_gate();
    let result = rig.mcp.call_answer(waiting, "opi_debug_run_to_text").await;
    let took = started.elapsed();
    assert!(!result.is_error(), "{}", result.0);
    let reply = result.json();
    assert_halted(&reply, FILLER);
    assert!(took >= HOLD_CHANGE + STATUS_LAG, "{took:?}");
    assert_eq!(commands(&rig.log, "halt"), 1);
    rig.frames.release();
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_during_the_halt_sends_nothing_more() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    rig.newest_line().await;
    rig.frames.gate_once("debug.halt", &rig.session);
    let arguments = rig.arguments(FILLER, LONG_WAIT_MS);
    let waiting =
        cancel_in_the_hold(&mut rig, "opi_debug_run_to_text", arguments, "debug.halt").await;
    assert_eq!(commands(&rig.log, "halt"), 1);
    unanswered(&mut rig.mcp, waiting, "opi_debug_run_to_text").await;
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_status_after_the_halt_ends_the_call_at_once() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    rig.newest_line().await;
    let arguments = rig.arguments(FILLER, LONG_WAIT_MS);
    let tool = "opi_debug_run_to_text";
    let (frames, session) = (&rig.frames, &rig.session);
    cancel_in_the_status_after_the_halt(&mut rig.mcp, frames, session, tool, arguments).await;
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_text_never_printed_times_out_and_leaves_it_running() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    let started = Instant::now();
    let reply = rig
        .mcp
        .ok("opi_debug_run_to_text", rig.arguments(NEVER, SHORT_WAIT_MS))
        .await;
    let took = started.elapsed();
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(reply["halted"], false, "{reply}");
    assert_eq!(reply["summary"], timed_out_summary(NEVER, SHORT_WAIT_MS));
    assert!(
        took < TIMEOUT_END_BOUND,
        "{took:?}{}",
        rig.frames.times(started)
    );
    assert_eq!(commands(&rig.log, "halt"), 0);
    assert!(rig.mcp.close().await.success());
}

/// With no text to answer with, the error names the run and the lost read
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_lost_after_the_run_with_no_text_says_that_the_target_ran() {
    let mut rig = rtt_rig(&["rtt"]).await;
    rig.halt().await;
    rig.frames.gate_once("debug.run", &rig.session);
    let mark = rig.frames.mark();
    let id = rig
        .mcp
        .send_call("opi_debug_run_to_text", rig.arguments(NEVER, LONG_WAIT_MS))
        .await;
    rig.frames.until_sent(mark, "debug.run").await;
    rig.frames.lose_a_read(&rig.session);
    rig.frames.open_gate();
    let result = rig.mcp.call_answer(id, "opi_debug_run_to_text").await;
    assert!(result.is_error(), "{}", result.0);
    let text = result.text();
    assert!(text.contains(common::READ_LOST), "{text}");
    assert!(text.contains("this call ran the target"), "{text}");
    let error = result.json();
    assert_eq!(error["action"], "check_target", "{error}");
    let step = error["next_step"].to_string();
    assert!(step.contains("opi_debug_stop_reason"), "{step}");
    assert!(rig.mcp.close().await.success());
}

/// Flood target halting itself for the reason: the stop end
async fn stops_first(reason: &str) {
    let mut rig = rtt_rig(&["rtt-flood", "--self-halt", reason]).await;
    let reply = rig
        .mcp
        .ok("opi_debug_run_to_text", rig.arguments(NEVER, LONG_WAIT_MS))
        .await;
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(reply["halted"], true, "{reply}");
    assert_eq!(reply["stop_reason"], reason, "{reply}");
    let summary = reply["summary"].as_str().unwrap();
    assert!(
        summary.starts_with(&format!("halted ({reason}) at 0x")),
        "{reply}"
    );
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_breakpoint_stop_before_the_text_answers_with_the_stop() {
    stops_first("breakpoint").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fault_before_the_text_answers_with_the_stop() {
    stops_first("fault").await;
}

/// Hub wait of each read sent from the mark on after the stop, the first is 0
fn waits_after_stop(frames: &Frames, mark: usize) -> Vec<u64> {
    let mut waits: Vec<u64> = frames
        .params_since(mark, "rtt.read")
        .iter()
        .map(|params| params["wait_ms"].as_u64().unwrap_or(0))
        .collect();
    waits.split_off(waits.iter().rposition(|wait| *wait == 0).unwrap())
}

/// Breakpoint stop whose reads carry these members, and the waits after it
async fn stopped_with(replies: &[Value]) -> (Value, Vec<u64>) {
    let mut rig = rtt_rig(&["rtt-flood", "--self-halt", "breakpoint"]).await;
    rig.frames.answer_after_stop(&rig.session, replies);
    let mark = rig.frames.mark();
    let reply = rig
        .mcp
        .ok("opi_debug_run_to_text", rig.arguments(NEVER, LONG_WAIT_MS))
        .await;
    assert_eq!(reply["stop_reason"], "breakpoint", "{reply}");
    assert_eq!(commands(&rig.log, "halt"), 0);
    let waits = waits_after_stop(&rig.frames, mark);
    assert!(rig.mcp.close().await.success());
    (reply, waits)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_halt_is_answered_with_the_reply_that_says_all_text_is_read() {
    let all_read = json!({"read_halt_seq": 7});
    let (reply, waits) = stopped_with(std::slice::from_ref(&all_read)).await;
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(waits.len(), 1, "{waits:?}");
    let (reply, waits) = stopped_with(&[json!({}), all_read]).await;
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(waits.len(), 2, "{waits:?}");
}

/// The word is opi-hub's own, it has read all text before the halt is told
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_halt_is_answered_once_opi_hub_says_all_text_is_read() {
    let mut rig = rtt_rig(&["rtt-flood", "--self-halt", "breakpoint"]).await;
    let Rig { _hub: hub, .. } = &rig;
    let hub_url = url(hub);
    // The first status after the start tells the halt
    rig.frames
        .gate_once_after("session.status", &rig.session, START_STATUSES);
    let mark = rig.frames.mark();
    let id = rig
        .mcp
        .send_call("opi_debug_run_to_text", rig.arguments(NEVER, LONG_WAIT_MS))
        .await;
    until_statuses(&rig.frames, mark, START_STATUSES + 1).await;
    assert_eq!(count(&rig.frames.since(mark), "debug.run"), 1);
    until_all_text_read(&hub_url, &rig.session).await;
    rig.frames.open_gate();
    let reply = rig
        .mcp
        .call_answer(id, "opi_debug_run_to_text")
        .await
        .json();
    assert_eq!(reply["stop_reason"], "breakpoint", "{reply}");
    assert_eq!(waits_after_stop(&rig.frames, mark), [0]);
    assert!(rig.mcp.close().await.success());
}

/// A cut reply says so while opi-hub still has text
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cut_reply_that_says_all_text_is_read_is_read_on_and_a_match_counts() {
    for stopped in ["bytes", "epoch"] {
        let cut = json!({"read_halt_seq": 7, "stopped": stopped});
        let last = json!({"read_halt_seq": 7, "text": format!("{NEVER}\n")});
        let (reply, waits) = stopped_with(&[cut, last]).await;
        assert_eq!(reply["found"], true, "{stopped}: {reply}");
        assert_eq!(reply["halted"], true, "{stopped}: {reply}");
        let text = reply["text"].as_str().unwrap();
        assert!(text.ends_with(&format!("{NEVER}\n")), "{stopped}: {reply}");
        assert_eq!(waits.len(), 2, "{stopped}: {waits:?}");
    }
}

/// An older opi-hub never says that all text is read
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_halt_with_no_word_on_the_text_is_answered_after_a_short_wait() {
    let (reply, waits) = stopped_with(&[]).await;
    assert_eq!(reply["found"], false, "{reply}");
    // Each read waits its whole time in opi-hub, so 1.5 s bound their sum
    let waited: u64 = waits.iter().sum();
    assert!(waits.len() > 2 && waited <= 1500, "{waits:?}");
}

/// Text of the read reply after a stop, never in the flood
const LAST_LINE: &str = "last line\n";

/// Members of a read reply that brings one line
fn last_line_reply() -> Value {
    json!({"text": LAST_LINE})
}

/// The text of the read after the stop is the end of the answer
fn assert_ends_with_the_last_line(reply: &Value) {
    assert!(
        reply["text"].as_str().unwrap().ends_with(LAST_LINE),
        "{reply}"
    );
}

/// The text taken before the reply that cannot be read is not lost
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_read_in_the_wait_for_the_last_lines_answers_the_text_and_the_failure() {
    // The reply before the broken one brings the text, whatever opi-hub has
    let mut rig = rtt_rig(&["rtt-flood", "--self-halt", "breakpoint"]).await;
    rig.frames
        .answer_after_stop(&rig.session, &[last_line_reply(), json!({"text": 5})]);
    let reply = rig
        .mcp
        .ok("opi_debug_run_to_text", rig.arguments(NEVER, LONG_WAIT_MS))
        .await;
    assert_ends_with_the_last_line(&reply);
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(reply["halted"], true, "{reply}");
    assert!(reply["ended_by"].is_string(), "{reply}");
    let summary = reply["summary"].as_str().unwrap();
    assert!(summary.contains(" not seen: the read failed "), "{reply}");
    let halted = "; target halted: opi_debug_stop_reason says why";
    assert!(summary.ends_with(halted), "{reply}");
    assert!(rig.mcp.close().await.success());
}

/// As above with the halt seen before any text reached opi-hub
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_read_after_a_halt_seen_before_the_text_answers_the_text_and_the_failure() {
    // opi-hub reads no text itself. The first read after the stop has none,
    // then comes the text, then the broken reply
    let args = ["rtt-flood", "--self-halt", "breakpoint"];
    let mut rig = rtt_rig_ticking(&args, &[], NEVER_TICK).await;
    let replies = [json!({"text": ""}), last_line_reply(), json!({"text": 5})];
    rig.frames.answer_after_stop(&rig.session, &replies);
    let reply = rig
        .mcp
        .ok("opi_debug_run_to_text", rig.arguments(NEVER, LONG_WAIT_MS))
        .await;
    // No read before the stop had text
    assert_eq!(reply["text"], LAST_LINE, "{reply}");
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(reply["halted"], true, "{reply}");
    assert!(reply["ended_by"].is_string(), "{reply}");
    let summary = reply["summary"].as_str().unwrap();
    assert!(summary.contains(" not seen: the read failed "), "{reply}");
    let halted = "; target halted: opi_debug_stop_reason says why";
    assert!(summary.ends_with(halted), "{reply}");
    assert!(rig.mcp.close().await.success());
}

/// Only a halt has last lines to wait for
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lock_up_in_the_wait_gets_one_read() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    let mark = rig.frames.mark();
    let id = rig
        .mcp
        .send_call("opi_debug_run_to_text", rig.arguments(NEVER, LONG_WAIT_MS))
        .await;
    // The start is over once the wait reads
    rig.frames.until_sent_times(mark, "rtt.read", 2).await;
    rig.frames.answer_with(
        "session.status",
        &rig.session,
        Value::Null,
        "run_state",
        json!("locked_up"),
    );
    let reply = rig
        .mcp
        .call_answer(id, "opi_debug_run_to_text")
        .await
        .json();
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(waits_after_stop(&rig.frames, mark), [0]);
    assert!(rig.mcp.close().await.success());
}

/// Timeout of the call whose read after the lock-up is held: the read is cut
/// then. No limit under test, only room for a slow start of the call
const LOCK_UP_WAIT_MS: u64 = 2000;

/// A lock-up has no last lines: its answer never says opi-hub has not read
/// them, also when its one read is cut at the read end of the call
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lock_up_whose_read_is_cut_does_not_say_text_is_unread() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    // The first status after the start tells the lock-up
    let locked_up = json!("locked_up");
    rig.frames.answer_with_after(
        "session.status",
        &rig.session,
        START_STATUSES,
        Value::Null,
        "run_state",
        locked_up,
    );
    rig.frames
        .gate_once_after("session.status", &rig.session, START_STATUSES);
    let mark = rig.frames.mark();
    let started = Instant::now();
    let id = rig
        .mcp
        .send_call(
            "opi_debug_run_to_text",
            rig.arguments(NEVER, LOCK_UP_WAIT_MS),
        )
        .await;
    until_statuses(&rig.frames, mark, START_STATUSES + 1).await;
    // No read is sent while the status is held, so the next one is the
    // read after the lock-up
    rig.frames.hold_once("rtt.read", &rig.session, HOLD_ALWAYS);
    rig.frames.open_gate();
    let reply = rig
        .mcp
        .call_answer(id, "opi_debug_run_to_text")
        .await
        .json();
    let took = started.elapsed();
    assert_eq!(reply["found"], false, "{reply}");
    let summary = reply["summary"].as_str().unwrap();
    // The lock-up ended the call, not its deadline, and its read was cut
    assert!(!summary.contains(" not seen after "), "{reply}");
    assert!(
        took >= Duration::from_millis(LOCK_UP_WAIT_MS),
        "{took:?} {reply}"
    );
    assert!(
        !summary.contains("has not said that it read all text"),
        "{reply}"
    );
    rig.frames.release();
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_wait_for_the_last_lines_ends_the_call() {
    let mut rig = rtt_rig(&["rtt-flood", "--self-halt", "breakpoint"]).await;
    // No read after the stop says that all text is read, so the wait comes
    rig.frames.answer_after_stop(&rig.session, &[]);
    // The first status after the start tells the halt
    rig.frames
        .gate_once_after("session.status", &rig.session, START_STATUSES);
    let mark = rig.frames.mark();
    let id = rig
        .mcp
        .send_call("opi_debug_run_to_text", rig.arguments(NEVER, LONG_WAIT_MS))
        .await;
    until_statuses(&rig.frames, mark, START_STATUSES + 1).await;
    assert_eq!(count(&rig.frames.since(mark), "debug.run"), 1);
    // No read is sent while the status is held, so the second one from here
    // is the first with a wait after the halt
    let halted = rig.frames.mark();
    rig.frames.gate_once_after("rtt.read", &rig.session, 1);
    rig.frames.open_gate();
    rig.frames.until_sent_times(halted, "rtt.read", 2).await;
    cancel_already_held(&mut rig, id).await;
    unanswered(&mut rig.mcp, id, "opi_debug_run_to_text").await;
    assert!(rig.mcp.close().await.success());
}

/// Stop with its reason and the text read before it, the pc read refused
fn assert_stop_without_pc(reply: &Value) {
    assert_eq!(reply["halted"], true, "{reply}");
    assert_eq!(reply["stop_reason"], "breakpoint", "{reply}");
    assert_ne!(reply["text"], "", "{reply}");
    assert!(reply["ended_by"].is_string(), "{reply}");
    assert!(reply["summary"].is_string(), "{reply}");
    for absent in ["pc", "halt_ms"] {
        assert!(reply.get(absent).is_none(), "{absent}: {reply}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_pc_read_after_the_stop_keeps_the_text() {
    let mut rig = rtt_rig(&["rtt-flood", "--self-halt", "breakpoint"]).await;
    // The read after the stop brings the text, whatever opi-hub has
    let all_read = common::merged(last_line_reply(), &json!({"read_halt_seq": 7}));
    rig.frames.answer_after_stop(&rig.session, &[all_read]);
    rig.frames.refuse_a_pc_read(&rig.session);
    let reply = rig
        .mcp
        .ok("opi_debug_run_to_text", rig.arguments(NEVER, LONG_WAIT_MS))
        .await;
    assert_eq!(reply["found"], false, "{reply}");
    assert_stop_without_pc(&reply);
    assert_ends_with_the_last_line(&reply);
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_pc_read_after_a_match_in_the_last_lines_keeps_the_match() {
    let mut rig = rtt_rig(&["rtt-flood", "--self-halt", "breakpoint"]).await;
    let oldest = json!({"session_id": rig.session, "from": "oldest", "max_bytes": 640,
        "timeout_ms": SHORT_WAIT_MS});
    let started = Instant::now();
    // The core halts at its first status, maybe before the first line, and
    // a halted core brings no more text: run it again until a line is kept
    let (read, number) = loop {
        let read = rig.mcp.ok("opi_rtt_read", oldest.clone()).await;
        if let Some(number) = last_line(read["text"].as_str().unwrap()) {
            break (read, number);
        }
        assert!(started.elapsed() < ANSWER_BOUND, "no line: {read}");
        rig.mcp
            .ok("opi_debug_run", json!({"session_id": rig.session}))
            .await;
    };
    let text = read["text"].as_str().unwrap();
    let passed = needle(number);
    let before = read["next"].as_u64().unwrap() - text.len() as u64;
    // The answer has room for the whole read after the stop: the line is at
    // its start, any amount of text after it
    let mut arguments = rig.arguments(&passed, LONG_WAIT_MS);
    arguments["max_bytes"] = json!(65536);
    // The first status is of the start, the second one sees the stop
    rig.frames
        .gate_once_after("session.status", &rig.session, 1);
    let mark = rig.frames.mark();
    let id = rig.mcp.send_call("opi_debug_run_to_text", arguments).await;
    until_statuses(&rig.frames, mark, 2).await;
    // Only the read after the stop is asked for text from before the call,
    // which opi-hub still has
    rig.frames
        .rewrite_on("rtt.read", &rig.session, "from", json!(before));
    rig.frames.refuse_a_pc_read(&rig.session);
    rig.frames.open_gate();
    let result = rig.mcp.call_answer(id, "opi_debug_run_to_text").await;
    let reply = result.json();
    assert!(!result.is_error(), "{reply}");
    assert_eq!(reply["found"], true, "{reply}");
    assert!(reply["text"].as_str().unwrap().contains(&passed), "{reply}");
    assert_stop_without_pc(&reply);
    assert_eq!(count(&rig.frames.since(mark), "debug.halt"), 0);
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_pc_read_after_the_halt_of_a_match_fails_with_the_match() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    // The first read of the wait brings the match
    let line = json!(format!("{NEVER}\n"));
    rig.frames
        .answer_with_after("rtt.read", &rig.session, 1, Value::Null, "text", line);
    rig.frames.refuse_a_pc_read(&rig.session);
    let result = rig
        .mcp
        .call("opi_debug_run_to_text", rig.arguments(NEVER, LONG_WAIT_MS))
        .await;
    let error = result.json();
    assert!(result.is_error(), "{error}");
    assert_eq!(error["found"], true, "{error}");
    assert!(error["text"].as_str().unwrap().contains(NEVER), "{error}");
    assert!(error["halt_ms"].is_u64(), "{error}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_pc_read_after_the_stop_with_no_text_says_that_the_target_ran() {
    let mut rig = rtt_rig(&["rtt", "--self-halt", "breakpoint"]).await;
    drained(&mut rig.mcp, &rig.session).await;
    rig.frames.refuse_a_pc_read(&rig.session);
    let result = rig
        .mcp
        .call("opi_debug_run_to_text", rig.arguments(NEVER, LONG_WAIT_MS))
        .await;
    assert!(result.is_error(), "{}", result.0);
    let error = result.json();
    assert!(error.get("text").is_none(), "{error}");
    assert!(
        result.text().contains("this call ran the target"),
        "{error}"
    );
    assert_eq!(error["action"], "check_target", "{error}");
    let step = error["next_step"].as_str().unwrap();
    assert!(step.contains("opi_debug_stop_reason"), "{step}");
    assert!(rig.mcp.close().await.success());
}

/// Nothing read or changed after the mark, at relay and worker
fn assert_untouched(frames: &Frames, mark: usize, log: &std::path::Path) {
    let sent = frames.since(mark);
    for method in ["rtt.read", "rtt.subscribe", "debug.run", "debug.halt"] {
        assert_eq!(count(&sent, method), 0, "{method}: {sent:?}");
    }
    for command in ["rtt_attach", "halt"] {
        assert_eq!(commands(log, command), 0, "{command}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_locked_up_start_reads_and_changes_nothing() {
    let (bench, frames) = ElfBench::held(&LOCKS).await;
    let (mut bench, session) = bench.lock_up().await;
    let mark = frames.mark();
    let reply = bench
        .mcp
        .ok(
            "opi_debug_run_to_text",
            json!({"session_id": session, "text": "ready", "timeout_ms": SHORT_WAIT_MS}),
        )
        .await;
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(
        reply["summary"],
        "locked up: opi_debug_halt, then opi_debug_stack_trace; \
         if it has no frames, opi_debug_stop_reason with registers true"
    );
    assert_untouched(&frames, mark, &bench.log);
    // Only the run of opi_debug_run
    assert_eq!(commands(&bench.log, "run"), 1);
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_detached_start_reads_and_changes_nothing() {
    let (bench, frames) = ElfBench::held(&CRASHES).await;
    let (mut bench, opener, id) = bench.lose_worker().await;
    let mark = frames.mark();
    // A not-started call sends nothing, so calling until detached is safe
    let reply = call_until(
        &mut bench.mcp,
        "opi_debug_run_to_text",
        json!({"session_id": id, "text": "ready", "timeout_ms": 1}),
        "detached",
    )
    .await;
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(
        reply["summary"],
        "detached (worker_start_failed): opi_session_attach"
    );
    assert_untouched(&frames, mark, &bench.log);
    assert_eq!(commands(&bench.log, "run"), 0);
    opener.close().await;
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_match_in_the_start_read_of_a_halted_start_sends_no_halt_and_reads_the_state() {
    let mut rig = rtt_rig(&["rtt"]).await;
    drained(&mut rig.mcp, &rig.session).await;
    rig.halt().await;
    // The start read asks for the newest text; asked for the oldest, the
    // hub answers it with the text from before the halt
    rig.frames
        .rewrite_on("rtt.read", &rig.session, "from", json!("oldest"));
    let mark = rig.frames.mark();
    let reply = rig
        .mcp
        .ok(
            "opi_debug_run_to_text",
            rig.arguments("tick 1", LONG_WAIT_MS),
        )
        .await;
    assert_eq!(reply["found"], true, "{reply}");
    assert_eq!(reply["text"], TICKS, "{reply}");
    assert!(reply.get("halt_ms").is_none(), "{reply}");
    assert_eq!(
        reply["summary"],
        "\"tick 1\" seen; target halted: opi_debug_stop_reason says why"
    );
    // The state at the start, the one read, the state for the answer
    assert_eq!(
        rig.frames.since(mark),
        ["session.status", "rtt.read", "session.status"]
    );
    assert_eq!(commands(&rig.log, "run"), 0);
    // Only the halt before the call
    assert_eq!(commands(&rig.log, "halt"), 1);
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn text_read_before_the_call_does_not_match() {
    let mut rig = rtt_rig(&["rtt"]).await;
    drained(&mut rig.mcp, &rig.session).await;
    let reply = rig
        .mcp
        .ok(
            "opi_debug_run_to_text",
            rig.arguments("tick 1", SHORT_WAIT_MS),
        )
        .await;
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(reply["summary"], timed_out_summary("tick 1", SHORT_WAIT_MS));
    assert!(rig.mcp.close().await.success());

    let mut rig = rtt_rig(&["rtt-flood"]).await;
    let passed = needle(rig.newest_line().await - 5);
    let reply = rig
        .mcp
        .ok(
            "opi_debug_run_to_text",
            rig.arguments(&passed, SHORT_WAIT_MS),
        )
        .await;
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(reply["summary"], timed_out_summary(&passed, SHORT_WAIT_MS));
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_arguments_are_named_and_nothing_is_sent() {
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;
    let session = UNKNOWN.to_string();
    let long = "x".repeat(257);
    let cases = [
        (
            json!({"text": "", "timeout_ms": 500}),
            "text",
            "0 bytes is not from 1 to 256",
        ),
        (
            json!({"text": long, "timeout_ms": 500}),
            "text",
            "257 bytes is not from 1 to 256",
        ),
        (
            json!({"text": "ready", "max_bytes": 0, "timeout_ms": 500}),
            "max_bytes",
            "0 is not from 1 to 65536",
        ),
        (
            json!({"text": "ready", "max_bytes": 65_537, "timeout_ms": 500}),
            "max_bytes",
            "65537 is not from 1 to 65536",
        ),
        (json!({"timeout_ms": 500}), "text", "missing field `text`"),
    ];
    for (mut arguments, name, problem) in cases {
        arguments["session_id"] = json!(session);
        refused(&mut mcp, "opi_debug_run_to_text", arguments, name, problem).await;
    }
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_frees_the_reader_and_the_next_read_is_on_time() {
    let mut rig = rtt_rig(&["rtt"]).await;
    drained(&mut rig.mcp, &rig.session).await;
    let mark = rig.frames.mark();
    let waiting = rig
        .mcp
        .send_call("opi_debug_run_to_text", rig.arguments(NEVER, LONG_WAIT_MS))
        .await;
    // The first read is the start read, the second one waits
    rig.frames.until_sent_times(mark, "rtt.read", 2).await;
    let started = Instant::now();
    rig.mcp.cancel(waiting).await;
    let next =
        next_read_on_time_and_no_answer(&mut rig, "opi_debug_run_to_text", waiting, started).await;
    // Cancel closed the reader: the next read subscribes, RTT attaches
    assert_eq!(next["text"], TICKS, "{next}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_timed_out_read_closes_the_reader_so_the_late_reply_never_lands() {
    let mut rig = rtt_rig(&["rtt"]).await;
    drained(&mut rig.mcp, &rig.session).await;
    // The server connection and the reader connection
    let open = rig.frames.open();
    rig.frames.hold_once("rtt.read", &rig.session, HOLD_LONG);
    let cut = rig
        .mcp
        .ok("opi_debug_run_to_text", rig.arguments(NEVER, SHORT_WAIT_MS))
        .await;
    assert_eq!(cut["summary"], timed_out_summary(NEVER, SHORT_WAIT_MS));
    until_closed(|| rig.frames.open() != open).await;
    assert_eq!(
        rig.frames.open(),
        open - 1,
        "reader still open after the cut read"
    );

    let mark = rig.frames.mark();
    let next = rig
        .mcp
        .ok(
            "opi_rtt_read",
            json!({"session_id": rig.session, "timeout_ms": 2000, "idle_ms": 300}),
        )
        .await;
    assert_eq!(next["text"], TICKS, "{next}");
    // A new connection: subscribed before its first read
    let sent = rig.frames.since(mark);
    let subscribe = sent.iter().position(|method| method == "rtt.subscribe");
    let read = sent.iter().position(|method| method == "rtt.read");
    assert_eq!(count(&sent, "rtt.subscribe"), 1, "{sent:?}");
    assert!(subscribe < read, "{sent:?}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finished_text_run_keeps_the_reader_for_the_next_read() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    let found = rig
        .mcp
        .ok("opi_debug_run_to_text", rig.arguments(FILLER, LONG_WAIT_MS))
        .await;
    assert_eq!(found["found"], true, "{found}");

    let mark = rig.frames.mark();
    let next = rig
        .mcp
        .ok(
            "opi_rtt_read",
            json!({"session_id": rig.session, "timeout_ms": SHORT_WAIT_MS}),
        )
        .await;
    assert!(next["text"].as_str().unwrap().contains(FILLER), "{next}");
    let sent = rig.frames.since(mark);
    assert_eq!(count(&sent, "rtt.subscribe"), 0, "{sent:?}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_rtt_read_during_the_wait_waits_its_turn() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    let far = needle(rig.newest_line().await + FAR_LINES);
    let mut arguments = rig.arguments(&far, 1500);
    arguments["max_bytes"] = json!(ANSWER_BYTES);
    let mark = rig.frames.mark();
    let waiting = rig.mcp.send_call("opi_debug_run_to_text", arguments).await;
    // The first read is the start read, the second one waits
    rig.frames.until_sent_times(mark, "rtt.read", 2).await;
    let queued = rig
        .mcp
        .ok(
            "opi_rtt_read",
            json!({"session_id": rig.session, "timeout_ms": SHORT_WAIT_MS}),
        )
        .await;
    assert_eq!(queued["stopped"], "timeout", "{queued}");
    assert_eq!(queued["text"], "", "{queued}");
    let reply = rig
        .mcp
        .call_answer(waiting, "opi_debug_run_to_text")
        .await
        .json();
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(reply["summary"], timed_out_summary(&far, 1500));
    let last = last_line(reply["text"].as_str().unwrap()).unwrap();
    let after = rig
        .mcp
        .ok(
            "opi_rtt_read",
            json!({"session_id": rig.session, "max_bytes": 640, "timeout_ms": LONG_WAIT_MS}),
        )
        .await;
    let first = line_number(after["text"].as_str().unwrap()).unwrap();
    assert!(first > last, "{first} after {last}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_reader_runs_nothing() {
    let mut rig = rtt_rig(&["rtt"]).await;
    drained(&mut rig.mcp, &rig.session).await;
    rig.halt().await;
    let holding = rig.reading().await;
    let mark = rig.frames.mark();
    let reply = rig
        .mcp
        .ok(
            "opi_debug_run_to_text",
            rig.arguments("ready", SHORT_WAIT_MS),
        )
        .await;
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(reply["halted"], true, "{reply}");
    assert_eq!(
        reply["summary"],
        "\"ready\" not seen: channel 0 was read by another call for 500 ms; nothing was run; \
         target halted; call again when that read has ended"
    );
    assert_eq!(count(&rig.frames.since(mark), "debug.run"), 0);
    assert_eq!(commands(&rig.log, "run"), 0);
    rig.mcp.call_answer(holding, "opi_rtt_read").await;
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_core_that_stopped_behind_a_busy_reader_is_not_called_running() {
    let mut rig = rtt_rig(&["rtt"]).await;
    drained(&mut rig.mcp, &rig.session).await;
    let holding = rig.reading().await;
    // The start status says running, the one for the answer halted
    let halted = json!("halted");
    rig.frames.answer_with_after(
        "session.status",
        &rig.session,
        1,
        Value::Null,
        "run_state",
        halted,
    );
    let arguments = rig.arguments(NEVER, SHORT_WAIT_MS);
    let reply = rig.mcp.call("opi_debug_run_to_text", arguments).await;
    assert!(!reply.is_error(), "{}", reply.0);
    let reply = reply.json();
    assert_eq!(reply["halted"], true, "{reply}");
    assert_eq!(
        reply["summary"],
        format!(
            "\"{NEVER}\" not seen: channel 0 was read by another call for {SHORT_WAIT_MS} ms; \
             nothing was run; target halted; call again when that read has ended"
        )
    );
    rig.mcp.call_answer(holding, "opi_rtt_read").await;
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_reader_and_a_held_status_leave_the_state_unknown() {
    let mut rig = rtt_rig(&["rtt"]).await;
    drained(&mut rig.mcp, &rig.session).await;
    let holding = rig.reading().await;
    // The start status passes, the one for the answer is held
    rig.frames
        .hold_after("session.status", &rig.session, 1, common::HOLD_LONG);
    let arguments = rig.arguments(NEVER, SHORT_WAIT_MS);
    let reply = rig.mcp.ok("opi_debug_run_to_text", arguments).await;
    assert_eq!(reply.get("halted"), Some(&Value::Null), "{reply}");
    assert_eq!(
        reply["summary"],
        format!(
            "\"{NEVER}\" not seen: channel 0 was read by another call for {SHORT_WAIT_MS} ms; \
             nothing was run; target state not known; call again when that read has ended"
        )
    );
    rig.frames.release();
    rig.mcp.call_answer(holding, "opi_rtt_read").await;
    assert!(rig.mcp.close().await.success());
}

/// A running flood with the reply after skip matching requests held
async fn held_ends_on_time(method: &str, skip: usize) {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    rig.newest_line().await;
    let arguments = rig.arguments(NEVER, SHORT_WAIT_MS);
    let state = if method == "session.status" {
        common::STATE_NOT_KNOWN
    } else {
        RUNNING
    };
    let summary = format!("\"{NEVER}\" not seen after {SHORT_WAIT_MS} ms; {state}");
    common::held_ends_on_time(
        rig,
        method,
        skip,
        "opi_debug_run_to_text",
        arguments,
        &summary,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_rtt_read_ends_with_the_timeout_answer() {
    // The start read passes, the first read of the wait is held
    held_ends_on_time("rtt.read", 1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_status_ends_with_the_timeout_answer() {
    // The start status passes, the first status of the wait is held
    held_ends_on_time("session.status", 1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_run_is_waited_for_not_cut() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    rig.newest_line().await;
    rig.halt().await;
    rig.frames.hold("debug.run", &rig.session, HOLD_CHANGE);
    let mark = rig.frames.mark();
    let started = Instant::now();
    let reply = rig
        .mcp
        .ok("opi_debug_run_to_text", rig.arguments(NEVER, SHORT_WAIT_MS))
        .await;
    let took = started.elapsed();
    assert_eq!(reply["found"], false, "{reply}");
    assert!(took >= HOLD_CHANGE, "{took:?}");
    assert_eq!(commands(&rig.log, "run"), 1);
    // The wait on the run is not in the timeout, so a read follows it
    let sent = rig.frames.since(mark);
    let run = sent
        .iter()
        .position(|method| method == "debug.run")
        .unwrap();
    assert!(count(&sent[run..], "rtt.read") >= 1, "{sent:?}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_session_is_refused_as_rtt_read() {
    let rig = rtt_rig(&["rtt"]).await;
    let mut mcp = rig.mcp;
    let session = UNKNOWN.to_string();
    let read = mcp
        .call(
            "opi_rtt_read",
            json!({"session_id": session, "timeout_ms": SHORT_WAIT_MS}),
        )
        .await;
    let result = mcp
        .call(
            "opi_debug_run_to_text",
            json!({"session_id": session, "text": "ready", "timeout_ms": SHORT_WAIT_MS}),
        )
        .await;
    assert!(read.is_error() && result.is_error(), "{}", result.0);
    assert_eq!(result.json()["code"], read.json()["code"], "{}", result.0);
    assert!(result.json()["code"].is_i64(), "{}", result.0);
    assert_eq!(commands(&rig.log, "rtt_attach"), 0);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_text_limit_counts_bytes_not_characters() {
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;
    let session = UNKNOWN.to_string();
    // Two bytes each: 128 fill the limit, 129 are over it
    let fits = "é".repeat(128);
    let over = "é".repeat(129);
    let result = mcp
        .call(
            "opi_debug_run_to_text",
            // Read window past the 2 s client connect bound on any OS
            json!({"session_id": session, "text": fits, "timeout_ms": LONG_WAIT_MS}),
        )
        .await;
    assert!(result.text().contains("cannot connect"), "{}", result.0);
    refused(
        &mut mcp,
        "opi_debug_run_to_text",
        json!({"session_id": session, "text": over, "timeout_ms": SHORT_WAIT_MS}),
        "text",
        "258 bytes is not from 1 to 256",
    )
    .await;
    assert!(mcp.close().await.success());
}

/// Start read hold past the timeout but inside the 1 s read end
const HOLD_PAST_TIMEOUT: Duration = Duration::from_millis(750);

/// Read end of a `SHORT_WAIT_MS` call after its connect: the 1 s floor
const READ_END: Duration = Duration::from_millis(READ_FLOOR_MS);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_halted_start_whose_start_read_ends_late_runs_nothing() {
    // The start read cut at the read end, then answered after the timeout
    for hold in [HOLD_ALWAYS, HOLD_PAST_TIMEOUT] {
        let mut rig = rtt_rig(&["rtt-flood"]).await;
        rig.newest_line().await;
        rig.halt().await;
        rig.frames.hold("rtt.read", &rig.session, hold);
        let mark = rig.frames.mark();
        let started = Instant::now();
        let reply = rig
            .mcp
            .ok("opi_debug_run_to_text", rig.arguments(NEVER, SHORT_WAIT_MS))
            .await;
        let took = started.elapsed();
        assert!(took >= hold.min(READ_END), "{hold:?}: {took:?}");
        assert_eq!(reply["found"], false, "{hold:?}: {reply}");
        assert_eq!(reply["halted"], true, "{hold:?}: {reply}");
        assert_eq!(
            reply["summary"],
            format!(
                "{SHORT_WAIT_MS} ms passed before the run: nothing was run, the target is \
                 halted; opi_debug_run lets it run"
            ),
            "{hold:?}"
        );
        assert!(
            took < READ_END_BOUND,
            "{hold:?}: {took:?}{}",
            rig.frames.times(started)
        );
        let sent = rig.frames.since(mark);
        assert_eq!(count(&sent, "rtt.read"), 1, "{hold:?}: {sent:?}");
        assert_eq!(count(&sent, "debug.run"), 0, "{hold:?}: {sent:?}");
        assert_eq!(commands(&rig.log, "run"), 0, "{hold:?}");
        rig.frames.release();
        assert!(rig.mcp.close().await.success());
    }
}

/// Halted start whose first read subscribes, the subscribe held past the
/// timeout as the search of RAM for the block holds it
async fn halted_start_with_a_held_subscribe(control_block: Option<&str>) -> Value {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    rig.halt().await;
    rig.frames.hold("rtt.subscribe", &rig.session, HOLD_ALWAYS);
    let mark = rig.frames.mark();
    let mut arguments = rig.arguments(NEVER, SHORT_WAIT_MS);
    if let Some(block) = control_block {
        arguments["control_block"] = json!(block);
    }
    let started = Instant::now();
    let reply = rig.mcp.ok("opi_debug_run_to_text", arguments).await;
    let took = started.elapsed();
    assert!(took >= READ_END, "{took:?}");
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(reply["halted"], true, "{reply}");
    assert!(
        took < READ_END_BOUND,
        "{took:?}{}",
        rig.frames.times(started)
    );
    let sent = rig.frames.since(mark);
    assert_eq!(count(&sent, "rtt.subscribe"), 1, "{sent:?}");
    assert_eq!(count(&sent, "debug.run"), 0, "{sent:?}");
    assert_eq!(commands(&rig.log, "run"), 0);
    rig.frames.release();
    assert!(rig.mcp.close().await.success());
    reply
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_halted_start_cut_by_the_block_search_names_control_block() {
    let reply = halted_start_with_a_held_subscribe(None).await;
    assert_eq!(
        reply["summary"],
        format!(
            "{SHORT_WAIT_MS} ms passed before the run: nothing was run, the target is halted; \
             opi-hub's search of RAM for the RTT block used the time; call again with \
             control_block, the _SEGGER_RTT address opi_elf_symbols gives, to skip the search"
        )
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_halted_start_with_a_control_block_cut_keeps_the_run_step() {
    let reply = halted_start_with_a_held_subscribe(Some("0x24000000")).await;
    assert_eq!(
        reply["summary"],
        format!(
            "{SHORT_WAIT_MS} ms passed before the run: nothing was run, the target is \
             halted; opi_debug_run lets it run"
        )
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_halted_start_on_a_kept_block_cut_keeps_the_run_step() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    rig.halt().await;
    // A call cut while subscribing keeps its block and closes the reading
    rig.frames.hold("rtt.subscribe", &rig.session, HOLD_LONG);
    let mut arguments = rig.arguments(NEVER, SHORT_WAIT_MS);
    arguments["control_block"] = json!("0x24000000");
    rig.mcp.ok("opi_debug_run_to_text", arguments).await;
    rig.frames.release();
    rig.frames.hold("rtt.subscribe", &rig.session, HOLD_LONG);
    let mark = rig.frames.mark();
    let reply = rig
        .mcp
        .ok("opi_debug_run_to_text", rig.arguments(NEVER, SHORT_WAIT_MS))
        .await;
    assert_eq!(
        reply["summary"],
        format!(
            "{SHORT_WAIT_MS} ms passed before the run: nothing was run, the target is \
             halted; opi_debug_run lets it run"
        )
    );
    let sent = rig.frames.since(mark);
    assert_eq!(count(&sent, "rtt.subscribe"), 1, "{sent:?}");
    assert_eq!(count(&sent, "debug.run"), 0, "{sent:?}");
    rig.frames.release();
    assert!(rig.mcp.close().await.success());
}

/// Run to text arguments naming block B
fn with_block_b(mut arguments: Value) -> Value {
    arguments["control_block"] = json!(BLOCK_B);
    arguments
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_unsubscribe_on_a_halted_start_runs_nothing_by_the_read_end() {
    let mut rig = rtt_rig(&["rtt"]).await;
    rig.halt().await;
    block_a_then_held_unsubscribe(&mut rig).await;
    let mark = rig.frames.mark();
    let started = Instant::now();
    let reply = rig
        .mcp
        .ok(
            "opi_debug_run_to_text",
            with_block_b(rig.arguments(NEVER, SHORT_WAIT_MS)),
        )
        .await;
    let took = started.elapsed();
    assert!(took >= READ_END, "{took:?}: {reply}");
    assert!(
        took < READ_END_BOUND,
        "{took:?}: {reply}{}",
        rig.frames.times(started)
    );
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(reply["halted"], true, "{reply}");
    assert_eq!(reply["summary"], no_run_summary(SHORT_WAIT_MS), "{reply}");
    assert_eq!(count(&rig.frames.since(mark), "debug.run"), 0);
    assert_eq!(commands(&rig.log, "run"), 0);
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_unsubscribe_on_a_running_start_times_out_by_the_read_end() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    block_a_then_held_unsubscribe(&mut rig).await;
    let started = Instant::now();
    let reply = rig
        .mcp
        .ok(
            "opi_debug_run_to_text",
            with_block_b(rig.arguments(NEVER, SHORT_WAIT_MS)),
        )
        .await;
    let took = started.elapsed();
    assert!(took >= READ_END, "{took:?}: {reply}");
    assert!(
        took < READ_END_BOUND,
        "{took:?}: {reply}{}",
        rig.frames.times(started)
    );
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(reply["halted"], false, "{reply}");
    assert_eq!(
        reply["summary"],
        timed_out_summary(NEVER, SHORT_WAIT_MS),
        "{reply}"
    );
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_block_answered_on_time_is_kept_and_the_text_found() {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    read_block_a(&mut rig).await;
    let mark = rig.frames.mark();
    let reply = rig
        .mcp
        .ok(
            "opi_debug_run_to_text",
            with_block_b(rig.arguments(FILLER, LONG_WAIT_MS)),
        )
        .await;
    assert_eq!(reply["found"], true, "{reply}");
    let sent = rig.frames.since(mark);
    assert_eq!(count(&sent, "rtt.unsubscribe"), 1, "{sent:?}");
    assert_eq!(count(&sent, "rtt.subscribe"), 1, "{sent:?}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_session_list_in_the_pick_is_cut_at_the_read_end() {
    common::pick_cut_at_the_read_end("opi_debug_run_to_text").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_pick_sends_nothing_after_it() {
    common::pick_cancel_sends_nothing("opi_debug_run_to_text").await;
}
