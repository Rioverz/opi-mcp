//! Run until a word reaches a value, and a cancelled call stops

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{
    AT_LEAST, AT_LEAST_DATA, BP, BREAKPOINTS, CHANGE_BOUND, FAULTS, Frames, HALT_BOUND, HITS,
    HOLD_ALWAYS, HOLD_CHANGE, HOLD_LONG, LONG_WAIT_MS, Mcp, PROBE, QUIET, READ_END_BOUND,
    READ_WAIT_MS, SHORT_WAIT_MS, TARGET, ToolResult, UNKNOWN, WORD, assert_refusal_with_core,
    attached, cancel_in_the_status_after_the_halt, client, commands, count, id, log_lines,
    logged_hub, once_free, relay_bench, session_status_of, short_session, take_every_breakpoint,
    tool_named, until_logged, until_recovering, until_statuses, url, word_moves_in_the_fine_phase,
};
use opi_hub::HubServerTask;
use serde_json::{Value, json};
use tempfile::TempDir;

/// Worker lost on a read whose replacement never attaches
const RECOVERING: &str = "crash-on-read-reattach-block";
/// Breakpoint scenario whose runs are refused once a breakpoint is set
const REFUSES_AFTER_SET: [&str; 4] = [
    "pinned-breakpoints",
    "--self-halt",
    "breakpoint",
    "--refuse-run-after-breakpoint",
];
/// opi-hub error code of a refused run
const RUN_REFUSED: &str = "target_operation_failed";
/// Timeout of the tests that count steps before it, on a busy host
const COUNTED_WAIT_MS: u64 = 2000;
/// Word 9 as `opi_memory_write` takes it, one below `AT_LEAST`
const ONE_BELOW: &str = "09000000";
/// Word 15 as the hub sends memory: base64 of its little-endian bytes
const FIFTEEN: &str = "DwAAAA==";

/// opi-hub with a worker command log, MCP and one session
struct Bench {
    _hub: HubServerTask,
    /// opi-hub url, never through the frame relay
    url: String,
    _dir: TempDir,
    log: PathBuf,
    mcp: Mcp,
    session: String,
}

/// Bench on a scripted worker with args, attached with options
async fn bench(args: &[&str], options: Value) -> Bench {
    let (dir, log, hub) = logged_hub(args, 0).await;
    let hub_url = url(&hub);
    let mut mcp = Mcp::at(&hub_url);
    mcp.initialize().await;
    let session = attached(&mut mcp, options).await;
    Bench {
        _hub: hub,
        url: hub_url,
        _dir: dir,
        log,
        mcp,
        session,
    }
}

impl Bench {
    /// Write little-endian hex bytes at the word
    async fn write(&mut self, data: &str) {
        let written = self
            .mcp
            .ok(
                "opi_memory_write",
                json!({"session_id": self.session, "address": WORD, "data": data}),
            )
            .await;
        assert_eq!(written["ok"], true, "{written}");
    }

    /// Arguments for run until the word reaches at least
    fn until(&self, at_least: u64, timeout_ms: u64) -> Value {
        json!({
            "session_id": self.session,
            "address": format!("0x{BP:08x}"),
            "until": {"address": WORD, "at_least": at_least},
            "timeout_ms": timeout_ms,
        })
    }

    /// Wait until the worker has done all that opi-hub was sent for the
    /// session: this read comes after it
    async fn until_all_done(&mut self) {
        let word = json!({"session_id": self.session, "address": WORD, "length": 4});
        self.mcp.ok("opi_memory_read", word).await;
    }

    /// Run until, returns result JSON and how long it took
    async fn run_until(&mut self, arguments: Value) -> (Value, Duration) {
        let started = Instant::now();
        let ran = self.mcp.ok("opi_debug_run_until", arguments).await;
        (ran, started.elapsed())
    }

    /// Breakpoint clear at the breakpoint address
    async fn clear(&mut self) -> ToolResult {
        self.mcp
            .call(
                "opi_breakpoint_clear",
                json!({"session_id": self.session, "address": BP}),
            )
            .await
    }

    async fn close(self) {
        assert!(self.mcp.close().await.success());
    }
}

/// Tool's own worker commands so far, not the hub's status polls
fn own_commands(log: &Path) -> usize {
    ["read_memory", "run", "halt"]
        .iter()
        .map(|command| commands(log, command))
        .sum()
}

