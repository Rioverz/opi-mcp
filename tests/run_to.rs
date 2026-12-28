//! Run to a function or address in one call

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::{
    BREAKPOINTS, CHANGE_BOUND, ElfBench, FAULTS, Frames, HALT_POLL, HITS, HOLD_CHANGE, HOLD_LONG,
    LONG_WAIT_MS, MAIN, MAIN_AT, Mcp, NOWHERE, PC, QUIET, READ_END_BOUND, READ_FLOOR_MS,
    READ_WAIT_MS, REPLY_BUDGET, SHORT_WAIT_MS, STB_LOCAL, STT_FUNC, TEXT, ToolResult, UNKNOWN,
    assert_refusal_with_core, attached, call_until, cancel_in_the_status_after_the_halt, client,
    commands, count, dead_url, elf_bench, firmware, id, log_lines, once_free, outside_elf, refused,
    refused_breakpoint, send_into_the_status_after_the_halt, session_status_of,
    take_every_breakpoint, until_logged, until_statuses, url,
};
use opi_protocol::ForceApproval;
use opi_symbols::test_elf::TestElf;
use serde_json::{Value, json};

/// Index of the first log line equal to the command
fn line_of(log: &Path, command: &str) -> usize {
    let lines = log_lines(log);
    lines
        .iter()
        .position(|line| line == command)
        .unwrap_or_else(|| panic!("{command} not logged: {lines:?}"))
}

