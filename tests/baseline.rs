//! Contract baseline of opi-mcp
//!
//! Result shape of each tool's success, from real calls

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use common::{
    ANSWER_BOUND, ANSWER_BYTES, AT_LEAST, AT_LEAST_DATA, BP, ElfBench, FILLER, Frames, HALTED,
    HANDLER, HELD_READ_MS, HITS, IDLE_MS, LONG_WAIT_MS, MAIN_AT, Mcp, NEVER, NOWHERE, PC, RAM,
    SECOND_REGION_BASE, SHORT_WAIT_MS, TARGET, TICKS, TOOLS, TWO_PROBES, WORD, attached,
    attached_id, drained, elf_bench, flash_on, golden, held_bench, hub, merged, raw_image, rtt_rig,
    rtt_rig_reading, scenario_chip, session_with_pc, shape, short_and_whole_attach, url,
    user_file_hub, write_on,
};
use serde_json::{Value, json};
use tokio::time::Instant;

/// Result golden beside the tools golden
const RESULTS_GOLDEN: &str = "tests/golden/results.json";

/// Success results of every tool, by name
#[derive(Default)]
struct Results(BTreeMap<String, Recorded>);

#[derive(Default)]
struct Recorded {
    cases: Vec<String>,
    results: Vec<Value>,
    /// Events of `opi_events_read`, by method
    events: BTreeMap<String, Vec<Value>>,
}

