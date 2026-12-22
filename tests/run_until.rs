//! Run until a word reaches a value, and a cancelled call stops

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{
    AT_LEAST, AT_LEAST_DATA, BP, CHANGE_BOUND, FAULTS, Frames, HALT_BOUND, HALT_POLL, HITS,
    HOLD_CHANGE, HOLD_LONG, LONG_WAIT_MS, Mcp, PROBE, QUIET, READ_END_BOUND, READ_WAIT_MS, Relay,
    SHORT_WAIT_MS, TARGET, ToolResult, WORD, attached, client, commands, id, log_lines, logged_hub,
    once_free, relay_bench, session_status_of, short_session, tool_named, until_logged,
    until_recovering, url, word_moves_in_the_fine_phase,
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
/// Word 15 as the hub sends memory: base64 of its little-endian bytes
const FIFTEEN: &str = "DwAAAA==";

/// opi-hub with a worker command log, MCP and one session
struct Bench {
    relay: Option<Relay>,
    _hub: HubServerTask,
    /// opi-hub url, never through the relay
    url: String,
    _dir: TempDir,
    log: PathBuf,
    mcp: Mcp,
    session: String,
}

/// Bench on a scripted worker with args, attached with options
async fn bench(args: &[&str], options: Value) -> Bench {
    bench_with(args, options, false).await
}

/// Bench as above with the MCP through a relay
async fn relayed_bench(args: &[&str], options: Value) -> Bench {
    bench_with(args, options, true).await
}

async fn bench_with(args: &[&str], options: Value, relayed: bool) -> Bench {
    let (dir, log, hub) = logged_hub(args, 0).await;
    let relay = if relayed {
        Some(Relay::to(&hub).await)
    } else {
        None
    };
    let hub_url = url(&hub);
    let mut mcp = Mcp::at(&relay.as_ref().map_or_else(|| hub_url.clone(), Relay::url));
    mcp.initialize().await;
    let session = attached(&mut mcp, options).await;
    Bench {
        relay,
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
    tokio::time::sleep(HALT_POLL).await;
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
    tokio::time::sleep(HALT_POLL).await;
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
    let mut bench = relayed_bench(&HITS, json!({})).await;
    bench.write("09000000").await;
    let relay = bench.relay.as_ref().expect("relayed bench");
    assert_eq!(relay.accepted(), 1);
    relay.slow_replies();
    let call = bench
        .mcp
        .send_call("opi_debug_run_until", bench.until(AT_LEAST, LONG_WAIT_MS))
        .await;
    until_logged(&bench.log, "breakpoint_set", 1).await;
    until_logged(&bench.log, "run", 1).await;
    relay.cut();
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
    assert_eq!(relay.accepted(), 1);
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

/// Word read hold: one fits before the read end, two in a row do not
const HOLD_EACH_READ: Duration = Duration::from_millis(800);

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
        relay: None,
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
    frames.hold("session.status", &bench.session, HOLD_LONG);
    let started = Instant::now();
    let ran = bench
        .mcp
        .call("opi_debug_run_until", bench.until(AT_LEAST, READ_WAIT_MS))
        .await;
    let took = started.elapsed();
    assert!(took < READ_END_BOUND, "{took:?}");
    assert!(ran.is_error(), "{}", ran.0);
    assert_eq!(ran.json()["timeout_ms"], READ_WAIT_MS, "{}", ran.0);
    assert_eq!(own_commands(&bench.log), 0);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_word_read_ends_at_the_read_end_with_the_last_status() {
    let (mut bench, frames) = held_bench(&["success"], json!({})).await;
    frames.hold("debug.read_memory", &bench.session, HOLD_LONG);
    let (ran, took) = bench.run_until(bench.until(AT_LEAST, READ_WAIT_MS)).await;
    assert!(took < READ_END_BOUND, "{took:?}");
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(ran["status"]["run_state"], "running", "{ran}");
    assert!(ran["word"].is_null(), "{ran}");
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn word_reads_in_a_row_share_one_read_end() {
    let (mut bench, frames) = held_bench(&["success"], json!({})).await;
    frames.hold("debug.read_memory", &bench.session, HOLD_EACH_READ);
    let (ran, took) = bench.run_until(bench.until(AT_LEAST, READ_WAIT_MS)).await;
    assert!(took < READ_END_BOUND, "{took:?}");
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
async fn a_cut_status_after_the_coarse_halt_is_never_met() {
    let (mut bench, frames) = held_bench(&["success"], json!({})).await;
    // Start and first coarse statuses pass, the post-halt one is held
    frames.hold_after("session.status", &bench.session, 2, HOLD_LONG);
    let (ran, took) = bench.run_until(bench.until(0, READ_WAIT_MS)).await;
    assert!(took < READ_END_BOUND, "{took:?}");
    assert_eq!(
        commands(&bench.log, "halt"),
        1,
        "{ran} {:?}",
        log_lines(&bench.log)
    );
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(ran["overshot"], false, "{ran}");
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cut_after_a_hit_keeps_the_hit() {
    let (mut bench, frames) = fine_bench().await;
    // The start word passes, the word after the first hit is held
    frames.hold_after("debug.read_memory", &bench.session, 1, HOLD_LONG);
    let (ran, took) = bench.run_until(bench.until(AT_LEAST, READ_WAIT_MS)).await;
    assert!(took < READ_END_BOUND, "{took:?}");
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
