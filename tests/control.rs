//! Target list, run control, breakpoints, halt wait and hex addresses

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::{
    BP, FLASH, Frames, HALT_BOUND, HOLD_ALWAYS, HOLD_LONG, LONG_WAIT_MS, Mcp, PROBE, RAM,
    READ_END_BOUND, READ_WAIT_MS, TARGET, TWO_PROBES, ToolResult, WORD, attached, attached_id,
    client, count, flash_on, held_bench, hub, hub_with_restarts, id, log_lines, logging_hub,
    merged, raw_image, reference_read, relay_bench, session_status_of, short_and_whole_attach,
    short_hub, short_probes, short_session, short_sessions, status, tool_named, until_recovering,
    url,
};
use opi_protocol::{
    DEFAULT_HALT_TIMEOUT_MS, ErrorCode, HubStatus, ProbeList, SessionList, max_halt_timeout_ms,
};
use serde_json::{Value, json};

/// Delay before the halt a waiting call sees
const HALT_AFTER: Duration = Duration::from_millis(300);
/// Address error text
const ADDRESS_SHAPES: &str = "expected an integer 0 or more, or 0x and 1 to 16 hex digits";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_target_list_holds_the_scripted_target() {
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let list = mcp
        .ok("opi_target_list", json!({"query": "stm32f072rb"}))
        .await;
    assert!(
        list["targets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|target| target["target"] == TARGET),
        "{list}"
    );
    assert!(mcp.close().await.success());
}

/// Page targets
fn targets(page: &Value) -> &Vec<Value> {
    page["targets"]
        .as_array()
        .unwrap_or_else(|| panic!("no targets: {page}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_query_puts_the_named_target_first() {
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let page = mcp
        .ok("opi_target_list", json!({"query": "stm32f072rb"}))
        .await;
    assert_eq!(targets(&page)[0]["target"], TARGET, "{page}");
    assert!(page["total"].as_u64().unwrap() >= 1, "{page}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_query_that_matches_nothing_gives_an_empty_page() {
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let page = mcp
        .ok(
            "opi_target_list",
            json!({"query": "no-such-target-anywhere"}),
        )
        .await;
    assert!(targets(&page).is_empty(), "{page}");
    assert_eq!(page["total"], 0, "{page}");
    assert!(page.get("next_offset").is_none(), "{page}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_arguments_gives_the_first_fifty() {
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let page = mcp.ok("opi_target_list", json!({})).await;
    assert_eq!(targets(&page).len(), 50, "{page}");
    assert_eq!(page["offset"], 0, "{page}");
    assert_eq!(page["next_offset"], 50, "{page}");
    let largest = mcp.ok("opi_target_list", json!({"limit": 200})).await;
    assert_eq!(page["total"], largest["total"], "{largest}");
    assert!(page["total"].as_u64().unwrap() > 50, "{page}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn limit_and_offset_walk_the_list() {
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let first = mcp.ok("opi_target_list", json!({"limit": 1})).await;
    assert_eq!(targets(&first).len(), 1, "{first}");
    assert_eq!(first["next_offset"], 1, "{first}");

    let second = mcp
        .ok("opi_target_list", json!({"offset": 1, "limit": 1}))
        .await;
    assert_eq!(targets(&second).len(), 1, "{second}");
    assert_eq!(second["offset"], 1, "{second}");
    assert_ne!(targets(&second)[0], targets(&first)[0], "{second}");

    let two = mcp.ok("opi_target_list", json!({"limit": 2})).await;
    assert_eq!(targets(&second)[0], targets(&two)[1], "{two}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_largest_page_is_two_hundred() {
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let page = mcp.ok("opi_target_list", json!({"limit": 200})).await;
    assert_eq!(targets(&page).len(), 200, "{page}");
    assert!(page["total"].as_u64().unwrap() > 200, "{page}");
    assert_eq!(page["next_offset"], 200, "{page}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_schema_states_the_page_bounds() {
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let tools = mcp.tools().await;
    let list = tool_named(&tools, "opi_target_list");
    let limit = &list["inputSchema"]["properties"]["limit"];
    assert_eq!(limit["minimum"], 1, "{list}");
    assert_eq!(limit["maximum"], 200, "{list}");
    assert_eq!(limit["default"], 50, "{list}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_limit_or_offset_is_named() {
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    for (arguments, name) in [
        (json!({"limit": 0}), "limit"),
        (json!({"limit": 201}), "limit"),
        (json!({"offset": -1}), "offset"),
    ] {
        let result = mcp.call("opi_target_list", arguments.clone()).await;
        assert!(result.is_error(), "{arguments}: {}", result.0);
        assert_eq!(result.json()["argument"], name, "{arguments}: {}", result.0);
    }
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_offset_past_the_end_gives_an_empty_page() {
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let total = mcp.ok("opi_target_list", json!({"limit": 1})).await["total"].clone();
    let page = mcp.ok("opi_target_list", json!({"offset": total})).await;
    assert!(targets(&page).is_empty(), "{page}");
    assert_eq!(page["total"], total, "{page}");
    assert!(page.get("next_offset").is_none(), "{page}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_halts_runs_and_resets_the_target() {
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let attached = mcp
        .ok(
            "opi_session_attach",
            json!({"probe": PROBE, "target": TARGET}),
        )
        .await;
    let session = attached["status"]["session_id"]
        .as_str()
        .unwrap_or_else(|| panic!("no session id: {attached}"))
        .to_owned();
    let session_key = session.parse().unwrap();

    let halted = mcp
        .ok("opi_debug_halt", json!({"session_id": session}))
        .await;
    assert_eq!(halted["ok"], true, "{halted}");
    assert_eq!(status(&mut mcp, session_key).await["run_state"], "halted");

    let running = mcp
        .ok("opi_debug_run", json!({"session_id": session}))
        .await;
    assert_eq!(running["ok"], true, "{running}");
    assert_eq!(status(&mut mcp, session_key).await["run_state"], "running");

    let reset = mcp
        .ok("opi_debug_reset", json!({"session_id": session}))
        .await;
    assert_eq!(reset["ok"], true, "{reset}");
    assert!(reset["operation_id"].is_u64(), "{reset}");
    assert!(mcp.close().await.success());
}

/// Halt on fresh logging opi-hub, result and worker log
async fn halt_logged(arguments: Value) -> (ToolResult, Vec<String>, usize) {
    let (halted, lines, _, _) = control_logged(None, "opi_debug_halt", arguments).await;
    let halts = count(&lines, "halt");
    (halted, lines, halts)
}

/// Log lines carrying a timeout for command
fn timeout_lines<'a>(lines: &'a [String], command: &str) -> Vec<&'a String> {
    let prefix = format!("{command} ");
    lines
        .iter()
        .filter(|line| line.starts_with(&prefix))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_halt_timeout_reaches_the_worker_and_its_absence_gives_the_hubs_default() {
    let (halted, lines, _) = halt_logged(json!({"timeout_ms": 200})).await;
    assert!(!halted.is_error(), "{}", halted.0);
    assert_eq!(timeout_lines(&lines, "halt"), ["halt 200"], "{lines:?}");

    let (halted, lines, _) = halt_logged(json!({})).await;
    assert!(!halted.is_error(), "{}", halted.0);
    let default = format!("halt {DEFAULT_HALT_TIMEOUT_MS}");
    assert_eq!(timeout_lines(&lines, "halt"), [&default], "{lines:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_halt_timeout_past_the_hubs_maximum_is_the_hubs_refusal_and_never_halts() {
    let (halted, lines, halts) =
        halt_logged(json!({"timeout_ms": max_halt_timeout_ms() + 1})).await;
    assert!(halted.is_error(), "{}", halted.0);
    let refusal = halted.json();
    assert_eq!(
        refusal["code"],
        ErrorCode::InvalidParams.code(),
        "{refusal}"
    );
    assert!(
        refusal["message"].as_str().unwrap().contains("timeout_ms"),
        "{refusal}"
    );
    assert!(refusal.get("argument").is_none(), "{refusal}");
    assert_eq!(halts, 0, "{lines:?}");
    assert!(timeout_lines(&lines, "halt").is_empty(), "{lines:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_halt_argument_is_named_and_never_sent() {
    for (arguments, name) in [
        (json!({"bogus": 1}), "bogus"),
        (json!({"timeout_ms": -1}), "timeout_ms"),
        (json!({"timeout_ms": u64::from(u32::MAX) + 1}), "timeout_ms"),
    ] {
        let (halted, lines, halts) = halt_logged(arguments.clone()).await;
        assert!(halted.is_error(), "{arguments}: {}", halted.0);
        assert_eq!(halted.json()["argument"], name, "{arguments}: {}", halted.0);
        assert_eq!(halts, 0, "{arguments}: {lines:?}");
        assert!(
            timeout_lines(&lines, "halt").is_empty(),
            "{arguments}: {lines:?}"
        );
    }
}

/// Tool after optional first on logging hub: result, log, frames, status
async fn control_logged(
    first: Option<&str>,
    tool: &str,
    arguments: Value,
) -> (ToolResult, Vec<String>, Vec<String>, Value) {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("commands.log");
    let (_hub, frames, mut mcp) = relay_bench(logging_hub(&log).await, Mcp::at).await;
    let session = attached(&mut mcp, json!({})).await;
    let on = json!({"session_id": session});
    if let Some(first) = first {
        mcp.ok(first, on.clone()).await;
    }
    let mark = frames.mark();
    let result = mcp.call(tool, merged(on, &arguments)).await;
    let sent = frames.since(mark);
    let status = status(&mut mcp, session.parse().unwrap()).await;
    assert!(mcp.close().await.success());
    (result, log_lines(&log), sent, status)
}

/// Reset after first on a logging hub: result, log, frames, run state
async fn reset_logged(
    first: &str,
    arguments: Value,
) -> (ToolResult, Vec<String>, Vec<String>, Value) {
    let (reset, lines, sent, status) =
        control_logged(Some(first), "opi_debug_reset", arguments).await;
    (reset, lines, sent, status["run_state"].clone())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reset_with_halt_reaches_the_worker_as_reset_halt_and_leaves_the_core_halted() {
    let (reset, lines, sent, run_state) =
        reset_logged("opi_debug_run", json!({"halt": true})).await;
    assert!(!reset.is_error(), "{}", reset.0);
    assert_eq!(count(&lines, "reset_halt"), 1, "{lines:?}");
    assert_eq!(count(&sent, "debug.reset_halt"), 1, "{sent:?}");
    assert_eq!(count(&sent, "debug.reset"), 0, "{sent:?}");
    assert_eq!(run_state, "halted");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reset_without_halt_is_a_plain_reset_and_the_core_runs() {
    let (reset, lines, sent, run_state) = reset_logged("opi_debug_halt", json!({})).await;
    assert!(!reset.is_error(), "{}", reset.0);
    assert_eq!(count(&sent, "debug.reset"), 1, "{sent:?}");
    assert_eq!(count(&sent, "debug.reset_halt"), 0, "{sent:?}");
    assert_eq!(count(&lines, "reset"), 1, "{lines:?}");
    assert_eq!(count(&lines, "reset_halt"), 0, "{lines:?}");
    assert_eq!(run_state, "running");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reset_halt_timeout_reaches_the_worker_and_its_absence_gives_the_hubs_default() {
    let (reset, lines, _, _) =
        reset_logged("opi_debug_run", json!({"halt": true, "timeout_ms": 200})).await;
    assert!(!reset.is_error(), "{}", reset.0);
    assert_eq!(
        timeout_lines(&lines, "reset_halt"),
        ["reset_halt 200"],
        "{lines:?}"
    );

    let (reset, lines, _, _) = reset_logged("opi_debug_run", json!({"halt": true})).await;
    assert!(!reset.is_error(), "{}", reset.0);
    let default = format!("reset_halt {DEFAULT_HALT_TIMEOUT_MS}");
    assert_eq!(timeout_lines(&lines, "reset_halt"), [&default], "{lines:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reset_timeout_without_halt_is_named_and_never_sent() {
    let (reset, lines, sent, _) = reset_logged("opi_debug_run", json!({"timeout_ms": 200})).await;
    assert!(reset.is_error(), "{}", reset.0);
    assert_eq!(reset.json()["argument"], "timeout_ms", "{}", reset.0);
    assert_eq!(count(&lines, "reset"), 0, "{lines:?}");
    assert_eq!(count(&lines, "reset_halt"), 0, "{lines:?}");
    assert_eq!(sent, Vec::<String>::new(), "sent after the mark");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_with_step_sends_debug_step_and_the_core_stays_halted() {
    let (stepped, _, sent, status) = control_logged(
        Some("opi_debug_halt"),
        "opi_debug_run",
        json!({"step": true}),
    )
    .await;
    assert!(!stepped.is_error(), "{}", stepped.0);
    assert_eq!(count(&sent, "debug.step"), 1, "{sent:?}");
    assert_eq!(count(&sent, "debug.run"), 0, "{sent:?}");
    assert_eq!(status["run_state"], "halted", "{status}");
    assert_eq!(status["stop_reason"], "step", "{status}");
}

/// Worker log lines for command at address
fn logged_at(log: &Path, command: &str, address: u64) -> usize {
    let prefix = format!("{command} {address} ");
    log_lines(log)
        .iter()
        .filter(|line| line.starts_with(&prefix))
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hex_and_a_number_address_reach_the_same_word() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("commands.log");
    let hub = logging_hub(&log).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({})).await;
    for address in [json!("0x20000100"), json!(WORD)] {
        mcp.ok(
            "opi_memory_read",
            json!({"session_id": session, "address": address, "length": 4}),
        )
        .await;
    }
    assert_eq!(
        logged_at(&log, "read_memory", WORD),
        2,
        "{:?}",
        log_lines(&log)
    );
    mcp.ok(
        "opi_memory_write",
        json!({"session_id": session, "address": "0X20000100", "data": "a1b2c3d4"}),
    )
    .await;
    assert_eq!(
        logged_at(&log, "write_memory", WORD),
        1,
        "{:?}",
        log_lines(&log)
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_address_is_named_and_never_sent() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("commands.log");
    let hub = logging_hub(&log).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({})).await;
    let too_long = format!("0x{}", "1".repeat(17));
    for bad in [
        json!("20000100"),
        json!("0x"),
        json!("0xg1"),
        json!(too_long),
        json!(-1),
        json!(1.5),
    ] {
        for (tool, arguments) in [
            (
                "opi_memory_read",
                json!({"session_id": session, "address": bad, "length": 4}),
            ),
            (
                "opi_memory_write",
                json!({"session_id": session, "address": bad, "data": "00"}),
            ),
        ] {
            let result = mcp.call(tool, arguments).await;
            assert!(result.is_error(), "{tool} {bad}: {}", result.0);
            assert_eq!(
                result.json()["argument"],
                "address",
                "{tool} {bad}: {}",
                result.0
            );
            assert!(
                result.text().contains(ADDRESS_SHAPES),
                "{tool} {bad}: {}",
                result.0
            );
        }
    }
    let image = raw_image(dir.path());
    let flash = mcp
        .call(
            "opi_flash_program",
            merged(
                flash_on(json!(session), &image, None),
                &json!({"base_address": "08000000"}),
            ),
        )
        .await;
    assert!(flash.is_error(), "{}", flash.0);
    assert_eq!(flash.json()["argument"], "base_address", "{}", flash.0);
    assert!(flash.text().contains(ADDRESS_SHAPES), "{}", flash.0);
    let sent = log_lines(&log);
    assert!(
        !sent.iter().any(|line| line.starts_with("read_memory")
            || line.starts_with("write_memory")
            || line.starts_with("flash_program")),
        "{sent:?}"
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_schema_states_the_address_shapes_and_the_wait_bounds() {
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let tools = mcp.tools().await;
    let schema = |name: &str| tool_named(&tools, name)["inputSchema"].clone();
    let shapes = json!([
        {"type": "integer", "minimum": 0},
        {"type": "string", "pattern": "^0[xX][0-9a-fA-F]{1,16}$"},
    ]);
    for tool in [
        "opi_memory_read",
        "opi_memory_write",
        "opi_breakpoint_set",
        "opi_breakpoint_clear",
    ] {
        let input = schema(tool);
        assert_eq!(
            input["properties"]["address"]["anyOf"], shapes,
            "{tool}: {input}"
        );
        assert!(input.get("$defs").is_none(), "{tool}: {input}");
    }
    let flash = schema("opi_flash_program");
    assert_eq!(
        flash["properties"]["base_address"]["anyOf"],
        json!([{"anyOf": shapes}, {"type": "null"}]),
        "{flash}"
    );
    assert!(flash.get("$defs").is_none(), "{flash}");
    let wait = schema("opi_debug_wait_halt");
    let timeout = &wait["properties"]["timeout_ms"];
    assert_eq!(timeout["minimum"], 1, "{wait}");
    assert_eq!(timeout["maximum"], 60_000, "{wait}");
    assert_eq!(wait["required"], json!(["timeout_ms"]), "{wait}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn breakpoints_are_set_and_cleared_by_hex_or_number() {
    let hub = hub(&["pinned-breakpoints"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({})).await;
    let set = mcp
        .ok(
            "opi_breakpoint_set",
            json!({"session_id": session, "address": "0x08000100"}),
        )
        .await;
    assert_eq!(set["ok"], true, "{set}");
    let clear = json!({"session_id": session, "address": BP});
    let cleared = mcp.ok("opi_breakpoint_clear", clear.clone()).await;
    assert_eq!(cleared["ok"], true, "{cleared}");

    let again = mcp.call("opi_breakpoint_clear", clear).await;
    assert!(again.is_error(), "{}", again.0);
    assert_eq!(
        again.json()["data"]["code"],
        "breakpoint_not_set",
        "{}",
        again.0
    );
    assert_eq!(again.json()["action"], "fix_request", "{}", again.0);
    assert_eq!(
        again.json()["next_step"],
        "this session has no breakpoint at that address, so nothing was cleared; \
         opi_breakpoint_set makes one",
        "{}",
        again.0
    );

    for unit in 0..4 {
        let address = format!("0x{:08x}", FLASH + 4 * unit);
        mcp.ok(
            "opi_breakpoint_set",
            json!({"session_id": session, "address": address}),
        )
        .await;
    }
    let fifth = mcp
        .call(
            "opi_breakpoint_set",
            json!({"session_id": session, "address": "0x08000010"}),
        )
        .await;
    assert!(fifth.is_error(), "{}", fifth.0);
    let refusal = fifth.json();
    assert_eq!(
        refusal["data"]["code"], "breakpoint_units_exhausted",
        "{refusal}"
    );
    assert!(mcp.close().await.success());
}

/// Wait for halt, result and time taken
async fn wait(mcp: &mut Mcp, session: &str, timeout_ms: u64) -> (Value, Duration) {
    let start = Instant::now();
    let waited = mcp
        .ok(
            "opi_debug_wait_halt",
            json!({"session_id": session, "timeout_ms": timeout_ms}),
        )
        .await;
    (waited, start.elapsed())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_ends_at_a_breakpoint_halt() {
    let hub = hub(&["success", "--self-halt", "breakpoint"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({})).await;
    mcp.ok("opi_debug_run", json!({"session_id": session}))
        .await;
    let (waited, took) = wait(&mut mcp, &session, LONG_WAIT_MS).await;
    assert_eq!(waited["halted"], true, "{waited}");
    assert_eq!(waited["status"]["run_state"], "halted", "{waited}");
    assert_eq!(waited["status"]["stop_reason"], "breakpoint", "{waited}");
    assert!(took < HALT_BOUND, "{took:?}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_sees_a_halt_made_while_it_waits() {
    let hub = hub(&["success"]).await;
    let frames = common::Frames::to(&hub).await;
    let mut mcp = Mcp::at(&frames.url());
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({})).await;
    mcp.ok("opi_debug_run", json!({"session_id": session}))
        .await;
    let mark = frames.mark();
    let waiting = mcp
        .send_call(
            "opi_debug_wait_halt",
            json!({"session_id": session, "timeout_ms": LONG_WAIT_MS}),
        )
        .await;
    // The wait has asked for the status of the running core
    common::until_statuses(&frames, mark, 1).await;
    let start = Instant::now();
    tokio::time::sleep(HALT_AFTER).await;
    let halt = mcp
        .send_call("opi_debug_halt", json!({"session_id": session}))
        .await;
    let halted = mcp.call_answer(halt, "opi_debug_halt").await;
    assert!(!halted.is_error(), "{}", halted.0);
    let waited = mcp.call_answer(waiting, "opi_debug_wait_halt").await;
    let took = start.elapsed();
    assert!(!waited.is_error(), "{}", waited.0);
    assert_eq!(waited.json()["halted"], true, "{}", waited.0);
    assert_eq!(
        waited.json()["status"]["run_state"],
        "halted",
        "{}",
        waited.0
    );
    assert!(took >= HALT_AFTER, "{took:?}");
    assert!(took < HALT_AFTER + HALT_BOUND, "{took:?}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lock_up_ends_the_wait() {
    let hub = hub(&["success", "--lock-up"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({"under_reset": true})).await;
    mcp.ok("opi_debug_run", json!({"session_id": session}))
        .await;
    let (waited, took) = wait(&mut mcp, &session, LONG_WAIT_MS).await;
    assert_eq!(waited["halted"], false, "{waited}");
    assert_eq!(waited["status"]["run_state"], "locked_up", "{waited}");
    assert!(took < HALT_BOUND, "{took:?}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_times_out_with_halted_false() {
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({})).await;
    mcp.ok("opi_debug_run", json!({"session_id": session}))
        .await;
    let timeout = u64::try_from(HALT_AFTER.as_millis()).unwrap();
    let (waited, took) = wait(&mut mcp, &session, timeout).await;
    assert_eq!(waited["halted"], false, "{waited}");
    assert_eq!(waited["status"]["run_state"], "running", "{waited}");
    assert!(took >= HALT_AFTER, "{took:?}");
    assert!(took < HALT_AFTER * 2, "{took:?}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_timeout_is_named() {
    let hub = hub(&["success", "--self-halt", "breakpoint"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({})).await;
    for arguments in [
        json!({"session_id": session}),
        json!({"session_id": session, "timeout_ms": 0}),
        json!({"session_id": session, "timeout_ms": 60_001}),
    ] {
        let result = mcp.call("opi_debug_wait_halt", arguments.clone()).await;
        assert!(result.is_error(), "{arguments}: {}", result.0);
        assert_eq!(
            result.json()["argument"],
            "timeout_ms",
            "{arguments}: {}",
            result.0
        );
    }
    for timeout in [1, 60_000] {
        let (waited, _) = wait(&mut mcp, &session, timeout).await;
        assert_eq!(waited["halted"], true, "{timeout}: {waited}");
    }
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn memory_comes_back_as_hex_address_bytes_and_words() {
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({})).await;
    mcp.ok(
        "opi_memory_write",
        json!({"session_id": session, "address": "0x20000100", "data": "a1b2c3d4e5f6"}),
    )
    .await;
    let read = |length: u64, width: Option<u64>| {
        let mut arguments =
            json!({"session_id": session, "address": "0x20000100", "length": length});
        if let Some(width) = width {
            arguments["width"] = json!(width);
        }
        arguments
    };
    let block = mcp.ok("opi_memory_read", read(4, None)).await;
    assert_eq!(block["address"], "0x20000100", "{block}");
    assert_eq!(block["data"], "a1b2c3d4", "{block}");
    assert_eq!(block["words"], json!(["0xd4c3b2a1"]), "{block}");
    let halves = mcp.ok("opi_memory_read", read(4, Some(16))).await;
    assert_eq!(halves["words"], json!(["0xb2a1", "0xd4c3"]), "{halves}");
    let bytes = mcp.ok("opi_memory_read", read(4, Some(8))).await;
    assert_eq!(
        bytes["words"],
        json!(["0xa1", "0xb2", "0xc3", "0xd4"]),
        "{bytes}"
    );
    let odd = mcp.ok("opi_memory_read", read(6, None)).await;
    assert_eq!(
        odd["words"],
        json!(["0xa1", "0xb2", "0xc3", "0xd4", "0xe5", "0xf6"]),
        "{odd}"
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_register_value_comes_back_as_eight_hex_digits() {
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({})).await;
    let register = mcp
        .ok(
            "opi_register_read",
            json!({"session_id": session, "name": "pc"}),
        )
        .await;
    let value = register["value"]
        .as_str()
        .unwrap_or_else(|| panic!("value is not a string: {register}"));
    let digits = value
        .strip_prefix("0x")
        .unwrap_or_else(|| panic!("no 0x: {register}"));
    assert_eq!(digits.len(), 8, "{register}");
    assert!(
        digits
            .bytes()
            .all(|digit| matches!(digit, b'0'..=b'9' | b'a'..=b'f')),
        "{register}"
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flashed_raw_image_gives_its_base_as_hex() {
    let hub = hub(&["success"]).await;
    let dir = tempfile::tempdir().unwrap();
    let mut mcp = Mcp::reading(&url(&hub), &[dir.path()]);
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({"transport": "jtag"})).await;
    let image = raw_image(dir.path());
    let flashed = mcp
        .ok(
            "opi_flash_program",
            merged(
                flash_on(json!(session), &image, None),
                &json!({"base_address": format!("{FLASH:#010x}")}),
            ),
        )
        .await;
    assert_eq!(flashed["affected_address"], "0x08000000", "{flashed}");
    assert!(mcp.close().await.success());
}

/// Hold of the relay self-check
const HOLD_CHECK: Duration = Duration::from_millis(1500);
/// A frame the relay does not hold passes within this
const PASS_BOUND: Duration = Duration::from_millis(200);
/// A call that waits behind no held reply answers within this
const FREE_BOUND: Duration = Duration::from_secs(1);

/// Memory read on session, returns how long it took
async fn timed_read(mcp: &mut Mcp, session: &str) -> Duration {
    let start = Instant::now();
    let read = mcp
        .call(
            "opi_memory_read",
            json!({"session_id": session, "address": RAM, "length": 4}),
        )
        .await;
    assert!(!read.is_error(), "{}", read.0);
    start.elapsed()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_frame_hold_holds_only_its_method_on_its_session() {
    let hub = hub(&TWO_PROBES).await;
    let frames = Frames::to(&hub).await;
    let opener = client(&frames.url(), "check").await;
    let (first, _) = opener
        .attach("scripted-probe-0", Some(TARGET), None, false, None)
        .await
        .unwrap();
    let (second, _) = opener
        .attach("scripted-probe-1", Some(TARGET), None, false, None)
        .await
        .unwrap();
    frames.hold("session.status", &id(first.id()), HOLD_CHECK);
    let mark = frames.mark();
    let start = Instant::now();
    let held = async {
        first.status().await.unwrap();
        start.elapsed()
    };
    let others = async {
        frames.until_sent(mark, "session.status").await;
        let started = Instant::now();
        second.status().await.unwrap();
        let other_session = started.elapsed();
        let started = Instant::now();
        first.read_memory(RAM, 4, None).await.unwrap();
        (other_session, started.elapsed())
    };
    let (held, (other_session, other_method)) = tokio::join!(held, others);
    assert!(other_session < PASS_BOUND, "{other_session:?}");
    assert!(other_method < PASS_BOUND, "{other_method:?}");
    assert!(held >= HOLD_CHECK, "{held:?}");
    opener.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_whose_first_status_is_held_ends_at_its_read_end_with_the_timeout_error() {
    let (_hub, frames, mut mcp) = held_bench(&["success"]).await;
    let session = attached(&mut mcp, json!({})).await;
    mcp.ok("opi_debug_run", json!({"session_id": session}))
        .await;
    frames.hold("session.status", &session, HOLD_ALWAYS);
    let start = Instant::now();
    let waited = mcp
        .call(
            "opi_debug_wait_halt",
            json!({"session_id": session, "timeout_ms": READ_WAIT_MS}),
        )
        .await;
    let took = start.elapsed();
    assert!(took < READ_END_BOUND, "{took:?}{}", frames.times(start));
    assert!(waited.is_error(), "{}", waited.0);
    assert_eq!(waited.json()["timeout_ms"], READ_WAIT_MS, "{}", waited.0);
    assert!(
        waited.json()["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty()),
        "{}",
        waited.0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_whose_later_status_is_held_returns_the_status_it_has() {
    let (_hub, frames, mut mcp) = held_bench(&["success"]).await;
    let session = attached(&mut mcp, json!({})).await;
    mcp.ok("opi_debug_run", json!({"session_id": session}))
        .await;
    frames.hold_after("session.status", &session, 1, HOLD_ALWAYS);
    let start = Instant::now();
    let (waited, _) = wait(&mut mcp, &session, READ_WAIT_MS).await;
    let took = start.elapsed();
    assert!(took < READ_END_BOUND, "{took:?}{}", frames.times(start));
    assert_eq!(waited["halted"], false, "{waited}");
    assert_eq!(waited["status"]["run_state"], "running", "{waited}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_status_keeps_no_other_session_waiting() {
    let (_hub, frames, mut mcp) = held_bench(&TWO_PROBES).await;
    let first = attached(&mut mcp, json!({"probe": "scripted-probe-0"})).await;
    let second = attached(&mut mcp, json!({"probe": "scripted-probe-1"})).await;
    mcp.ok("opi_debug_run", json!({"session_id": first})).await;
    frames.hold("session.status", &first, HOLD_LONG);
    let held_at = Instant::now();
    let waited = mcp
        .call(
            "opi_debug_wait_halt",
            json!({"session_id": first, "timeout_ms": READ_WAIT_MS}),
        )
        .await;
    assert!(waited.is_error(), "{}", waited.0);
    // The dropped status is still held at the relay
    let during = timed_read(&mut mcp, &second).await;
    assert!(held_at.elapsed() < HOLD_LONG, "{:?}", held_at.elapsed());
    assert!(during < FREE_BOUND, "{during:?}");
    tokio::time::sleep_until((held_at + HOLD_LONG + PASS_BOUND).into()).await;
    frames.release();
    mcp.ok("opi_debug_halt", json!({"session_id": first})).await;
    let (waited, took) = wait(&mut mcp, &first, READ_WAIT_MS).await;
    assert_eq!(waited["halted"], true, "{waited}");
    assert!(took < FREE_BOUND, "{took:?}");
    let after = timed_read(&mut mcp, &second).await;
    assert!(after < FREE_BOUND, "{after:?}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recovering_session_keeps_the_wait_waiting() {
    // The replacement worker finds the first attach in the log and blocks
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("commands.log");
    let hub = hub_with_restarts(
        &[
            "crash-on-read-reattach-block",
            "--command-log",
            log.to_str().unwrap(),
        ],
        1,
    )
    .await;
    // Read from a second client loses the worker so MCP only observes
    let opener = client(&url(&hub), "opener").await;
    let (session, _) = opener
        .attach(PROBE, Some(TARGET), None, false, None)
        .await
        .unwrap();
    let session_id = id(session.id());
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let timeout = Duration::from_millis(RECOVERING_WAIT_MS);
    let observed = async {
        until_recovering(&mut mcp, session.id()).await;
        wait(&mut mcp, &session_id, RECOVERING_WAIT_MS).await
    };
    let (waited, took) = tokio::select! {
        observed = observed => observed,
        read = session.read_memory(RAM, 4, None) => panic!("read answered in recovery: {read:?}"),
    };
    assert_eq!(waited["halted"], false, "{waited}");
    assert_eq!(waited["status"]["run_state"], "recovering", "{waited}");
    assert!(took >= timeout && took < timeout + HALT_BOUND, "{took:?}");
    assert!(mcp.close().await.success());
    opener.close().await;
    hub.shutdown().await;
}

/// Wait timeout of the recovering test
const RECOVERING_WAIT_MS: u64 = 500;

/// Without uptime, which moves between two reads
fn without_uptime(mut status: Value) -> Value {
    status.as_object_mut().unwrap().remove("uptime_ms");
    status
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_status_probe_list_and_session_list_answer_short_and_whole_on_request() {
    let hub = hub(&["success"]).await;
    let url = url(&hub);
    let mut mcp = Mcp::at(&url);
    mcp.initialize().await;
    attached(&mut mcp, json!({})).await;

    let short = mcp.ok("opi_hub_status", json!({})).await;
    assert_eq!(short, short_hub(&reference_read::<HubStatus>(&url).await));
    let whole = mcp.ok("opi_hub_status", json!({"detail": true})).await;
    assert_eq!(
        without_uptime(whole),
        without_uptime(reference_read::<HubStatus>(&url).await)
    );

    let short = mcp.ok("opi_probe_list", json!({})).await;
    assert_eq!(
        short,
        short_probes(&reference_read::<ProbeList>(&url).await)
    );
    let whole = mcp.ok("opi_probe_list", json!({"detail": true})).await;
    assert_eq!(whole, reference_read::<ProbeList>(&url).await);

    let short = mcp.ok("opi_session_list", json!({})).await;
    assert_eq!(
        short,
        short_sessions(&reference_read::<SessionList>(&url).await)
    );
    let whole = mcp.ok("opi_session_list", json!({"detail": true})).await;
    assert_eq!(whole, reference_read::<SessionList>(&url).await);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_attach_answers_the_short_status_and_the_whole_result_on_request() {
    let hub = hub(&TWO_PROBES).await;
    let url = url(&hub);
    let mut mcp = Mcp::at(&url);
    mcp.initialize().await;
    let (short, whole) = short_and_whole_attach(&mut mcp).await;

    let reference = session_status_of(&url, attached_id(&short)).await;
    assert_eq!(short, json!({"status": short_session(&reference)}));
    assert!(whole["operation_id"].is_u64(), "{whole}");
    let reference = session_status_of(&url, attached_id(&whole)).await;
    assert_eq!(whole["status"], reference);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_answers_the_short_status_and_the_whole_status_on_request() {
    let hub = hub(&["success", "--self-halt", "breakpoint"]).await;
    let url = url(&hub);
    let mut mcp = Mcp::at(&url);
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({})).await;
    mcp.ok("opi_debug_run", json!({"session_id": session}))
        .await;

    let (short, _) = wait(&mut mcp, &session, LONG_WAIT_MS).await;
    assert_eq!(short["halted"], true, "{short}");
    let reference = session_status_of(&url, &session).await;
    assert_eq!(short["status"], short_session(&reference));
    let whole = mcp
        .ok(
            "opi_debug_wait_halt",
            json!({"session_id": session, "timeout_ms": LONG_WAIT_MS, "detail": true}),
        )
        .await;
    assert_eq!(whole["halted"], true, "{whole}");
    assert_eq!(whole["status"], session_status_of(&url, &session).await);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn short_answers_are_smaller_than_whole_ones() {
    let hub = hub(&TWO_PROBES).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let (short, whole) = short_and_whole_attach(&mut mcp).await;
    let (short_attach, whole_attach) = (short.to_string().len(), whole.to_string().len());
    let short_list = mcp.call("opi_session_list", json!({})).await.text().len();
    let whole_list = mcp
        .call("opi_session_list", json!({"detail": true}))
        .await
        .text()
        .len();
    eprintln!("opi_session_attach bytes: short {short_attach}, whole {whole_attach}");
    eprintln!("opi_session_list bytes (2 sessions): short {short_list}, whole {whole_list}");
    assert!(short_attach < whole_attach, "{short} {whole}");
    assert!(short_list < whole_list);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_session_list_in_the_pick_is_cut_at_the_read_end() {
    common::pick_cut_at_the_read_end("opi_debug_wait_halt").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_pick_sends_nothing_after_it() {
    common::pick_cancel_sends_nothing("opi_debug_wait_halt").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_status_read_of_a_reset_resets_nothing() {
    let mut rig = common::rtt_rig(&["rtt"]).await;
    let session = rig.session.clone();
    rig.frames.gate_once("session.status", &session);
    let call = json!({"session_id": session});
    let waiting =
        common::cancel_in_the_hold(&mut rig, "opi_debug_reset", call, "session.status").await;
    common::next_read_on_time_and_no_answer(&mut rig, "opi_debug_reset", waiting, Instant::now())
        .await;
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_connect_of_an_attach_sends_nothing() {
    common::connect_cancel_sends_nothing(
        "opi_session_attach",
        json!({"probe": PROBE, "target": TARGET}),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_connect_of_an_acquire_sends_nothing() {
    common::connect_cancel_sends_nothing("opi_session_acquire", json!({})).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_connect_of_a_detach_sends_nothing() {
    common::connect_cancel_sends_nothing("opi_session_detach", json!({})).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_connect_of_a_halt_sends_nothing() {
    common::connect_cancel_sends_nothing("opi_debug_halt", json!({})).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_connect_of_a_run_sends_nothing() {
    common::connect_cancel_sends_nothing("opi_debug_run", json!({})).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_connect_of_a_breakpoint_set_sends_nothing() {
    common::connect_cancel_sends_nothing("opi_breakpoint_set", json!({"address": FLASH})).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_connect_of_a_breakpoint_clear_sends_nothing() {
    common::connect_cancel_sends_nothing("opi_breakpoint_clear", json!({"address": FLASH})).await;
}