impl Results {
    /// Record one success result of a tool
    fn record(&mut self, tool: &str, case: &str, mut result: Value) {
        let recorded = self.0.entry(tool.to_owned()).or_default();
        recorded.cases.push(case.to_owned());
        if tool == "opi_events_read" {
            let events = result["events"]
                .as_array_mut()
                .unwrap_or_else(|| panic!("{tool} ({case}) has no events"));
            for event in events.drain(..) {
                let method = event["method"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{tool} ({case}): event with no method: {event}"))
                    .to_owned();
                recorded.events.entry(method).or_default().push(event);
            }
        }
        recorded.results.push(result);
    }

    /// Golden text, one entry per tool
    fn text(&self) -> String {
        let mut tools = serde_json::Map::new();
        for (tool, recorded) in &self.0 {
            let mut entry = json!({
                "cases": recorded.cases,
                "result": shape(&recorded.results),
            });
            if !recorded.events.is_empty() {
                let events: serde_json::Map<String, Value> = recorded
                    .events
                    .iter()
                    .map(|(method, events)| (method.clone(), shape(events)))
                    .collect();
                entry["events"] = Value::Object(events);
            }
            tools.insert(tool.clone(), entry);
        }
        format!("{}\n", serde_json::to_string_pretty(&tools).unwrap())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_tool_result_matches_the_golden() {
    let mut results = Results::default();
    two_probes(&mut results).await;
    unverified(&mut results).await;
    outside_boot_flash(&mut results).await;
    breakpoints(&mut results).await;
    run_until_met(&mut results).await;
    locked_up(&mut results).await;
    run_to_main(&mut results).await;
    halted_at_pc(&mut results).await;
    stop_info_at(&mut results, "alias", u64::from(HANDLER) + 3).await;
    stop_info_at(&mut results, "no symbol", NOWHERE).await;
    rtt(&mut results).await;
    semihosting(&mut results).await;
    flood(&mut results).await;
    stop_first(&mut results).await;
    golden(RESULTS_GOLDEN, &results.text());
}

#[test]
fn the_results_golden_has_one_entry_per_tool() {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(RESULTS_GOLDEN))
        .unwrap();
    let entries: Value = serde_json::from_str(&text).unwrap();
    let names: BTreeSet<&str> = entries
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(names, BTreeSet::from(TOOLS));
}

/// Two probes and an image folder: lists, attach, memory, flash, control,
/// events and detach on a verified target
async fn two_probes(results: &mut Results) {
    let hub = hub(&TWO_PROBES).await;
    let dir = tempfile::tempdir().unwrap();
    let mut mcp = Mcp::reading(&url(&hub), &[dir.path()]);
    mcp.initialize().await;
    let (short, whole) = short_and_whole_attach(&mut mcp).await;
    let session = attached_id(&short).to_owned();
    results.record("opi_session_attach", "short", short);
    results.record("opi_session_attach", "detail", whole);
    for tool in ["opi_hub_status", "opi_probe_list", "opi_session_list"] {
        results.record(tool, "short", mcp.ok(tool, json!({})).await);
        let whole = mcp.ok(tool, json!({"detail": true})).await;
        results.record(tool, "detail", whole);
    }
    let found = mcp
        .ok("opi_target_list", json!({"query": TARGET.to_lowercase()}))
        .await;
    results.record("opi_target_list", "match", found);
    let paged = mcp.ok("opi_target_list", json!({"limit": 1})).await;
    assert!(paged["next_offset"].is_u64(), "{paged}");
    results.record("opi_target_list", "past the page", paged);
    let register = json!({"session_id": session, "name": "pc"});
    results.record(
        "opi_register_read",
        "pc",
        mcp.ok("opi_register_read", register).await,
    );

    let written = mcp
        .ok("opi_memory_write", write_on(json!(session), None))
        .await;
    let operation = written["operation_id"].clone();
    results.record("opi_memory_write", "verified", written);
    let mut feed = mcp.ok("opi_events_read", json!({})).await;
    // Events landing after the write's answer
    let written_result = |event: &Value| {
        event["params"]["phase"] == "result"
            && event["params"]["operation"]["operation_id"] == operation
    };
    if !feed["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(written_result)
    {
        let (later, _) = mcp.events_until(written_result).await;
        feed["events"].as_array_mut().unwrap().extend(later);
    }
    results.record("opi_events_read", "attach and write", feed);

    let words = json!({"session_id": session, "address": RAM, "length": 4, "width": 32});
    results.record(
        "opi_memory_read",
        "words",
        mcp.ok("opi_memory_read", words).await,
    );
    // No width: a length off the word size reads bytes
    let tail = json!({"session_id": session, "address": RAM, "length": 5});
    results.record(
        "opi_memory_read",
        "tail byte",
        mcp.ok("opi_memory_read", tail).await,
    );

    let image = raw_image(dir.path());
    let flashed = mcp
        .ok("opi_flash_program", flash_on(json!(session), &image, None))
        .await;
    assert!(flashed.get("warnings").is_none(), "{flashed}");
    results.record("opi_flash_program", "raw", flashed);
    let compared = mcp
        .ok("opi_flash_verify", flash_on(json!(session), &image, None))
        .await;
    results.record("opi_flash_verify", "raw", compared);
    let erase_first = merged(
        flash_on(json!(session), &image, None),
        &json!({"erase": true}),
    );
    let erased = mcp.ok("opi_flash_program", erase_first).await;
    results.record("opi_flash_program", "erased", erased);
    control_and_detach(results, &mut mcp, &session).await;
    assert!(mcp.close().await.success());
}

/// Reset, halt, step, run and detach of the session above
async fn control_and_detach(results: &mut Results, mcp: &mut Mcp, session: &str) {
    let on = json!({"session_id": session});
    let halted = merged(on.clone(), &json!({"halt": true}));
    let reset = mcp.ok("opi_debug_reset", halted).await;
    results.record("opi_debug_reset", "halted", reset);
    results.record(
        "opi_debug_reset",
        "verified",
        mcp.ok("opi_debug_reset", on.clone()).await,
    );
    results.record(
        "opi_debug_halt",
        "one",
        mcp.ok("opi_debug_halt", on.clone()).await,
    );
    // Step on halted core
    let step = merged(on.clone(), &json!({"step": true}));
    results.record("opi_debug_run", "step", mcp.ok("opi_debug_run", step).await);
    results.record(
        "opi_debug_run",
        "one",
        mcp.ok("opi_debug_run", on.clone()).await,
    );
    let running = mcp.ok("opi_debug_stop_reason", on.clone()).await;
    results.record("opi_debug_stop_reason", "running", running);
    let wait = json!({"session_id": session, "timeout_ms": SHORT_WAIT_MS});
    let waited = mcp.ok("opi_debug_wait_halt", wait).await;
    assert_eq!(waited["halted"], false, "{waited}");
    results.record("opi_debug_wait_halt", "timeout", waited);
    results.record(
        "opi_session_detach",
        "one",
        mcp.ok("opi_session_detach", on).await,
    );
}

/// Write, flash and reset on a user target file target, so unverified
async fn unverified(results: &mut Results) {
    let (_hub_dir, _log, hub) = user_file_hub(&["success"], false).await;
    let dir = tempfile::tempdir().unwrap();
    let mut mcp = Mcp::reading(&url(&hub), &[dir.path()]);
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({"target": TARGET})).await;
    let written = mcp
        .ok("opi_memory_write", write_on(json!(session), None))
        .await;
    assert_eq!(
        written["board"]["identity_warning"], "identity_unverified",
        "{written}"
    );
    results.record("opi_memory_write", "unverified", written);
    let image = raw_image(dir.path());
    let flashed = mcp
        .ok("opi_flash_program", flash_on(json!(session), &image, None))
        .await;
    results.record("opi_flash_program", "unverified", flashed);
    let reset = mcp
        .ok("opi_debug_reset", json!({"session_id": session}))
        .await;
    results.record("opi_debug_reset", "unverified", reset);
    assert!(mcp.close().await.success());
}

/// A flash writing outside boot flash answers opi-hub's warnings
async fn outside_boot_flash(results: &mut Results) {
    let hub = hub(&["second-flash-region"]).await;
    let dir = tempfile::tempdir().unwrap();
    let mut mcp = Mcp::reading(&url(&hub), &[dir.path()]);
    mcp.initialize().await;
    let session = attached(&mut mcp, scenario_chip()).await;
    let mut arguments = flash_on(json!(session), &raw_image(dir.path()), None);
    arguments["base_address"] = json!(SECOND_REGION_BASE);
    let flashed = mcp.ok("opi_flash_program", arguments).await;
    assert!(flashed["warnings"].is_array(), "{flashed}");
    results.record("opi_flash_program", "outside boot flash", flashed);
    assert!(mcp.close().await.success());
}

/// Breakpoints, and run-until and run-to timing out running
async fn breakpoints(results: &mut Results) {
    let hub = hub(&["pinned-breakpoints"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({})).await;
    let at = json!({"session_id": session, "address": BP});
    for tool in ["opi_breakpoint_set", "opi_breakpoint_clear"] {
        results.record(tool, "one", mcp.ok(tool, at.clone()).await);
    }
    let on = json!({"session_id": session});
    mcp.ok("opi_debug_halt", on.clone()).await;
    let until = json!({
        "session_id": session,
        "address": BP,
        "until": {"address": WORD, "at_least": AT_LEAST},
        "timeout_ms": SHORT_WAIT_MS,
    });
    let ran = mcp.ok("opi_debug_run_until", until).await;
    assert_eq!(ran["halted"], false, "{ran}");
    results.record("opi_debug_run_until", "timeout", ran);
    mcp.ok("opi_debug_halt", on).await;
    let run_to = json!({"session_id": session, "address": MAIN_AT, "timeout_ms": SHORT_WAIT_MS});
    let ran = mcp.ok("opi_debug_run_to", run_to).await;
    assert_eq!(ran["reached"], false, "{ran}");
    results.record("opi_debug_run_to", "timeout", ran);
    assert!(mcp.close().await.success());
}

/// Run-until met: the word passes the bound while the loop runs
async fn run_until_met(results: &mut Results) {
    let hub = hub(&HITS).await;
    let frames = Frames::to(&hub).await;
    let mut mcp = Mcp::at(&frames.url());
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({})).await;
    // The word as memory holds it: little-endian bytes in hex
    let write = |value: u64| {
        let bytes = u32::try_from(value).unwrap().swap_bytes();
        json!({"session_id": session, "address": WORD, "data": format!("{bytes:08x}")})
    };
    mcp.ok("opi_memory_write", write(AT_LEAST - 1)).await;
    let until = json!({
        "session_id": session,
        "address": BP,
        "until": {"address": WORD, "at_least": AT_LEAST},
        "timeout_ms": LONG_WAIT_MS,
    });
    let mark = frames.mark();
    let id = mcp.send_call("opi_debug_run_until", until).await;
    // Target writes the word, no second call on the session
    common::word_moves_in_the_fine_phase(&frames, mark, &session, AT_LEAST_DATA).await;
    let ran = mcp.call_answer(id, "opi_debug_run_until").await;
    assert!(!ran.is_error(), "{}", ran.0);
    let ran = ran.json();
    assert_eq!(ran["met"], true, "{ran}");
    results.record("opi_debug_run_until", "met", ran);
    assert!(mcp.close().await.success());
}

/// Run-until with the whole status, from a locked-up core
async fn locked_up(results: &mut Results) {
    let (mut bench, session) = ElfBench::locked_up().await;
    let until = json!({
        "session_id": session,
        "address": BP,
        "until": {"address": WORD, "at_least": AT_LEAST},
        "timeout_ms": SHORT_WAIT_MS,
        "detail": true,
    });
    let ran = bench.mcp.ok("opi_debug_run_until", until).await;
    results.record("opi_debug_run_until", "detail", ran);
    assert!(bench.mcp.close().await.success());
}

/// Run-to reaching main, and the firmware's symbols
async fn run_to_main(results: &mut Results) {
    let (mut bench, session) = ElfBench::at_pc(&HITS, MAIN_AT).await;
    let run_to = json!({"session_id": session, "symbol": "main", "elf": bench.elf,
        "timeout_ms": SHORT_WAIT_MS});
    let ran = bench.mcp.ok("opi_debug_run_to", run_to).await;
    assert_eq!(ran["reached"], true, "{ran}");
    results.record("opi_debug_run_to", "reached", ran);
    let by_name = json!({"elf": bench.elf, "name": "main"});
    let symbols = bench.mcp.ok("opi_elf_symbols", by_name).await;
    results.record("opi_elf_symbols", "by name", symbols);
    let by_address = json!({"elf": bench.elf, "address": PC});
    let symbols = bench.mcp.ok("opi_elf_symbols", by_address).await;
    results.record("opi_elf_symbols", "by address", symbols);
    assert!(bench.mcp.close().await.success());
}

/// Acquire of a halted session, its stop info, then waits for halts
async fn halted_at_pc(results: &mut Results) {
    let mut bench = elf_bench(&HALTED).await;
    let session = session_with_pc(&url(&bench.hub), PC).await.to_string();
    let on = json!({"session_id": session});
    let acquired = bench.mcp.ok("opi_session_acquire", on.clone()).await;
    results.record("opi_session_acquire", "one", acquired);
    for (case, extra) in [
        ("elf", json!({"elf": bench.elf})),
        ("no elf", json!({})),
        ("registers", json!({"registers": true})),
    ] {
        let arguments = merged(on.clone(), &extra);
        let info = bench.mcp.ok("opi_debug_stop_reason", arguments).await;
        results.record("opi_debug_stop_reason", case, info);
    }
    let arguments = merged(on.clone(), &json!({"elf": bench.elf}));
    let stack = bench.mcp.ok("opi_debug_stack_trace", arguments).await;
    results.record("opi_debug_stack_trace", "elf", stack);
    for (case, extra) in [("halt", json!({})), ("detail", json!({"detail": true}))] {
        bench.mcp.ok("opi_debug_run", on.clone()).await;
        let wait = json!({"session_id": session, "timeout_ms": LONG_WAIT_MS});
        let waited = bench
            .mcp
            .ok("opi_debug_wait_halt", merged(wait, &extra))
            .await;
        assert_eq!(waited["halted"], true, "{waited}");
        results.record("opi_debug_wait_halt", case, waited);
    }
    assert!(bench.mcp.close().await.success());
}

/// Stop info with the firmware, halted at the pc
async fn stop_info_at(results: &mut Results, case: &str, pc: u64) {
    let (mut bench, session) = ElfBench::at_pc(&HALTED, pc).await;
    let arguments = json!({"session_id": session, "elf": bench.elf});
    let info = bench.mcp.ok("opi_debug_stop_reason", arguments).await;
    results.record("opi_debug_stop_reason", case, info);
    assert!(bench.mcp.close().await.success());
}

/// RTT reads with text and busy, then flash-and-run with idle and text
async fn rtt(results: &mut Results) {
    let dir = tempfile::tempdir().unwrap();
    let image = raw_image(dir.path());
    let mut rig = rtt_rig_reading(&["rtt"], &[dir.path()]).await;
    let session = rig.session.clone();
    results.record(
        "opi_rtt_read",
        "text",
        drained(&mut rig.mcp, &session).await,
    );
    let held = json!({"session_id": session, "timeout_ms": HELD_READ_MS});
    let mark = rig.frames.mark();
    let held = rig.mcp.send_call("opi_rtt_read", held).await;
    rig.frames.until_sent(mark, "rtt.read").await;
    let queued = json!({"session_id": session, "timeout_ms": SHORT_WAIT_MS});
    let queued = rig.mcp.send_call("opi_rtt_read", queued).await;
    let queued = rig.mcp.call_answer(queued, "opi_rtt_read").await;
    assert!(!queued.is_error(), "{}", queued.0);
    let queued = queued.json();
    assert_eq!(queued["busy"], true, "{queued}");
    results.record("opi_rtt_read", "busy", queued);
    let held = rig.mcp.call_answer(held, "opi_rtt_read").await;
    assert!(!held.is_error(), "{}", held.0);

    let flash = merged(
        flash_on(json!(session), &image, None),
        &json!({"timeout_ms": LONG_WAIT_MS}),
    );
    for (case, extra) in [
        ("idle_ms", json!({"idle_ms": IDLE_MS})),
        ("text", json!({"text": TICKS.lines().nth(1).unwrap()})),
    ] {
        let arguments = merged(flash.clone(), &extra);
        let ran = rig.mcp.ok("opi_flash_and_run", arguments).await;
        results.record("opi_flash_and_run", case, ran);
    }
    assert!(rig.mcp.close().await.success());
}

/// Semihosting text of the first stream, before the exit
async fn semihosting(results: &mut Results) {
    // This hub reads the core only when asked, so the exit stays unread
    let (_hub, _frames, mut mcp) = held_bench(&["semihosting-console"]).await;
    let session = attached(&mut mcp, json!({"semihosting": true})).await;
    let read = json!({"session_id": session, "timeout_ms": SHORT_WAIT_MS});
    let start = Instant::now();
    let text = loop {
        mcp.ok("opi_session_list", json!({})).await;
        let text = mcp.ok("opi_semihosting_read", read.clone()).await;
        if text["text"] != "" {
            break text;
        }
        assert!(start.elapsed() < ANSWER_BOUND, "{text}");
    };
    assert!(text.get("exit").is_none(), "{text}");
    results.record("opi_semihosting_read", "text", text);
    assert!(mcp.close().await.success());
}

/// Run-to-text on a flood: found and halted, then found running
async fn flood(results: &mut Results) {
    let mut rig = rtt_rig(&["rtt-flood"]).await;
    let search = json!({"session_id": rig.session, "text": FILLER, "timeout_ms": LONG_WAIT_MS});
    let halting = merged(search.clone(), &json!({"max_bytes": ANSWER_BYTES}));
    let found = rig.mcp.ok("opi_debug_run_to_text", halting).await;
    assert!(found["halt_ms"].is_u64(), "{found}");
    results.record("opi_debug_run_to_text", "found, halted", found);
    let running = merged(search, &json!({"halt": false}));
    let found = rig.mcp.ok("opi_debug_run_to_text", running).await;
    assert_eq!(found["found"], true, "{found}");
    results.record("opi_debug_run_to_text", "found, running", found);
    assert!(rig.mcp.close().await.success());
}

/// Run-to-text whose target stops at a breakpoint before the text
async fn stop_first(results: &mut Results) {
    let mut rig = rtt_rig(&["rtt-flood", "--self-halt", "breakpoint"]).await;
    let search = json!({"session_id": rig.session, "text": NEVER, "timeout_ms": LONG_WAIT_MS});
    let stopped = rig.mcp.ok("opi_debug_run_to_text", search).await;
    assert_eq!(stopped["found"], false, "{stopped}");
    results.record("opi_debug_run_to_text", "stop first", stopped);
    assert!(rig.mcp.close().await.success());
}