/// Hits in a result as a number
fn hits(ran: &Value) -> u64 {
    ran["hits"]
        .as_u64()
        .unwrap_or_else(|| panic!("no hits: {ran}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_fine_loop_meets_and_clears_its_breakpoint() {
    let (mut bench, frames) = held_bench(&HITS, json!({})).await;
    bench.write("09000000").await;
    let mark = frames.mark();
    let id = bench
        .mcp
        .send_call("opi_debug_run_until", bench.until(AT_LEAST, LONG_WAIT_MS))
        .await;
    word_moves_in_the_fine_phase(&frames, mark, &bench.session, AT_LEAST_DATA).await;
    let ran = bench.mcp.call_answer(id, "opi_debug_run_until").await;
    assert!(!ran.is_error(), "{}", ran.0);
    let ran = ran.json();
    assert_eq!(ran["met"], true, "{ran}");
    assert_eq!(ran["overshot"], false, "{ran}");
    assert!(hits(&ran) >= 2, "{ran}");
    assert_eq!(ran["halted"], true, "{ran}");
    assert_eq!(ran["status"]["stop_reason"], "breakpoint", "{ran}");
    assert_eq!(ran["word"], "0x0000000a", "{ran}");
    let again = bench.clear().await;
    assert!(again.is_error(), "{}", again.0);
    assert_eq!(
        again.json()["data"]["code"],
        "breakpoint_not_set",
        "{}",
        again.0
    );
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_fine_loop_times_out_and_clears_its_breakpoint() {
    let mut bench = bench(&HITS, json!({})).await;
    bench.write("09000000").await;
    let (ran, took) = bench
        .run_until(bench.until(AT_LEAST, COUNTED_WAIT_MS))
        .await;
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(ran["overshot"], false, "{ran}");
    assert!(hits(&ran) >= 2, "{ran}");
    let timeout = Duration::from_millis(COUNTED_WAIT_MS);
    assert!(took >= timeout && took < timeout + HALT_BOUND, "{took:?}");
    let again = bench.clear().await;
    assert!(again.is_error(), "{}", again.0);
    assert_eq!(
        again.json()["data"]["code"],
        "breakpoint_not_set",
        "{}",
        again.0
    );
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fine_phase_that_never_halts_times_out_running() {
    let mut bench = bench(&["pinned-breakpoints"], json!({})).await;
    let session = bench.session.clone();
    bench
        .mcp
        .ok("opi_debug_halt", json!({"session_id": session}))
        .await;
    bench.write("09000000").await;
    let (ran, _) = bench.run_until(bench.until(AT_LEAST, SHORT_WAIT_MS)).await;
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(ran["halted"], false, "{ran}");
    assert_eq!(ran["status"]["run_state"], "running", "{ran}");
    assert_eq!(hits(&ran), 0, "{ran}");
    assert_eq!(commands(&bench.log, "breakpoint_set"), 1);
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 1);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_word_already_past_sends_no_run() {
    let mut bench = bench(&HITS, json!({})).await;
    bench.write("0a000000").await;
    let (ran, _) = bench.run_until(bench.until(AT_LEAST, SHORT_WAIT_MS)).await;
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(ran["overshot"], true, "{ran}");
    assert_eq!(hits(&ran), 0, "{ran}");
    for command in ["run", "breakpoint_set", "breakpoint_clear"] {
        assert_eq!(commands(&bench.log, command), 0, "{command}");
    }
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_word_is_read_little_endian_at_its_width() {
    let mut bench = bench(&HITS, json!({})).await;
    bench.write("0a00ffff").await;
    let mut arguments = bench.until(AT_LEAST + 1, SHORT_WAIT_MS);
    arguments["until"]["width"] = json!(16);
    let (ran, _) = bench.run_until(arguments).await;
    assert_eq!(ran["overshot"], false, "{ran}");
    assert_eq!(ran["word"], "0x000a", "{ran}");
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_start_sends_no_run() {
    let mut bench = bench(&["success"], json!({})).await;
    let (ran, _) = bench.run_until(bench.until(1000, COUNTED_WAIT_MS)).await;
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(hits(&ran), 0, "{ran}");
    assert_eq!(ran["halted"], false, "{ran}");
    assert_eq!(commands(&bench.log, "run"), 0);
    assert_eq!(commands(&bench.log, "halt"), 0);
    assert!(commands(&bench.log, "read_memory") >= 2);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_start_already_past_halts_and_overshoots() {
    let mut bench = bench(&["success"], json!({})).await;
    let (ran, _) = bench.run_until(bench.until(0, SHORT_WAIT_MS)).await;
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(ran["overshot"], true, "{ran}");
    assert_eq!(hits(&ran), 0, "{ran}");
    assert_eq!(commands(&bench.log, "halt"), 1);
    for command in ["run", "breakpoint_set", "breakpoint_clear"] {
        assert_eq!(commands(&bench.log, command), 0, "{command}");
    }
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lock_up_ends_the_call() {
    let mut bench = bench(&["success", "--lock-up"], json!({"under_reset": true})).await;
    let session = bench.session.clone();
    bench
        .mcp
        .ok("opi_debug_run", json!({"session_id": session}))
        .await;
    let (ran, took) = bench.run_until(bench.until(AT_LEAST, LONG_WAIT_MS)).await;
    assert_eq!(ran["halted"], false, "{ran}");
    assert_eq!(ran["status"]["run_state"], "locked_up", "{ran}");
    assert!(took < HALT_BOUND, "{took:?}");
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_argument_is_named_and_nothing_is_sent() {
    let mut bench = bench(&["success"], json!({})).await;
    let base = bench.until(AT_LEAST, SHORT_WAIT_MS);
    let with = |pointer: &str, value: Value| {
        let mut arguments = base.clone();
        let (parent, field) = pointer.rsplit_once('/').unwrap();
        arguments.pointer_mut(parent).unwrap()[field] = value;
        arguments
    };
    let cases = [
        (with("/address", json!("0x")), "address"),
        (with("/until/address", json!("0x")), "until.address"),
        (with("/until/at_least", json!(-1)), "until.at_least"),
        (with("/until/width", json!(12)), "until.width"),
        (with("/timeout_ms", json!(0)), "timeout_ms"),
        (with("/timeout_ms", json!(60_001)), "timeout_ms"),
        (
            with(
                "/until",
                json!({"address": WORD, "width": 8, "at_least": 256}),
            ),
            "until.at_least",
        ),
    ];
    for (arguments, name) in cases {
        let result = bench
            .mcp
            .call("opi_debug_run_until", arguments.clone())
            .await;
        assert!(result.is_error(), "{arguments}: {}", result.0);
        assert_eq!(result.json()["argument"], name, "{arguments}: {}", result.0);
    }
    assert_eq!(commands(&bench.log, "read_memory"), 0);
    assert_eq!(commands(&bench.log, "run"), 0);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_coarse_phase_sends_nothing_more() {
    let mut bench = bench(&["success"], json!({})).await;
    let id = bench
        .mcp
        .send_call("opi_debug_run_until", bench.until(1000, LONG_WAIT_MS))
        .await;
    until_logged(&bench.log, "read_memory", 2).await;
    bench.mcp.cancel(id).await;
    bench.until_all_done().await;
    let sent = own_commands(&bench.log);
    tokio::time::sleep(QUIET).await;
    assert_eq!(own_commands(&bench.log), sent);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_fine_phase_leaves_its_breakpoint() {
    let mut bench = bench(&HITS, json!({})).await;
    bench.write("09000000").await;
    let id = bench
        .mcp
        .send_call("opi_debug_run_until", bench.until(AT_LEAST, LONG_WAIT_MS))
        .await;
    until_logged(&bench.log, "breakpoint_set", 1).await;
    until_logged(&bench.log, "run", 2).await;
    bench.mcp.cancel(id).await;
    bench.until_all_done().await;
    let runs = commands(&bench.log, "run");
    tokio::time::sleep(QUIET).await;
    assert_eq!(commands(&bench.log, "run"), runs);
    let clear = json!({"session_id": bench.session, "address": BP});
    let cleared = once_free(&mut bench.mcp, "opi_breakpoint_clear", clear).await;
    assert!(!cleared.is_error(), "{}", cleared.0);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hub_failure_in_the_fine_phase_clears_its_breakpoint() {
    let mut bench = bench(&REFUSES_AFTER_SET, json!({})).await;
    bench.write("09000000").await;
    let ran = bench
        .mcp
        .call("opi_debug_run_until", bench.until(AT_LEAST, LONG_WAIT_MS))
        .await;
    assert!(ran.is_error(), "{}", ran.0);
    assert_eq!(ran.json()["data"]["code"], RUN_REFUSED, "{}", ran.0);
    assert_eq!(commands(&bench.log, "breakpoint_set"), 1);
    assert_eq!(commands(&bench.log, "run"), 1);
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 1);
    let lines = log_lines(&bench.log);
    let run = lines.iter().position(|line| line == "run").unwrap();
    let clear = lines
        .iter()
        .position(|line| line == "breakpoint_clear")
        .unwrap();
    assert!(run < clear, "{lines:?}");
    let again = bench.clear().await;
    assert!(again.is_error(), "{}", again.0);
    assert_eq!(
        again.json()["data"]["code"],
        "breakpoint_not_set",
        "{}",
        again.0
    );
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failure_before_the_breakpoint_is_set_clears_nothing() {
    let mut bench = bench(&["refused-on-run"], json!({})).await;
    let session = bench.session.clone();
    bench
        .mcp
        .ok("opi_debug_halt", json!({"session_id": session}))
        .await;
    let ran = bench
        .mcp
        .call("opi_debug_run_until", bench.until(1000, LONG_WAIT_MS))
        .await;
    assert!(ran.is_error(), "{}", ran.0);
    assert_eq!(ran.json()["data"]["code"], RUN_REFUSED, "{}", ran.0);
    assert_eq!(commands(&bench.log, "run"), 1);
    assert_eq!(commands(&bench.log, "breakpoint_set"), 0);
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 0);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_coarse_failure_leaves_the_agents_own_breakpoint() {
    let mut bench = bench(&REFUSES_AFTER_SET, json!({})).await;
    let session = bench.session.clone();
    bench
        .mcp
        .ok(
            "opi_breakpoint_set",
            json!({"session_id": session, "address": BP}),
        )
        .await;
    bench.write("00000000").await;
    let ran = bench
        .mcp
        .call("opi_debug_run_until", bench.until(1000, LONG_WAIT_MS))
        .await;
    assert!(ran.is_error(), "{}", ran.0);
    assert_eq!(ran.json()["data"]["code"], RUN_REFUSED, "{}", ran.0);
    assert_eq!(commands(&bench.log, "breakpoint_set"), 1);
    assert_eq!(commands(&bench.log, "run"), 1);
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 0);
    let own = bench.clear().await;
    assert!(!own.is_error(), "{}", own.0);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drop_after_the_fine_phase_set_sends_no_clear_and_opens_no_connection() {
    let (mut bench, frames) = fine_bench().await;
    // The run is not answered before the drop
    frames.gate_once("debug.run", &bench.session);
    let mark = frames.mark();
    let call = bench
        .mcp
        .send_call("opi_debug_run_until", bench.until(AT_LEAST, LONG_WAIT_MS))
        .await;
    until_logged(&bench.log, "breakpoint_set", 1).await;
    until_logged(&bench.log, "run", 1).await;
    frames.cut();
    let ran = bench.mcp.call_answer(call, "opi_debug_run_until").await;
    assert!(ran.is_error(), "{}", ran.0);
    let failure = ran.json();
    assert!(failure.get("code").is_none(), "no Hub answered: {failure}");
    assert!(
        failure["message"]
            .as_str()
            .is_some_and(|message| message.contains("was lost during this call")),
        "{failure}"
    );
    assert_eq!(commands(&bench.log, "breakpoint_set"), 1);
    assert_eq!(commands(&bench.log, "run"), 1);
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 0);
    // A new connection would subscribe
    assert_eq!(count(&frames.since(mark), "session.subscribe"), 0);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_halt_the_tool_did_not_ask_for_ends_the_coarse_phase() {
    let mut bench = bench(&HITS, json!({})).await;
    let (ran, _) = bench.run_until(bench.until(3, LONG_WAIT_MS)).await;
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(hits(&ran), 0, "{ran}");
    assert_eq!(ran["status"]["stop_reason"], "breakpoint", "{ran}");
    assert_eq!(commands(&bench.log, "run"), 1);
    assert_eq!(commands(&bench.log, "breakpoint_set"), 0);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_stop_reason_ends_the_fine_phase() {
    let mut bench = bench(&FAULTS, json!({})).await;
    bench.write("09000000").await;
    let (ran, _) = bench.run_until(bench.until(AT_LEAST, LONG_WAIT_MS)).await;
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(hits(&ran), 0, "{ran}");
    assert_eq!(ran["status"]["stop_reason"], "fault", "{ran}");
    assert_eq!(commands(&bench.log, "run"), 1);
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 1);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_schema_has_the_until_word_and_the_timeout_bounds() {
    let mut bench = bench(&["success"], json!({})).await;
    let tools = bench.mcp.tools().await;
    let tool = tool_named(&tools, "opi_debug_run_until");
    let input = &tool["inputSchema"];
    let until = &input["properties"]["until"];
    for field in ["address", "width", "at_least"] {
        assert!(until["properties"][field].is_object(), "{field}: {input}");
    }
    assert_eq!(
        until["properties"]["width"]["enum"],
        json!([8, 16, 32]),
        "{input}"
    );
    assert_eq!(input["properties"]["timeout_ms"]["minimum"], 1, "{input}");
    assert_eq!(
        input["properties"]["timeout_ms"]["maximum"], 60_000,
        "{input}"
    );
    assert_eq!(tool["annotations"]["readOnlyHint"], false, "{tool}");
    assert_eq!(tool["annotations"]["destructiveHint"], false, "{tool}");
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_word_that_jumps_past_in_the_fine_phase_is_met() {
    let (mut bench, frames) = held_bench(&HITS, json!({})).await;
    bench.write("09000000").await;
    let mark = frames.mark();
    let id = bench
        .mcp
        .send_call("opi_debug_run_until", bench.until(AT_LEAST, LONG_WAIT_MS))
        .await;
    word_moves_in_the_fine_phase(&frames, mark, &bench.session, FIFTEEN).await;
    let ran = bench.mcp.call_answer(id, "opi_debug_run_until").await;
    assert!(!ran.is_error(), "{}", ran.0);
    let ran = ran.json();
    assert_eq!(ran["met"], true, "{ran}");
    assert_eq!(ran["overshot"], false, "{ran}");
    assert_eq!(ran["word"], "0x0000000f", "{ran}");
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_byte_word_takes_the_byte_maximum_and_reads_one_byte() {
    let mut bench = bench(&HITS, json!({})).await;
    bench.write("feffffff").await;
    let mut arguments = bench.until(255, SHORT_WAIT_MS);
    arguments["until"]["width"] = json!(8);
    let (ran, _) = bench.run_until(arguments).await;
    assert_eq!(ran["overshot"], false, "{ran}");
    assert_eq!(ran["word"], "0xfe", "{ran}");
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_word_is_compared_unsigned() {
    let mut bench = bench(&HITS, json!({})).await;
    bench.write("ffffffff").await;
    let mut arguments = bench.until(0, SHORT_WAIT_MS);
    arguments["until"]["at_least"] = json!("0x80000000");
    let (ran, _) = bench.run_until(arguments).await;
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(ran["overshot"], true, "{ran}");
    assert_eq!(ran["word"], "0xffffffff", "{ran}");
    assert_eq!(commands(&bench.log, "run"), 0);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_start_polls_until_its_timeout() {
    let mut bench = bench(&["success"], json!({})).await;
    let (ran, took) = bench.run_until(bench.until(1000, COUNTED_WAIT_MS)).await;
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(ran["halted"], false, "{ran}");
    let timeout = Duration::from_millis(COUNTED_WAIT_MS);
    assert!(took >= timeout && took < timeout + HALT_BOUND, "{took:?}");
    assert!(commands(&bench.log, "read_memory") >= 3);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_run_that_halts_on_the_breakpoint_is_one_hit() {
    let mut bench = bench(&HITS, json!({})).await;
    bench.write("09000000").await;
    let (ran, _) = bench
        .run_until(bench.until(AT_LEAST, COUNTED_WAIT_MS))
        .await;
    let runs = commands(&bench.log, "run") as u64;
    assert!(runs >= 2, "{runs}");
    assert!((runs - 1..=runs).contains(&hits(&ran)), "{runs}: {ran}");
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_halt_the_tool_did_not_ask_for_reports_the_last_word_read() {
    let mut bench = bench(&HITS, json!({})).await;
    let (ran, _) = bench.run_until(bench.until(3, LONG_WAIT_MS)).await;
    assert!(commands(&bench.log, "read_memory") >= 1);
    assert_eq!(ran["word"], "0x00000000", "{ran}");
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recovering_session_is_waited_out() {
    let (_dir, log, hub) = logged_hub(&[RECOVERING], 1).await;
    // Read from a second client loses the worker so MCP only observes
    let opener = client(&url(&hub), "opener").await;
    let (session, _) = opener
        .attach(PROBE, Some(TARGET), None, false, None)
        .await
        .unwrap();
    let session_id = id(session.id());
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let observed = async {
        until_recovering(&mut mcp, session.id()).await;
        let reads = commands(&log, "read_memory");
        let started = Instant::now();
        let ran = mcp
            .ok(
                "opi_debug_run_until",
                json!({
                    "session_id": session_id,
                    "address": BP,
                    "until": {"address": WORD, "at_least": AT_LEAST},
                    "timeout_ms": SHORT_WAIT_MS,
                }),
            )
            .await;
        (ran, started.elapsed(), reads)
    };
    let (ran, took, reads) = tokio::select! {
        observed = observed => observed,
        read = session.read_memory(WORD, 4, None) => panic!("read answered in recovery: {read:?}"),
    };
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(ran["halted"], false, "{ran}");
    assert_eq!(ran["status"]["run_state"], "recovering", "{ran}");
    assert_eq!(hits(&ran), 0, "{ran}");
    assert!(ran["word"].is_null(), "{ran}");
    let timeout = Duration::from_millis(SHORT_WAIT_MS);
    assert!(took >= timeout && took < timeout + HALT_BOUND, "{took:?}");
    assert_eq!(commands(&log, "read_memory"), reads);
    for command in ["run", "halt", "breakpoint_set"] {
        assert_eq!(commands(&log, command), 0, "{command}");
    }
    assert!(mcp.close().await.success());
    opener.close().await;
    hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_start_past_its_deadline_sets_and_runs_nothing() {
    let mut bench = bench(&["delayed"], json!({})).await;
    let session = bench.session.clone();
    bench
        .mcp
        .ok("opi_debug_halt", json!({"session_id": session}))
        .await;
    bench.write("09000000").await;
    // Each worker command takes 250 ms so the start passes 1 ms
    let (ran, _) = bench.run_until(bench.until(AT_LEAST, 1)).await;
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(ran["halted"], true, "{ran}");
    assert_eq!(ran["status"]["run_state"], "halted", "{ran}");
    assert_eq!(hits(&ran), 0, "{ran}");
    assert_eq!(ran["word"], "0x00000009", "{ran}");
    for command in ["breakpoint_set", "run", "breakpoint_clear"] {
        assert_eq!(commands(&bench.log, command), 0, "{command}");
    }
    let again = bench.clear().await;
    assert!(again.is_error(), "{}", again.0);
    assert_eq!(
        again.json()["data"]["code"],
        "breakpoint_not_set",
        "{}",
        again.0
    );
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_halted_start_past_its_deadline_sends_no_run() {
    let mut bench = bench(&["delayed"], json!({})).await;
    let session = bench.session.clone();
    bench
        .mcp
        .ok("opi_debug_halt", json!({"session_id": session}))
        .await;
    bench.write("00000000").await;
    // Each worker command takes 250 ms so the start passes 1 ms
    let (ran, _) = bench.run_until(bench.until(AT_LEAST, 1)).await;
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(ran["halted"], true, "{ran}");
    assert_eq!(ran["word"], "0x00000000", "{ran}");
    assert_eq!(
        commands(&bench.log, "halt"),
        1,
        "only the halt before the call"
    );
    for command in ["breakpoint_set", "run"] {
        assert_eq!(commands(&bench.log, command), 0, "{command}");
    }
    bench.close().await;
}

/// Timeout of the call whose word reads are held, and its read end
const WORD_READS_WAIT_MS: u64 = 2500;
/// Word read hold: one fits before the read end, with 0.6 s for a slow start
/// of the call, two in a row do not
const HOLD_EACH_READ: Duration = Duration::from_millis(1900);
/// Latest answer, from the first word read on: the shared read end comes 2.5 s
/// after it at the latest, one floor of 1 s for the second read alone at 3 s
const WORD_READS_BOUND: Duration = Duration::from_millis(2900);

/// Hold on each hub call of the slow-link case (a slow probe link)
const SLOW_LINK: Duration = Duration::from_millis(300);
/// Counts the slow-link word rises per coarse word read
const SLOW_STEP: u32 = 4;
/// Counts it rises while the coarse halt travels (less than one poll)
const SLOW_HALT_RISE: u32 = 3;
/// Value the slow-link word must reach, from 0
const SLOW_AT_LEAST: u32 = 14;
/// Timeout of the slow-link call (several held polls and hits)
const SLOW_WAIT_MS: u64 = 20_000;
/// How often the slow-link target looks at the requests sent
const SLOW_WATCH: Duration = Duration::from_millis(5);

/// Word as the hub sends memory: base64 of its 4 little-endian bytes
fn word_data(value: u32) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = value.to_le_bytes();
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let group = chunk.iter().enumerate().fold(0_u32, |group, (at, byte)| {
            group | (u32::from(*byte) << (16 - 8 * at))
        });
        for at in 0..=chunk.len() {
            text.push(char::from(
                ALPHABET[((group >> (18 - 6 * at)) & 0x3f) as usize],
            ));
        }
    }
    while !text.len().is_multiple_of(4) {
        text.push('=');
    }
    text
}

/// Slow-link word, moved by the requests sent and not by the clock:
/// up per coarse read, up while the halt travels, up 1 per fine run
fn slow_target(frames: &Frames, session: &str, mark: usize) {
    let sent = frames.since(mark);
    let at = |method: &str, from: usize| {
        sent[from..]
            .iter()
            .position(|sent| sent == method)
            .map(|at| at + from)
    };
    let reads = |slice: &[String]| {
        u32::try_from(common::count(slice, "debug.read_memory")).unwrap_or(u32::MAX)
    };
    let (word, running) = match at("debug.run", 0).map(|run| (run, at("debug.halt", run))) {
        None => (0, false),
        Some((run, None)) => (SLOW_STEP * (reads(&sent[run..]) + 1), true),
        Some((run, Some(halt))) => {
            let last = SLOW_STEP * reads(&sent[run..halt]);
            let runs = u32::try_from(common::count(&sent[halt..], "debug.run")).unwrap_or(u32::MAX);
            (last + SLOW_HALT_RISE + runs, false)
        }
    };
    frames.answer_instead(
        "debug.read_memory",
        session,
        json!(WORD),
        "data",
        json!(word_data(word)),
    );
    if running {
        frames.answer_instead(
            "session.status",
            session,
            Value::Null,
            "run_state",
            json!("running"),
        );
    } else {
        frames.unanswer("session.status", session);
    }
}

// Slow link: a poll takes about 700 ms and its reads 600 ms
// (fails when the coarse lead is a fixed 200 ms)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_a_slow_link_the_coarse_phase_halts_short_and_the_fine_phase_meets() {
    let (mut bench, frames) = held_bench(&HITS, json!({})).await;
    let session = bench.session.clone();
    for method in [
        "session.status",
        "debug.read_memory",
        "debug.run",
        "debug.halt",
    ] {
        frames.hold(method, &session, SLOW_LINK);
    }
    let mark = frames.mark();
    slow_target(&frames, &session, mark);
    let id = bench
        .mcp
        .send_call(
            "opi_debug_run_until",
            bench.until(u64::from(SLOW_AT_LEAST), SLOW_WAIT_MS),
        )
        .await;
    let ran = {
        let answer = bench.mcp.call_answer(id, "opi_debug_run_until");
        tokio::pin!(answer);
        loop {
            tokio::select! {
                ran = &mut answer => break ran,
                () = tokio::time::sleep(SLOW_WATCH) => slow_target(&frames, &session, mark),
            }
        }
    };
    frames.release();
    assert!(!ran.is_error(), "{}", ran.0);
    let ran = ran.json();
    let sent = frames.since(mark);
    assert_eq!(ran["overshot"], false, "{ran} {sent:?}");
    assert_eq!(ran["met"], true, "{ran} {sent:?}");
    assert!(hits(&ran) >= 1, "{ran}");
    assert_eq!(common::count(&sent, "debug.set_breakpoint"), 1, "{sent:?}");
    assert_eq!(ran["word"], "0x0000000e", "{ran}");
    bench.close().await;
}

/// Bench with the MCP through a frame relay
async fn held_bench(args: &[&str], options: Value) -> (Bench, Frames) {
    let (dir, log, hub) = logged_hub(args, 0).await;
    let (hub, frames, mut mcp) = relay_bench(hub, Mcp::at).await;
    let session = attached(&mut mcp, options).await;
    let bench = Bench {
        url: url(&hub),
        _hub: hub,
        _dir: dir,
        log,
        mcp,
        session,
    };
    (bench, frames)
}

/// Halted breakpoint bench one below the value, so the call starts fine
async fn fine_bench() -> (Bench, Frames) {
    let (mut bench, frames) = held_bench(&HITS, json!({})).await;
    let session = bench.session.clone();
    bench
        .mcp
        .ok("opi_debug_halt", json!({"session_id": session}))
        .await;
    bench.write("09000000").await;
    (bench, frames)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_start_status_ends_at_the_read_end_with_the_timeout_error() {
    let (mut bench, frames) = held_bench(&["success"], json!({})).await;
    frames.hold("session.status", &bench.session, HOLD_ALWAYS);
    let started = Instant::now();
    let ran = bench
        .mcp
        .call("opi_debug_run_until", bench.until(AT_LEAST, READ_WAIT_MS))
        .await;
    let took = started.elapsed();
    assert!(took < READ_END_BOUND, "{took:?}{}", frames.times(started));
    assert!(ran.is_error(), "{}", ran.0);
    assert_eq!(ran.json()["timeout_ms"], READ_WAIT_MS, "{}", ran.0);
    assert_eq!(own_commands(&bench.log), 0);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_word_read_ends_at_the_read_end_with_the_last_status() {
    let (mut bench, frames) = held_bench(&["success"], json!({})).await;
    frames.hold("debug.read_memory", &bench.session, HOLD_ALWAYS);
    let started = Instant::now();
    let (ran, took) = bench.run_until(bench.until(AT_LEAST, READ_WAIT_MS)).await;
    assert!(took < READ_END_BOUND, "{took:?}{}", frames.times(started));
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(ran["status"]["run_state"], "running", "{ran}");
    assert!(ran["word"].is_null(), "{ran}");
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn word_reads_in_a_row_share_one_read_end() {
    let (mut bench, frames) = held_bench(&["success"], json!({})).await;
    frames.hold("debug.read_memory", &bench.session, HOLD_EACH_READ);
    let started = Instant::now();
    let (ran, took) = bench
        .run_until(bench.until(AT_LEAST, WORD_READS_WAIT_MS))
        .await;
    // The second reply comes after this, so the answer did not wait for it
    let asked = frames.first_asked(started, "debug.read_memory");
    assert!(
        took < asked + WORD_READS_BOUND,
        "{took:?}{}",
        frames.times(started)
    );
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(ran["word"], "0x00000000", "{ran}");
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_run_is_waited_for_not_cut() {
    let (mut bench, frames) = fine_bench().await;
    frames.hold("debug.run", &bench.session, HOLD_CHANGE);
    let (ran, took) = bench.run_until(bench.until(AT_LEAST, READ_WAIT_MS)).await;
    assert!(took >= HOLD_CHANGE, "{took:?}");
    assert!(took < CHANGE_BOUND, "{took:?}");
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(commands(&bench.log, "run"), 1);
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 1);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_breakpoint_set_that_ends_past_the_deadline_runs_nothing_and_is_cleared() {
    let (mut bench, frames) = fine_bench().await;
    frames.hold("debug.set_breakpoint", &bench.session, HOLD_CHANGE);
    let (ran, took) = bench.run_until(bench.until(AT_LEAST, READ_WAIT_MS)).await;
    assert!(took >= HOLD_CHANGE, "{took:?}");
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(hits(&ran), 0, "{ran}");
    assert_eq!(commands(&bench.log, "breakpoint_set"), 1);
    assert_eq!(commands(&bench.log, "run"), 0);
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 1);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cut_status_after_the_coarse_halt_ends_the_call() {
    let (mut bench, frames) = held_bench(&["success"], json!({})).await;
    // Start and first coarse statuses pass, every later one is held
    frames.hold_after("session.status", &bench.session, 2, HOLD_ALWAYS);
    let mark = frames.mark();
    let started = Instant::now();
    let ran = bench
        .mcp
        .call("opi_debug_run_until", bench.until(0, READ_WAIT_MS))
        .await;
    let took = started.elapsed();
    assert!(took < READ_END_BOUND, "{took:?}{}", frames.times(started));
    assert!(ran.is_error(), "{}", ran.0);
    let error = ran.json();
    assert_eq!(error["target_state_uncertain"], true, "{error}");
    let message = error["message"].as_str().unwrap();
    assert!(message.ends_with("; target state not known"), "{error}");
    nothing_set_or_run(&frames, mark);
    bench.close().await;
}

/// The call halted the core and went no further
fn nothing_set_or_run(frames: &Frames, mark: usize) {
    let sent = frames.since(mark);
    assert_eq!(count(&sent, "debug.halt"), 1, "{sent:?}");
    for method in ["debug.set_breakpoint", "debug.run"] {
        assert_eq!(count(&sent, method), 0, "{sent:?}");
    }
}

/// A core that ran at the start and halted for the reason by itself
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_found_at_the_halt_of_the_call_ends_it() {
    // What the status after the halt says, and whether the core has stopped
    for (member, value, stopped) in [
        ("stop_reason", "fault", true),
        ("stop_reason", "watchpoint", true),
        ("stop_reason", "not_a_known_reason", true),
        ("run_state", "locked_up", true),
        ("run_state", "recovering", false),
    ] {
        let (mut bench, frames) = held_bench(&BREAKPOINTS, json!({})).await;
        let session = bench.session.clone();
        bench
            .mcp
            .ok("opi_debug_halt", json!({"session_id": session}))
            .await;
        bench.write(ONE_BELOW).await;
        bench
            .mcp
            .ok("opi_debug_run", json!({"session_id": session}))
            .await;
        // The halt is answered once the reason is armed
        frames.gate_once("debug.halt", &session);
        let mark = frames.mark();
        let call = bench
            .mcp
            .send_call("opi_debug_run_until", bench.until(AT_LEAST, LONG_WAIT_MS))
            .await;
        frames.until_sent(mark, "debug.halt").await;
        frames.answer_with(
            "session.status",
            &session,
            Value::Null,
            member,
            json!(value),
        );
        frames.open_gate();
        let ran = bench.mcp.call_answer(call, "opi_debug_run_until").await;
        assert!(!ran.is_error(), "{value}: {}", ran.0);
        let ran = ran.json();
        assert_eq!(ran["met"], false, "{ran}");
        assert_eq!(ran["halted"], member == "stop_reason", "{ran}");
        assert_eq!(ran["status"][member], value, "{ran}");
        let nothing_done = ran["summary"].as_str().is_some_and(|summary| {
            summary.ends_with(
                "; the target stopped before this call set its breakpoint; nothing was set or run",
            )
        });
        assert_eq!(nothing_done, stopped, "{ran}");
        assert_eq!(ran.get("summary").is_some(), stopped, "{ran}");
        nothing_set_or_run(&frames, mark);
        let status = session_status_of(&bench.url, &session).await;
        assert_eq!(status["run_state"], "halted", "{status}");
        bench.close().await;
    }
}

/// Words for a breakpoint that the halt of the call found
const AT_BREAKPOINT: &str =
    "the call's halt found the target at a breakpoint or a semihosting call";

/// How a breakpoint set of the call ends
#[derive(Clone, Copy, Debug, PartialEq)]
enum SetEnd {
    Accepted,
    Refused,
    Lost,
}

/// Call that runs a halted core and finds it stopped for the reason at its halt
///
/// Returns the plain refusal of a breakpoint when the set is refused, the
/// answer and the frames the call sent
async fn stop_at_the_halt_after_a_run(
    reason: &str,
    set: SetEnd,
) -> (Value, ToolResult, Vec<String>) {
    let (mut bench, frames) = held_bench(&BREAKPOINTS, json!({})).await;
    let session = bench.session.clone();
    let named = json!({"session_id": session});
    bench.mcp.ok("opi_debug_halt", named).await;
    let plain = match set {
        SetEnd::Accepted => Value::Null,
        SetEnd::Refused => take_every_breakpoint(&mut bench.mcp, &session, json!(BP)).await,
        SetEnd::Lost => {
            frames.drop_on("debug.set_breakpoint", &session);
            Value::Null
        }
    };
    bench.write("00000000").await;
    frames.gate_once("debug.halt", &session);
    let mark = frames.mark();
    let call = bench
        .mcp
        .send_call("opi_debug_run_until", bench.until(AT_LEAST, LONG_WAIT_MS))
        .await;
    frames.until_sent(mark, "debug.run").await;
    // One below the value, so the call halts the core it ran
    let nine = json!("CQAAAA==");
    frames.answer_with("debug.read_memory", &session, json!(WORD), "data", nine);
    frames.until_sent(mark, "debug.halt").await;
    frames.answer_with(
        "session.status",
        &session,
        Value::Null,
        "stop_reason",
        json!(reason),
    );
    frames.open_gate();
    let ran = bench.mcp.call_answer(call, "opi_debug_run_until").await;
    let requests = frames.since(mark);
    bench.close().await;
    (plain, ran, requests)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fault_found_at_the_halt_after_a_run_says_the_call_ran_the_target() {
    let (_, ran, sent) = stop_at_the_halt_after_a_run("fault", SetEnd::Accepted).await;
    assert!(!ran.is_error(), "{}", ran.0);
    let ran = ran.json();
    assert_eq!(
        ran["summary"],
        "target halted: opi_debug_stop_reason says why; this call ran the target; it stopped \
         before the breakpoint was set",
        "{ran}"
    );
    assert_eq!(count(&sent, "debug.run"), 1, "{sent:?}");
    assert_eq!(count(&sent, "debug.set_breakpoint"), 0, "{sent:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_set_at_the_halt_after_a_run_names_the_run_and_that_stop() {
    let core = format!("this call ran the target; {AT_BREAKPOINT}");
    for set in [SetEnd::Refused, SetEnd::Lost] {
        let (plain, ran, sent) = stop_at_the_halt_after_a_run("breakpoint", set).await;
        assert!(ran.is_error(), "{set:?}: {}", ran.0);
        let error = ran.json();
        if set == SetEnd::Refused {
            assert_refusal_with_core(&error, &plain, &format!("{core}; target halted"));
        } else {
            let message = error["message"].as_str().unwrap();
            let end = format!("; {core}; target state not known");
            assert!(message.ends_with(&end), "{error}");
        }
        assert_eq!(count(&sent, "debug.run"), 1, "{set:?}: {sent:?}");
    }
}

/// What the call meets after its own halt found a stop
#[derive(Clone, Copy, Debug)]
enum AfterStop {
    WordHeld,
    WordRefused,
    WordReached,
    SetLost,
    StatusRefusedAfterRun,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_the_halt_of_the_call_found_is_told_once_a_later_step_ends_it() {
    for (reason, after) in [
        ("fault", AfterStop::WordHeld),
        ("breakpoint", AfterStop::WordRefused),
        ("breakpoint", AfterStop::WordReached),
        ("breakpoint", AfterStop::SetLost),
        ("breakpoint", AfterStop::StatusRefusedAfterRun),
    ] {
        let (mut bench, frames) = running_bench().await;
        let session = bench.session.clone();
        // The halt is answered once what follows is armed
        frames.gate_once("debug.halt", &session);
        let mark = frames.mark();
        let call = bench
            .mcp
            .send_call("opi_debug_run_until", bench.until(AT_LEAST, LONG_WAIT_MS))
            .await;
        frames.until_sent(mark, "debug.halt").await;
        frames.answer_with(
            "session.status",
            &session,
            Value::Null,
            "stop_reason",
            json!(reason),
        );
        let word = "debug.read_memory";
        let refuse = |method| {
            frames.rewrite_on(method, &session, "session_id", json!(id(UNKNOWN)));
        };
        match after {
            AfterStop::WordHeld => frames.hold(word, &session, HOLD_LONG),
            AfterStop::WordRefused => refuse(word),
            AfterStop::WordReached => {
                let reached = json!(AT_LEAST_DATA);
                frames.answer_with(word, &session, json!(WORD), "data", reached);
            }
            AfterStop::SetLost => frames.drop_on("debug.set_breakpoint", &session),
            AfterStop::StatusRefusedAfterRun => {
                frames.gate_once("debug.run", &session);
                frames.open_gate();
                frames.until_sent(mark, "debug.run").await;
                refuse("session.status");
            }
        }
        frames.open_gate();
        let ran = bench.mcp.call_answer(call, "opi_debug_run_until").await;
        // The end of the error, None for an answer
        let core = match after {
            AfterStop::WordHeld | AfterStop::WordReached => None,
            AfterStop::WordRefused => Some("; nothing was run; target halted"),
            AfterStop::SetLost => Some("; target state not known"),
            AfterStop::StatusRefusedAfterRun => Some(" and ran it on; target running"),
        };
        assert_eq!(ran.is_error(), core.is_some(), "{after:?}: {}", ran.0);
        let ran = ran.json();
        if let Some(core) = core {
            let message = ran["message"].as_str().unwrap();
            let end = format!("; {AT_BREAKPOINT}{core}");
            assert!(message.ends_with(&end), "{after:?}: {ran}");
        } else {
            assert_eq!(ran["met"], false, "{after:?}: {ran}");
            assert_eq!(ran["status"]["stop_reason"], reason, "{after:?}: {ran}");
            nothing_set_or_run(&frames, mark);
        }
        if matches!(after, AfterStop::WordHeld) {
            let summary = ran["summary"].as_str().unwrap();
            assert!(summary.ends_with("; nothing was set or run"), "{ran}");
        }
        if matches!(after, AfterStop::WordReached) {
            assert_eq!(ran["overshot"], true, "{ran}");
            assert!(ran.get("summary").is_none(), "{ran}");
        }
        bench.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_breakpoint_found_at_the_halt_of_the_call_goes_on() {
    for every_unit_taken in [false, true] {
        let (mut bench, frames) = held_bench(&BREAKPOINTS, json!({})).await;
        let session = bench.session.clone();
        let named = json!({"session_id": session});
        bench.mcp.ok("opi_debug_halt", named.clone()).await;
        if every_unit_taken {
            take_every_breakpoint(&mut bench.mcp, &session, json!(BP)).await;
        }
        bench.write(ONE_BELOW).await;
        bench.mcp.ok("opi_debug_run", named).await;
        frames.gate_once("debug.halt", &session);
        let mark = frames.mark();
        let call = bench
            .mcp
            .send_call("opi_debug_run_until", bench.until(AT_LEAST, LONG_WAIT_MS))
            .await;
        frames.until_sent(mark, "debug.halt").await;
        let breakpoint = json!("breakpoint");
        frames.answer_with(
            "session.status",
            &session,
            Value::Null,
            "stop_reason",
            breakpoint,
        );
        frames.open_gate();
        let ran = bench.mcp.call_answer(call, "opi_debug_run_until").await;
        let sent = frames.since(mark);
        // A refused breakpoint leaves the core at that breakpoint
        let (runs, state) = if every_unit_taken {
            (0, "halted")
        } else {
            (1, "running")
        };
        for (method, times) in [
            ("debug.halt", 1),
            ("debug.set_breakpoint", 1),
            ("debug.run", runs),
        ] {
            assert_eq!(count(&sent, method), times, "{method}: {sent:?}");
        }
        assert_eq!(ran.is_error(), every_unit_taken, "{}", ran.0);
        let status = session_status_of(&bench.url, &session).await;
        assert_eq!(status["run_state"], state, "{status}");
        let ran = ran.json();
        if every_unit_taken {
            let message = ran["message"].as_str().unwrap();
            let core = format!("; {AT_BREAKPOINT}; nothing was run; target halted");
            assert!(message.ends_with(&core), "{ran}");
        } else {
            assert_eq!(
                ran["summary"],
                format!("{AT_BREAKPOINT} and ran it on"),
                "{ran}"
            );
        }
        bench.close().await;
    }
}

/// Running breakpoint bench one below the value, so the call halts first
async fn running_bench() -> (Bench, Frames) {
    let (mut bench, frames) = held_bench(&BREAKPOINTS, json!({})).await;
    let named = json!({"session_id": bench.session});
    bench.mcp.ok("opi_debug_halt", named.clone()).await;
    bench.write(ONE_BELOW).await;
    bench.mcp.ok("opi_debug_run", named).await;
    (bench, frames)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_halt_answered_past_the_deadline_is_not_met_and_says_halted() {
    let (mut bench, frames) = running_bench().await;
    frames.hold_once("debug.halt", &bench.session, HOLD_CHANGE);
    let mark = frames.mark();
    let (ran, _) = bench.run_until(bench.until(AT_LEAST, READ_WAIT_MS)).await;
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(ran["halted"], true, "{ran}");
    assert_eq!(ran["status"]["stop_reason"], "user_halt", "{ran}");
    nothing_set_or_run(&frames, mark);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_status_after_the_halt_ends_the_call_at_once() {
    let (mut bench, frames) = running_bench().await;
    let session = bench.session.clone();
    let arguments = bench.until(AT_LEAST, LONG_WAIT_MS);
    let tool = "opi_debug_run_until";
    cancel_in_the_status_after_the_halt(&mut bench.mcp, &frames, &session, tool, arguments).await;
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn held_statuses_after_the_run_leave_the_state_unknown() {
    let (mut bench, frames) = fine_bench().await;
    // Only the start status passes
    frames.hold_after("session.status", &bench.session, 1, HOLD_LONG);
    let (ran, _) = bench.run_until(bench.until(AT_LEAST, READ_WAIT_MS)).await;
    assert_eq!(commands(&bench.log, "run"), 1, "{ran}");
    assert_eq!(ran["met"], false, "{ran}");
    for member in ["halted", "status"] {
        assert_eq!(ran.get(member), Some(&Value::Null), "{member}: {ran}");
    }
    bench.close().await;
}

/// Fine phase on a core with no breakpoint unit left
///
///   start: word at the start, little-endian hex
/// Returns the plain refusal of a breakpoint, the error, the run state
/// after it and the runs the call sent
async fn refused_set(running: bool, start: &str) -> (Value, Value, Value, usize) {
    let (mut bench, frames) = held_bench(&BREAKPOINTS, json!({})).await;
    let session = bench.session.clone();
    let plain = take_every_breakpoint(&mut bench.mcp, &session, json!(BP)).await;
    bench.write(start).await;
    if running {
        bench
            .mcp
            .ok("opi_debug_run", json!({"session_id": session}))
            .await;
    }
    let mark = frames.mark();
    let id = bench
        .mcp
        .send_call("opi_debug_run_until", bench.until(AT_LEAST, LONG_WAIT_MS))
        .await;
    if start != ONE_BELOW {
        // The word moves one below the value once the call ran the core
        frames.until_sent(mark, "debug.run").await;
        frames.answer_with(
            "debug.read_memory",
            &session,
            json!(WORD),
            "data",
            json!("CQAAAA=="),
        );
    }
    let ran = bench.mcp.call_answer(id, "opi_debug_run_until").await;
    assert!(ran.is_error(), "{}", ran.0);
    let runs = count(&frames.since(mark), "debug.run");
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 0);
    let status = session_status_of(&bench.url, &session).await;
    bench.close().await;
    (plain, ran.json(), status["run_state"].clone(), runs)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_breakpoint_set_with_no_known_outcome_says_the_state_is_not_known() {
    let (mut bench, frames) = held_bench(&BREAKPOINTS, json!({})).await;
    bench.write(ONE_BELOW).await;
    let session = bench.session.clone();
    bench
        .mcp
        .ok("opi_debug_run", json!({"session_id": session}))
        .await;
    frames.drop_on("debug.set_breakpoint", &session);
    let mark = frames.mark();
    let ran = bench
        .mcp
        .call("opi_debug_run_until", bench.until(AT_LEAST, LONG_WAIT_MS))
        .await;
    assert!(ran.is_error(), "{}", ran.0);
    let error = ran.json();
    assert_eq!(error["target_state_uncertain"], true, "{error}");
    let message = error["message"].as_str().unwrap();
    assert!(message.ends_with("; target state not known"), "{error}");
    assert_eq!(count(&frames.since(mark), "debug.run"), 0);
    let status = session_status_of(&bench.url, &session).await;
    assert_eq!(status["run_state"], "halted", "{status}");
    bench.close().await;
}

/// What fails once the core halted at the breakpoint of the call
#[derive(Clone, Copy, Debug)]
enum AfterHit {
    WordRead,
    ClearRefused,
    ClearLost,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failure_after_a_hit_says_the_state_read_then() {
    for fails in [
        AfterHit::WordRead,
        AfterHit::ClearRefused,
        AfterHit::ClearLost,
    ] {
        let (mut bench, frames) = fine_bench().await;
        let session = bench.session.clone();
        // The run is answered once the next request is armed
        frames.gate_once("debug.run", &session);
        let mark = frames.mark();
        let call = bench
            .mcp
            .send_call("opi_debug_run_until", bench.until(AT_LEAST, LONG_WAIT_MS))
            .await;
        frames.until_sent(mark, "debug.run").await;
        let reached = || {
            frames.answer_with(
                "debug.read_memory",
                &session,
                json!(WORD),
                "data",
                json!(AT_LEAST_DATA),
            );
        };
        let refuse = |method| {
            frames.rewrite_on(method, &session, "session_id", json!(id(UNKNOWN)));
        };
        match fails {
            AfterHit::WordRead => refuse("debug.read_memory"),
            AfterHit::ClearRefused => {
                reached();
                refuse("debug.clear_breakpoint");
            }
            AfterHit::ClearLost => {
                reached();
                frames.drop_on("debug.clear_breakpoint", &session);
            }
        }
        frames.open_gate();
        let ran = bench.mcp.call_answer(call, "opi_debug_run_until").await;
        assert!(ran.is_error(), "{fails:?}: {}", ran.0);
        let error = ran.json();
        let message = error["message"].as_str().unwrap();
        // A lost clear leaves no connection to read the state on
        let core = match fails {
            AfterHit::WordRead | AfterHit::ClearRefused => "; target halted",
            AfterHit::ClearLost => "; target state not known",
        };
        assert!(message.ends_with(core), "{fails:?}: {error}");
        assert_eq!(count(&frames.since(mark), "debug.run"), 1, "{fails:?}");
        let status = session_status_of(&bench.url, &session).await;
        assert_eq!(status["run_state"], "halted", "{fails:?}: {status}");
        bench.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_breakpoint_runs_a_core_that_ran_and_says_so() {
    let (plain, error, state, runs) = refused_set(true, ONE_BELOW).await;
    assert_refusal_with_core(&error, &plain, "target running");
    assert_eq!((state, runs), (json!("running"), 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_breakpoint_runs_a_core_that_was_recovering_at_the_start() {
    let (mut bench, frames) = held_bench(&BREAKPOINTS, json!({})).await;
    let session = bench.session.clone();
    let plain = take_every_breakpoint(&mut bench.mcp, &session, json!(BP)).await;
    bench.write(ONE_BELOW).await;
    bench
        .mcp
        .ok("opi_debug_run", json!({"session_id": session}))
        .await;
    let recovering = json!("recovering");
    frames.answer_with(
        "session.status",
        &session,
        Value::Null,
        "run_state",
        recovering,
    );
    let mark = frames.mark();
    let call = bench
        .mcp
        .send_call("opi_debug_run_until", bench.until(AT_LEAST, LONG_WAIT_MS))
        .await;
    until_statuses(&frames, mark, 2).await;
    frames.unanswer("session.status", &session);
    let ran = bench.mcp.call_answer(call, "opi_debug_run_until").await;
    assert!(ran.is_error(), "{}", ran.0);
    assert_refusal_with_core(&ran.json(), &plain, "target running");
    assert_eq!(count(&frames.since(mark), "debug.run"), 1);
    let status = session_status_of(&bench.url, &session).await;
    assert_eq!(status["run_state"], "running", "{status}");
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_breakpoint_leaves_a_core_halted_at_the_start_halted_and_says_so() {
    // The second start is run and halted by the call before the set
    for (start, own_runs, core) in [
        (ONE_BELOW, 0, "target halted"),
        ("00000000", 1, "this call ran the target; target halted"),
    ] {
        let (plain, error, state, runs) = refused_set(false, start).await;
        assert_refusal_with_core(&error, &plain, core);
        assert_eq!((state, runs), (json!("halted"), own_runs), "{start}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_refused_on_a_session_held_before_a_drop_clears_the_breakpoint_once() {
    let (mut bench, frames) = held_bench(&REFUSES_AFTER_SET, json!({})).await;
    let session = bench.session.clone();
    bench
        .mcp
        .ok("opi_debug_halt", json!({"session_id": session}))
        .await;
    bench.write(ONE_BELOW).await;
    frames.cut();
    let ran = bench
        .mcp
        .call("opi_debug_run_until", bench.until(AT_LEAST, LONG_WAIT_MS))
        .await;
    assert!(ran.is_error(), "{}", ran.0);
    let error = ran.json();
    assert_eq!(error["data"]["code"], RUN_REFUSED, "{error}");
    let note = error["note"].as_str().unwrap_or_default();
    assert!(note.contains("took control of this session"), "{error}");
    assert_eq!(commands(&bench.log, "breakpoint_set"), 1);
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 1);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cut_after_a_hit_keeps_the_hit() {
    let (mut bench, frames) = fine_bench().await;
    // The start word passes, the word after the first hit is held
    frames.hold_after("debug.read_memory", &bench.session, 1, HOLD_ALWAYS);
    let started = Instant::now();
    let (ran, took) = bench.run_until(bench.until(AT_LEAST, READ_WAIT_MS)).await;
    assert!(took < READ_END_BOUND, "{took:?}{}", frames.times(started));
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(hits(&ran), 1, "{ran}");
    assert_eq!(ran["word"], "0x00000009", "{ran}");
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_until_answers_the_short_status_and_the_whole_status_on_request() {
    // Locked up at the start, so the call ends before any word read
    let mut bench = bench(&["success", "--lock-up"], json!({"under_reset": true})).await;
    let session = bench.session.clone();
    bench
        .mcp
        .ok("opi_debug_run", json!({"session_id": session}))
        .await;
    let mut until = bench.until(AT_LEAST, LONG_WAIT_MS);

    let (short, _) = bench.run_until(until.clone()).await;
    assert!(short.as_object().unwrap()["word"].is_null(), "{short}");
    let reference = session_status_of(&bench.url, &session).await;
    assert_eq!(short["status"], short_session(&reference));
    until["detail"] = json!(true);
    let (whole, _) = bench.run_until(until).await;
    assert!(whole.as_object().unwrap()["word"].is_null(), "{whole}");
    assert_eq!(
        whole["status"],
        session_status_of(&bench.url, &session).await
    );
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_session_list_in_the_pick_is_cut_at_the_read_end() {
    common::pick_cut_at_the_read_end("opi_debug_run_until").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_pick_sends_nothing_after_it() {
    common::pick_cancel_sends_nothing("opi_debug_run_until").await;
}