fn run_to_main(session: &str, timeout_ms: u64) -> Value {
    json!({"session_id": session, "address": MAIN_AT, "timeout_ms": timeout_ms})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_function_is_reached_in_one_call() {
    assert_eq!(MAIN_AT, u64::from(MAIN) - 1);
    let (mut bench, session) = ElfBench::at_pc(&HITS, MAIN_AT).await;
    let result = bench
        .mcp
        .call(
            "opi_debug_run_to",
            json!({"session_id": session, "symbol": "main", "elf": bench.elf,
                "timeout_ms": SHORT_WAIT_MS}),
        )
        .await;
    assert!(!result.is_error(), "{}", result.0);
    assert_eq!(
        result.json(),
        json!({
            "function": "main",
            "halted": true,
            "offset": "0x00000000",
            "pc": "0x08000260",
            "reached": true,
            "stop_reason": "breakpoint",
            "summary": "halted (breakpoint) at 0x08000260 in main+0x0",
        })
    );
    let text = result.text();
    assert!(text.len() < REPLY_BUDGET, "{} bytes: {text}", text.len());
    // Set at the address of main in decimal, run, clear, no halt
    let lines = log_lines(&bench.log);
    let set = line_of(&bench.log, "breakpoint_set");
    assert_eq!(
        lines[set + 1],
        format!("breakpoint_set {MAIN_AT}"),
        "{lines:?}"
    );
    assert!(set < line_of(&bench.log, "run"), "{lines:?}");
    assert!(
        line_of(&bench.log, "run") < line_of(&bench.log, "breakpoint_clear"),
        "{lines:?}"
    );
    for command in ["breakpoint_set", "run", "breakpoint_clear", "read_register"] {
        assert_eq!(commands(&bench.log, command), 1, "{command}: {lines:?}");
    }
    assert_eq!(commands(&bench.log, "halt"), 0, "{lines:?}");
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_address_without_an_elf_names_no_function() {
    let (mut bench, session) = ElfBench::at_pc(&HITS, MAIN_AT).await;
    let reached = bench
        .mcp
        .ok(
            "opi_debug_run_to",
            json!({"session_id": session, "address": "0x08000260", "timeout_ms": SHORT_WAIT_MS}),
        )
        .await;
    assert_eq!(reached["reached"], true, "{reached}");
    assert_eq!(reached["pc"], "0x08000260", "{reached}");
    assert!(reached.get("function").is_none(), "{reached}");
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_odd_arm_address_is_reached_at_the_even_pc() {
    let (mut bench, session) = ElfBench::at_pc(&HITS, MAIN_AT).await;
    let reached = bench
        .mcp
        .ok(
            "opi_debug_run_to",
            json!({"session_id": session, "address": format!("{MAIN:#010x}"),
                "timeout_ms": SHORT_WAIT_MS}),
        )
        .await;
    assert_eq!(reached["reached"], true, "{reached}");
    assert_eq!(reached["halted"], true, "{reached}");
    assert_eq!(reached["pc"], "0x08000260", "{reached}");
    // opi-hub cleared bit 0 on this Cortex-M bench
    let lines = log_lines(&bench.log);
    let set = line_of(&bench.log, "breakpoint_set");
    assert_eq!(
        lines[set + 1],
        format!("breakpoint_set {MAIN_AT}"),
        "{lines:?}"
    );
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 1, "{lines:?}");
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_near_address_is_not_reached() {
    let (mut bench, session) = ElfBench::at_pc(&HITS, MAIN_AT).await;
    for address in ["0x0800025e", "0x08000262", "0x08000263"] {
        let stop = bench
            .mcp
            .ok(
                "opi_debug_run_to",
                json!({"session_id": session, "address": address, "timeout_ms": SHORT_WAIT_MS}),
            )
            .await;
        assert_eq!(stop["reached"], false, "{address}: {stop}");
        assert_eq!(stop["pc"], "0x08000260", "{address}: {stop}");
    }
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_elsewhere_is_not_reached() {
    let (mut bench, session) = ElfBench::at_pc(&HITS, PC).await;
    let stop = bench
        .mcp
        .ok(
            "opi_debug_run_to",
            json!({"session_id": session, "symbol": "main", "elf": bench.elf,
                "timeout_ms": SHORT_WAIT_MS}),
        )
        .await;
    assert_eq!(stop["reached"], false, "{stop}");
    assert_eq!(stop["halted"], true, "{stop}");
    assert_eq!(stop["function"], "main", "{stop}");
    assert_eq!(stop["offset"], "0x00000014", "{stop}");
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 1);
    assert!(bench.mcp.close().await.success());

    let (mut bench, session) = ElfBench::at_pc(&FAULTS, PC).await;
    let stop = bench
        .mcp
        .ok("opi_debug_run_to", run_to_main(&session, SHORT_WAIT_MS))
        .await;
    assert_eq!(stop["reached"], false, "{stop}");
    assert_eq!(stop["stop_reason"], "fault", "{stop}");
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 1);
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_timeout_leaves_the_target_running_and_clears() {
    let (mut bench, session) = elf_bench(&BREAKPOINTS).await.halted().await;
    let started = Instant::now();
    let ran = bench
        .mcp
        .ok("opi_debug_run_to", run_to_main(&session, SHORT_WAIT_MS))
        .await;
    let took = started.elapsed();
    assert_eq!(
        ran,
        json!({
            "halted": false,
            "reached": false,
            "stop_reason": null,
            "summary": "target running after 500 ms: opi_debug_halt, then opi_debug_stop_reason; \
             or opi_debug_wait_halt if a breakpoint is set",
        })
    );
    assert!(took < READ_END_BOUND, "{took:?}");
    for command in ["breakpoint_set", "run", "breakpoint_clear"] {
        assert_eq!(commands(&bench.log, command), 1, "{command}");
    }
    // The one halt is from opi_debug_halt, before the run
    let lines = log_lines(&bench.log);
    assert_eq!(commands(&bench.log, "halt"), 1, "{lines:?}");
    assert!(
        line_of(&bench.log, "halt") < line_of(&bench.log, "run"),
        "{lines:?}"
    );
    assert_eq!(commands(&bench.log, "read_register"), 0, "{lines:?}");
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_start_halts_then_sets_and_runs() {
    let mut bench = elf_bench(&BREAKPOINTS).await;
    let session = attached(&mut bench.mcp, json!({})).await;
    let ran = bench
        .mcp
        .ok("opi_debug_run_to", run_to_main(&session, SHORT_WAIT_MS))
        .await;
    assert_eq!(
        ran["summary"],
        "target running after 500 ms: opi_debug_halt, then opi_debug_stop_reason; \
             or opi_debug_wait_halt if a breakpoint is set",
        "{ran}"
    );
    let order = ["halt", "breakpoint_set", "run", "breakpoint_clear"]
        .map(|command| line_of(&bench.log, command));
    assert!(order.is_sorted(), "{:?}", log_lines(&bench.log));
    for command in ["halt", "breakpoint_set", "run", "breakpoint_clear"] {
        assert_eq!(commands(&bench.log, command), 1, "{command}");
    }
    assert!(bench.mcp.close().await.success());
}

/// Nothing set, run or halted by the call
fn assert_unchanged(reply: &Value, summary: &str, log: &Path) {
    assert_eq!(reply["reached"], false, "{reply}");
    assert_eq!(reply["halted"], false, "{reply}");
    assert_eq!(reply["summary"], summary, "{reply}");
    for command in [
        "breakpoint_set",
        "breakpoint_clear",
        "halt",
        "read_register",
    ] {
        assert_eq!(commands(log, command), 0, "{command}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_locked_up_start_changes_nothing() {
    let (mut bench, session) = ElfBench::locked_up().await;
    let reply = bench
        .mcp
        .ok("opi_debug_run_to", run_to_main(&session, SHORT_WAIT_MS))
        .await;
    assert_unchanged(
        &reply,
        "locked up: opi_debug_halt, then opi_debug_stack_trace; \
         if it has no frames, opi_debug_stop_reason with registers true",
        &bench.log,
    );
    // Only the run of opi_debug_run
    assert_eq!(commands(&bench.log, "run"), 1);
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_detached_start_changes_nothing() {
    let (mut bench, opener, id) = ElfBench::detached().await;
    // A not-halted start changes nothing, so calling until detached is safe
    let reply = call_until(
        &mut bench.mcp,
        "opi_debug_run_to",
        run_to_main(&id, 1),
        "detached",
    )
    .await;
    assert_unchanged(
        &reply,
        "detached (worker_start_failed): opi_session_attach",
        &bench.log,
    );
    assert_eq!(commands(&bench.log, "run"), 0);
    opener.close().await;
    assert!(bench.mcp.close().await.success());
}

/// Two local functions named tick, as static helpers of two files
fn two_ticks() -> Vec<u8> {
    let local = (STB_LOCAL << 4) | STT_FUNC;
    TestElf::new()
        .symbol("tick", 0x0800_0401, 16, local, TEXT)
        .symbol("tick", 0x0800_0501, 16, local, TEXT)
        .bytes()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_symbol_or_argument_is_named_and_nothing_is_sent() {
    let dir = tempfile::tempdir().unwrap();
    let elf = dir.path().join("firmware.elf");
    std::fs::write(&elf, firmware()).unwrap();
    let ticks = dir.path().join("ticks.elf");
    std::fs::write(&ticks, two_ticks()).unwrap();
    let (elf, ticks) = (elf.to_str().unwrap(), ticks.to_str().unwrap());
    let mut mcp = Mcp::reading(&dead_url(), &[dir.path()]);
    mcp.initialize().await;
    let session = id(UNKNOWN);
    let cases = [
        (
            json!({"symbol": "nothing", "elf": elf}),
            "symbol",
            "no function nothing in the ELF; give the exact name of a function",
        ),
        (
            json!({"symbol": "vector_copy", "elf": elf}),
            "symbol",
            "no function vector_copy in the ELF; give the exact name of a function",
        ),
        (
            json!({"symbol": "tick", "elf": ticks}),
            "symbol",
            "tick is at 0x08000400, 0x08000500: pass address",
        ),
        (json!({"symbol": "main"}), "elf", "symbol needs elf"),
        (
            json!({"symbol": "main", "address": MAIN_AT, "elf": elf}),
            "symbol",
            "give symbol or address, not both",
        ),
        (json!({"elf": elf}), "symbol", "give symbol or address"),
        (
            json!({"address": MAIN_AT, "timeout_ms": 0}),
            "timeout_ms",
            "0 is not from 1 to 60000",
        ),
    ];
    for (mut arguments, name, problem) in cases {
        arguments["session_id"] = json!(session);
        if arguments.get("timeout_ms").is_none() {
            arguments["timeout_ms"] = json!(SHORT_WAIT_MS);
        }
        refused(&mut mcp, "opi_debug_run_to", arguments, name, problem).await;
    }
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hub_failure_after_the_set_clears_once() {
    let (mut bench, session) = elf_bench(&["pinned-breakpoints", "--refuse-run-after-breakpoint"])
        .await
        .halted()
        .await;
    let ran = bench
        .mcp
        .call("opi_debug_run_to", run_to_main(&session, LONG_WAIT_MS))
        .await;
    assert!(ran.is_error(), "{}", ran.0);
    assert_eq!(commands(&bench.log, "breakpoint_set"), 1);
    assert_eq!(commands(&bench.log, "run"), 1);
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 1);
    let lines = log_lines(&bench.log);
    assert!(
        line_of(&bench.log, "run") < line_of(&bench.log, "breakpoint_clear"),
        "{lines:?}"
    );
    // The refusal is the run refusal, as opi_debug_run gets
    let run = bench
        .mcp
        .call("opi_debug_run", json!({"session_id": session}))
        .await;
    assert!(run.is_error(), "{}", run.0);
    assert!(ran.json()["data"]["code"].is_string(), "{}", ran.0);
    assert_eq!(ran.json()["data"]["code"], run.json()["data"]["code"]);
    assert!(bench.mcp.close().await.success());
}

/// How opi-hub answers the run after a refused breakpoint
enum Run {
    Answered,
    Refused,
}

/// Call on a core with no breakpoint unit left, running first if asked
///
/// Returns the plain refusal of a breakpoint, the error, the run state
/// after it and the runs the call sent
async fn refused_set(running: bool, run: Run) -> (Value, Value, Value, usize) {
    let (bench, frames) = ElfBench::held(&BREAKPOINTS).await;
    let (mut bench, session) = bench.halted().await;
    let plain = take_every_breakpoint(&mut bench.mcp, &session, json!(MAIN_AT)).await;
    if running {
        bench
            .mcp
            .ok("opi_debug_run", json!({"session_id": session}))
            .await;
    }
    match run {
        Run::Answered => {}
        // A session opi-hub does not know, so it refuses the run
        Run::Refused => frames.rewrite_on("debug.run", &session, "session_id", json!(id(UNKNOWN))),
    }
    let mark = frames.mark();
    let ran = bench
        .mcp
        .call("opi_debug_run_to", run_to_main(&session, LONG_WAIT_MS))
        .await;
    assert!(ran.is_error(), "{}", ran.0);
    let runs = count(&frames.since(mark), "debug.run");
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 0);
    let status = session_status_of(&url(&bench.hub), &session).await;
    assert!(bench.mcp.close().await.success());
    (plain, ran.json(), status["run_state"].clone(), runs)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_breakpoint_runs_a_core_that_ran_and_says_so() {
    let (plain, error, state, runs) = refused_set(true, Run::Answered).await;
    assert_refusal_with_core(&error, &plain, "target running");
    assert_eq!((state, runs), (json!("running"), 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_breakpoint_whose_status_read_fails_says_the_state_is_not_known() {
    let (bench, frames) = ElfBench::held(&BREAKPOINTS).await;
    let (mut bench, session) = bench.halted().await;
    let plain = take_every_breakpoint(&mut bench.mcp, &session, json!(MAIN_AT)).await;
    bench
        .mcp
        .ok("opi_debug_run", json!({"session_id": session}))
        .await;
    // The statuses at the start and after the halt pass, the last is held
    frames.hold_after("session.status", &session, 2, HOLD_LONG);
    let mark = frames.mark();
    let ran = bench
        .mcp
        .call("opi_debug_run_to", run_to_main(&session, LONG_WAIT_MS))
        .await;
    assert!(ran.is_error(), "{}", ran.0);
    assert_refusal_with_core(&ran.json(), &plain, "target state not known");
    assert_eq!(count(&frames.since(mark), "debug.run"), 1);
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_breakpoint_leaves_a_halted_core_halted_and_says_so() {
    let (plain, error, state, runs) = refused_set(false, Run::Answered).await;
    assert_refusal_with_core(&error, &plain, "target halted");
    assert_eq!((state, runs), (json!("halted"), 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_run_after_a_refused_breakpoint_says_the_core_is_halted() {
    let (plain, error, state, runs) = refused_set(true, Run::Refused).await;
    assert_refusal_with_core(&error, &plain, "target halted");
    assert_eq!((state, runs), (json!("halted"), 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_lost_after_a_refused_breakpoint_holds_the_next_change_back() {
    let (bench, frames) = ElfBench::held(&BREAKPOINTS).await;
    let (mut bench, session) = bench.halted().await;
    let plain = take_every_breakpoint(&mut bench.mcp, &session, json!(MAIN_AT)).await;
    let named = json!({"session_id": session});
    bench.mcp.ok("opi_debug_run", named.clone()).await;
    frames.drop_on("debug.run", &session);
    let mark = frames.mark();
    let ran = bench
        .mcp
        .call("opi_debug_run_to", run_to_main(&session, LONG_WAIT_MS))
        .await;
    assert!(ran.is_error(), "{}", ran.0);
    let error = ran.json();
    let refusal = plain["message"].as_str().unwrap();
    assert_eq!(
        error["message"],
        format!("{refusal}; target state not known"),
        "{error}"
    );
    assert_eq!(error["reason"], plain["reason"], "{error}");
    assert_eq!(error["target_state_uncertain"], true, "{error}");
    assert_eq!(error["action"], "check_target", "{error}");
    let step = error["next_step"].as_str().unwrap();
    assert!(step.starts_with("opi_debug_stop_reason "), "{error}");
    assert_eq!(count(&frames.since(mark), "debug.run"), 1);

    // No change goes out until a read answered
    let mark = frames.mark();
    let next = bench.mcp.call("opi_debug_halt", named.clone()).await;
    assert!(next.is_error(), "{}", next.0);
    assert_eq!(count(&frames.since(mark), "debug.halt"), 0);
    bench.mcp.ok("opi_debug_stop_reason", named.clone()).await;
    bench.mcp.ok("opi_debug_halt", named).await;
    assert!(bench.mcp.close().await.success());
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
        let (bench, frames) = ElfBench::held(&BREAKPOINTS).await;
        let (mut bench, session) = bench.halted().await;
        bench
            .mcp
            .ok("opi_debug_run", json!({"session_id": session}))
            .await;
        // The late answer to the halt leaves time to arm the reason
        frames.hold_once("debug.halt", &session, HOLD_CHANGE);
        let mark = frames.mark();
        let call = bench
            .mcp
            .send_call("opi_debug_run_to", run_to_main(&session, LONG_WAIT_MS))
            .await;
        frames.until_sent(mark, "debug.halt").await;
        frames.answer_with(
            "session.status",
            &session,
            Value::Null,
            member,
            json!(value),
        );
        let ran = bench.mcp.call_answer(call, "opi_debug_run_to").await;
        assert!(!ran.is_error(), "{value}: {}", ran.0);
        let ran = ran.json();
        assert_eq!(ran["reached"], false, "{ran}");
        if member == "stop_reason" {
            assert_eq!(ran["halted"], true, "{ran}");
            assert_eq!(ran["stop_reason"], value, "{ran}");
        }
        let summary = ran["summary"].as_str().unwrap();
        assert_eq!(summary.ends_with(NOTHING_DONE), stopped, "{ran}");
        nothing_set_or_run(&frames, mark);
        let status = session_status_of(&url(&bench.hub), &session).await;
        assert_eq!(status["run_state"], "halted", "{status}");
        assert!(bench.mcp.close().await.success());
    }
}

/// Words for a breakpoint that the halt of the call found
const AT_BREAKPOINT: &str =
    "the call's halt found the target at a breakpoint or a semihosting call";

/// Running core that reads as stopped for the reason once the call halts it
///
/// Returns the bench, its frames and session, the mark and the call
async fn stop_at_the_halt(
    reason: &str,
    every_unit_taken: bool,
) -> (ElfBench, Frames, String, usize, i64) {
    let (bench, frames) = ElfBench::held(&BREAKPOINTS).await;
    let (mut bench, session) = bench.halted().await;
    if every_unit_taken {
        take_every_breakpoint(&mut bench.mcp, &session, json!(MAIN_AT)).await;
    }
    bench
        .mcp
        .ok("opi_debug_run", json!({"session_id": session}))
        .await;
    frames.hold_once("debug.halt", &session, HOLD_CHANGE);
    let mark = frames.mark();
    let call = bench
        .mcp
        .send_call("opi_debug_run_to", run_to_main(&session, LONG_WAIT_MS))
        .await;
    frames.until_sent(mark, "debug.halt").await;
    frames.answer_with(
        "session.status",
        &session,
        Value::Null,
        "stop_reason",
        json!(reason),
    );
    (bench, frames, session, mark, call)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_breakpoint_found_at_the_halt_of_the_call_goes_on() {
    let (mut bench, frames, _, mark, call) = stop_at_the_halt("breakpoint", false).await;
    let ran = bench.mcp.call_answer(call, "opi_debug_run_to").await;
    assert!(!ran.is_error(), "{}", ran.0);
    let sent = frames.since(mark);
    for method in ["debug.halt", "debug.set_breakpoint", "debug.run"] {
        assert_eq!(count(&sent, method), 1, "{method}: {sent:?}");
    }
    let ran = ran.json();
    let summary = ran["summary"].as_str().unwrap();
    assert!(summary.starts_with("target running after"), "{ran}");
    assert!(
        summary.ends_with(&format!("; {AT_BREAKPOINT} and ran it on")),
        "{ran}"
    );
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_breakpoint_leaves_a_core_found_at_a_breakpoint_halted_and_says_so() {
    let (mut bench, frames, session, mark, call) = stop_at_the_halt("breakpoint", true).await;
    let ran = bench.mcp.call_answer(call, "opi_debug_run_to").await;
    assert!(ran.is_error(), "{}", ran.0);
    let message = ran.json()["message"].clone();
    let core = format!("; {AT_BREAKPOINT}; nothing was run; target halted");
    assert!(message.as_str().unwrap().ends_with(&core), "{message}");
    assert_eq!(count(&frames.since(mark), "debug.run"), 0);
    let status = session_status_of(&url(&bench.hub), &session).await;
    assert_eq!(status["run_state"], "halted", "{status}");
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failure_after_a_stop_found_at_the_halt_names_that_stop() {
    let ran_on = format!("; {AT_BREAKPOINT} and ran it on; target running");
    let nothing_done = format!("{NOTHING_DONE}; target halted");
    // What the halt found, the read refused after it, and the end of the error
    for (reason, refused, core) in [
        ("breakpoint", "session.status", ran_on),
        ("fault", "debug.read_register", nothing_done),
    ] {
        let (mut bench, frames, session, mark, call) = stop_at_the_halt(reason, false).await;
        if reason == "breakpoint" {
            frames.until_sent(mark, "debug.run").await;
        }
        frames.rewrite_on(refused, &session, "session_id", json!(id(UNKNOWN)));
        let ran = bench.mcp.call_answer(call, "opi_debug_run_to").await;
        assert!(ran.is_error(), "{reason}: {}", ran.0);
        let error = ran.json();
        let message = error["message"].as_str().unwrap();
        assert!(message.ends_with(&core), "{reason}: {error}");
        assert!(bench.mcp.close().await.success());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_halt_answered_past_the_deadline_runs_nothing_and_says_halted() {
    let (bench, frames) = ElfBench::held(&BREAKPOINTS).await;
    let (mut bench, session) = bench.halted().await;
    bench
        .mcp
        .ok("opi_debug_run", json!({"session_id": session}))
        .await;
    frames.hold_once("debug.halt", &session, HOLD_CHANGE);
    let mark = frames.mark();
    let ran = bench
        .mcp
        .ok("opi_debug_run_to", run_to_main(&session, READ_WAIT_MS))
        .await;
    assert_eq!(
        ran,
        json!({
            "halted": true,
            "reached": false,
            "stop_reason": "user_halt",
            "summary": "1000 ms passed before the run: nothing was run, the target is halted; \
                        opi_debug_run lets it run",
        })
    );
    nothing_set_or_run(&frames, mark);
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_status_after_the_halt_is_waited_for_and_the_call_goes_on() {
    let (bench, frames) = ElfBench::held(&BREAKPOINTS).await;
    let (mut bench, session) = bench.halted().await;
    bench
        .mcp
        .ok("opi_debug_run", json!({"session_id": session}))
        .await;
    let (mark, call) = send_into_the_status_after_the_halt(
        &mut bench.mcp,
        &frames,
        &session,
        ("opi_debug_run_to", run_to_main(&session, LONG_WAIT_MS)),
        HOLD_CHANGE,
    )
    .await;
    let ran = bench.mcp.call_answer(call, "opi_debug_run_to").await;
    assert!(!ran.is_error(), "{}", ran.0);
    let sent = frames.since(mark);
    for method in ["debug.set_breakpoint", "debug.run"] {
        assert_eq!(count(&sent, method), 1, "{sent:?}");
    }
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_status_after_the_halt_ends_the_call_at_once() {
    let (bench, frames) = ElfBench::held(&BREAKPOINTS).await;
    let (mut bench, session) = bench.halted().await;
    bench
        .mcp
        .ok("opi_debug_run", json!({"session_id": session}))
        .await;
    let arguments = run_to_main(&session, LONG_WAIT_MS);
    let tool = "opi_debug_run_to";
    cancel_in_the_status_after_the_halt(&mut bench.mcp, &frames, &session, tool, arguments).await;
    assert!(bench.mcp.close().await.success());
}

/// End of the summary when the core stopped before the halt of the call
const NOTHING_DONE: &str =
    "; the target stopped before this call set its breakpoint; nothing was set or run";

/// The call halted the core and went no further
fn nothing_set_or_run(frames: &Frames, mark: usize) {
    let sent = frames.since(mark);
    assert_eq!(count(&sent, "debug.halt"), 1, "{sent:?}");
    for method in ["debug.set_breakpoint", "debug.run"] {
        assert_eq!(count(&sent, method), 0, "{sent:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_status_after_the_halt_of_the_call_ends_it() {
    let (bench, frames) = ElfBench::held(&BREAKPOINTS).await;
    let (mut bench, session) = bench.halted().await;
    bench
        .mcp
        .ok("opi_debug_run", json!({"session_id": session}))
        .await;
    frames.hold_after("session.status", &session, 1, HOLD_LONG);
    let mark = frames.mark();
    let ran = bench
        .mcp
        .call("opi_debug_run_to", run_to_main(&session, READ_WAIT_MS))
        .await;
    assert!(ran.is_error(), "{}", ran.0);
    let error = ran.json();
    assert_eq!(error["target_state_uncertain"], true, "{error}");
    let message = error["message"].as_str().unwrap();
    assert!(message.ends_with("; target state not known"), "{error}");
    nothing_set_or_run(&frames, mark);
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_breakpoint_set_with_no_known_outcome_says_the_state_is_not_known() {
    let (bench, frames) = ElfBench::held(&BREAKPOINTS).await;
    let (mut bench, session) = bench.halted().await;
    bench
        .mcp
        .ok("opi_debug_run", json!({"session_id": session}))
        .await;
    frames.drop_on("debug.set_breakpoint", &session);
    let mark = frames.mark();
    let ran = bench
        .mcp
        .call("opi_debug_run_to", run_to_main(&session, LONG_WAIT_MS))
        .await;
    assert!(ran.is_error(), "{}", ran.0);
    let error = ran.json();
    assert_eq!(error["target_state_uncertain"], true, "{error}");
    let message = error["message"].as_str().unwrap();
    assert!(message.ends_with("; target state not known"), "{error}");
    assert_eq!(count(&frames.since(mark), "debug.run"), 0);
    let status = session_status_of(&url(&bench.hub), &session).await;
    assert_eq!(status["run_state"], "halted", "{status}");
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failure_after_the_stop_says_the_state_read_then() {
    // A lost clear leaves no connection to read the state on
    for (fails, core) in [
        ("debug.clear_breakpoint", "; target state not known"),
        ("debug.read_register", "; target halted"),
    ] {
        let (bench, frames) = ElfBench::held(&HITS).await;
        let (mut bench, session) = bench.halted().await;
        if fails == "debug.clear_breakpoint" {
            frames.drop_on(fails, &session);
        } else {
            // A lost read is sent again, so opi-hub refuses this one
            frames.rewrite_on(fails, &session, "session_id", json!(id(UNKNOWN)));
        }
        let mark = frames.mark();
        let ran = bench
            .mcp
            .call("opi_debug_run_to", run_to_main(&session, LONG_WAIT_MS))
            .await;
        assert!(ran.is_error(), "{fails}: {}", ran.0);
        let error = ran.json();
        let message = error["message"].as_str().unwrap();
        assert!(message.ends_with(core), "{fails}: {error}");
        assert_eq!(count(&frames.since(mark), "debug.run"), 1, "{fails}");
        let status = session_status_of(&url(&bench.hub), &session).await;
        assert_eq!(status["run_state"], "halted", "{fails}: {status}");
        assert!(bench.mcp.close().await.success());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failure_before_any_change_says_no_state() {
    let (bench, frames) = ElfBench::held(&HITS).await;
    let (mut bench, session) = bench.halted().await;
    // Only the start status is refused, a later one would be answered
    frames.rewrite_on("session.status", &session, "session_id", json!(id(UNKNOWN)));
    let mark = frames.mark();
    let ran = bench
        .mcp
        .call("opi_debug_run_to", run_to_main(&session, LONG_WAIT_MS))
        .await;
    assert!(ran.is_error(), "{}", ran.0);
    let error = ran.json();
    let message = error["message"].as_str().unwrap();
    assert!(!message.contains("target "), "{error}");
    assert_eq!(frames.since(mark), ["session.status"]);
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_breakpoint_refused_to_an_observer_keeps_the_step_that_takes_control() {
    let (mut bench, session) = elf_bench(&BREAKPOINTS).await.halted().await;
    let other = client(&url(&bench.hub), "seizer").await;
    other
        .session(session.parse().unwrap())
        .force_control(ForceApproval::Interactive, "a test takes over")
        .await
        .unwrap();
    // The first refusal can carry the note on the lost session
    refused_breakpoint(&mut bench.mcp, &session, json!(MAIN_AT)).await;
    let plain = refused_breakpoint(&mut bench.mcp, &session, json!(MAIN_AT)).await;
    assert_eq!(plain["reason"], "no_controller", "{plain}");
    let ran = bench
        .mcp
        .call("opi_debug_run_to", run_to_main(&session, LONG_WAIT_MS))
        .await;
    assert!(ran.is_error(), "{}", ran.0);
    let error = ran.json();
    assert_refusal_with_core(&error, &plain, "target halted");
    let step = error["next_step"].as_str().unwrap();
    assert!(step.starts_with("opi_session_acquire"), "{error}");
    other.close().await;
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_breakpoint_refused_on_a_session_held_before_a_drop_names_the_core() {
    let (bench, frames) = ElfBench::held(&BREAKPOINTS).await;
    let (mut bench, session) = bench.halted().await;
    let plain = take_every_breakpoint(&mut bench.mcp, &session, json!(MAIN_AT)).await;
    frames.cut();
    let ran = bench
        .mcp
        .call("opi_debug_run_to", run_to_main(&session, LONG_WAIT_MS))
        .await;
    assert!(ran.is_error(), "{}", ran.0);
    let error = ran.json();
    let refusal = plain["message"].as_str().unwrap();
    assert_eq!(
        error["message"],
        format!("{refusal}; target halted"),
        "{error}"
    );
    let note = error["note"].as_str().unwrap_or_default();
    assert!(note.contains("took control of this session"), "{error}");
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_during_the_wait_clears_nothing() {
    let (mut bench, session) = elf_bench(&BREAKPOINTS).await.halted().await;
    let call = bench
        .mcp
        .send_call("opi_debug_run_to", run_to_main(&session, LONG_WAIT_MS))
        .await;
    until_logged(&bench.log, "run", 1).await;
    bench.mcp.cancel(call).await;
    tokio::time::sleep(HALT_POLL + QUIET).await;
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 0);
    // The breakpoint is left for the agent to clear
    let clear = json!({"session_id": session, "address": MAIN_AT});
    let cleared = once_free(&mut bench.mcp, "opi_breakpoint_clear", clear).await;
    assert!(!cleared.is_error(), "{}", cleared.0);
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lock_up_during_the_wait_is_not_reached() {
    let (mut bench, session) = elf_bench(&["pinned-breakpoints", "--lock-up"])
        .await
        .halted()
        .await;
    let reply = bench
        .mcp
        .ok("opi_debug_run_to", run_to_main(&session, LONG_WAIT_MS))
        .await;
    assert_eq!(reply["reached"], false, "{reply}");
    assert_eq!(reply["halted"], false, "{reply}");
    assert_eq!(
        reply["summary"],
        "locked up: opi_debug_halt, then opi_debug_stack_trace; \
         if it has no frames, opi_debug_stop_reason with registers true",
        "{reply}"
    );
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 1);
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_end_clear_answers_with_may_remain() {
    let (mut bench, frames, session) = ElfBench::held_halted().await;
    // The end clear names an address with no breakpoint, so the hub
    // refuses it
    frames.rewrite_on(
        "debug.clear_breakpoint",
        &session,
        "address",
        json!(NOWHERE),
    );
    let ran = bench
        .mcp
        .call("opi_debug_run_to", run_to_main(&session, READ_WAIT_MS))
        .await;
    assert!(!ran.is_error(), "{}", ran.0);
    assert_eq!(
        ran.json()["summary"],
        "target running after 1000 ms: opi_debug_halt, then opi_debug_stop_reason; \
             or opi_debug_wait_halt if a breakpoint is set; breakpoint at \
         0x08000260 may remain: opi_breakpoint_clear",
        "{}",
        ran.0
    );
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 0);
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_status_ends_with_the_timeout_answer_and_one_clear() {
    let (mut bench, frames, session) = ElfBench::held_halted().await;
    // The start status passes, the first wait status is held
    frames.hold_after("session.status", &session, 1, HOLD_LONG);
    let started = Instant::now();
    let ran = bench
        .mcp
        .ok("opi_debug_run_to", run_to_main(&session, READ_WAIT_MS))
        .await;
    let took = started.elapsed();
    // The read for the answer has a read floor of its own
    let read_floor = Duration::from_millis(READ_FLOOR_MS);
    assert!(took < READ_END_BOUND + read_floor, "{took:?}");
    assert_eq!(
        ran,
        json!({
            "halted": null,
            "reached": false,
            "stop_reason": null,
            "summary": "target state not known after 1000 ms: opi_debug_stop_reason",
        })
    );
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 1);
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_status_cut_in_the_wait_is_read_again_for_the_answer() {
    let (bench, frames) = ElfBench::held(&HITS).await;
    let (mut bench, session) = bench.halted().await;
    frames.hold_after("session.status", &session, 1, HOLD_LONG);
    let mark = frames.mark();
    let call = bench
        .mcp
        .send_call("opi_debug_run_to", run_to_main(&session, READ_WAIT_MS))
        .await;
    // Only the first status of the wait is held, the core halts at it
    until_statuses(&frames, mark, 2).await;
    frames.release();
    let ran = bench.mcp.call_answer(call, "opi_debug_run_to").await;
    assert!(!ran.is_error(), "{}", ran.0);
    let ran = ran.json();
    assert_eq!(ran["halted"], true, "{ran}");
    assert_eq!(ran["stop_reason"], "breakpoint", "{ran}");
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 1);
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_status_cut_in_the_wait_and_read_again_as_running_says_so() {
    let (mut bench, frames, session) = ElfBench::held_halted().await;
    frames.hold_after("session.status", &session, 1, HOLD_LONG);
    let mark = frames.mark();
    let call = bench
        .mcp
        .send_call("opi_debug_run_to", run_to_main(&session, READ_WAIT_MS))
        .await;
    // Only the first status of the wait is held, the next reads running
    until_statuses(&frames, mark, 2).await;
    frames.release();
    let ran = bench.mcp.call_answer(call, "opi_debug_run_to").await;
    assert!(!ran.is_error(), "{}", ran.0);
    let ran = ran.json();
    assert_eq!(ran["halted"], false, "{ran}");
    assert_eq!(
        ran["summary"],
        "target running after 1000 ms: opi_debug_halt, then opi_debug_stop_reason; \
             or opi_debug_wait_halt if a breakpoint is set",
        "{ran}"
    );
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 1);
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_clear_is_waited_for_not_cut() {
    let (mut bench, frames, session) = ElfBench::held_halted().await;
    frames.hold("debug.clear_breakpoint", &session, HOLD_CHANGE);
    let started = Instant::now();
    let ran = bench
        .mcp
        .ok("opi_debug_run_to", run_to_main(&session, READ_WAIT_MS))
        .await;
    let took = started.elapsed();
    assert!(took >= HOLD_CHANGE, "{took:?}");
    assert!(took < CHANGE_BOUND, "{took:?}");
    assert_eq!(ran["reached"], false, "{ran}");
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 1);
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_set_that_ends_past_the_deadline_runs_nothing_and_is_cleared() {
    let (mut bench, frames, session) = ElfBench::held_halted().await;
    frames.hold("debug.set_breakpoint", &session, HOLD_CHANGE);
    let ran = bench
        .mcp
        .ok("opi_debug_run_to", run_to_main(&session, READ_WAIT_MS))
        .await;
    assert_eq!(
        ran,
        json!({
            "halted": true,
            "reached": false,
            "stop_reason": "user_halt",
            "summary": "1000 ms passed before the run: nothing was run, the target is halted; \
                        opi_debug_run lets it run",
        })
    );
    assert_eq!(commands(&bench.log, "breakpoint_set"), 1);
    assert_eq!(commands(&bench.log, "run"), 0);
    assert_eq!(commands(&bench.log, "breakpoint_clear"), 1);
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_no_hub_made_is_refused_as_register_read() {
    let mut bench = elf_bench(&["success"]).await;
    let unknown = id(UNKNOWN);
    let ran: ToolResult = bench
        .mcp
        .call("opi_debug_run_to", run_to_main(&unknown, SHORT_WAIT_MS))
        .await;
    let register = bench
        .mcp
        .call(
            "opi_register_read",
            json!({"session_id": unknown, "name": "pc"}),
        )
        .await;
    assert!(ran.is_error(), "{}", ran.0);
    assert!(register.is_error(), "{}", register.0);
    assert_eq!(ran.json()["code"], register.json()["code"]);
    assert!(ran.json()["code"].is_i64(), "{}", ran.0);
    assert!(
        log_lines(&bench.log).is_empty(),
        "{:?}",
        log_lines(&bench.log)
    );
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_elf_outside_the_read_folders_with_an_address_fails_as_debug_stop_reason() {
    let (_allowed, _outside, elf, mut mcp) = outside_elf().await;
    let elf = elf.as_str();
    let session = id(UNKNOWN);

    let mut arguments = run_to_main(&session, SHORT_WAIT_MS);
    arguments["elf"] = json!(elf);
    let ran = mcp.call("opi_debug_run_to", arguments).await;
    let stop = mcp
        .call(
            "opi_debug_stop_reason",
            json!({"session_id": session, "elf": elf}),
        )
        .await;
    assert!(ran.is_error(), "{}", ran.0);
    assert_eq!(ran.json()["argument"], "elf", "{}", ran.0);
    assert_eq!(ran.json(), stop.json());
    assert!(!ran.text().contains("cannot connect"), "{}", ran.text());
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_session_list_in_the_pick_is_cut_at_the_read_end() {
    common::pick_cut_at_the_read_end("opi_debug_run_to").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_pick_sends_nothing_after_it() {
    common::pick_cancel_sends_nothing("opi_debug_run_to").await;
}
