//! Where the target stopped, in one call

mod common;

use std::path::Path;

use common::{
    ElfBench as Bench, HALTED, HANDLER, Mcp, NOWHERE, PC, RAM, REPLY_BUDGET, UNKNOWN, attached,
    call_until, client, commands, elf_bench as bench, elf_bench_with as bench_with, id,
    outside_elf, scripted_session, url,
};
use serde_json::{Value, json};

/// Halted bench session with pc written, controlled by the server
async fn halted_at(pc: u64) -> (Bench, String) {
    Bench::at_pc(&HALTED, pc).await
}

/// Not halted: no pc, no register read, next step of the state
fn assert_not_halted(stop: &Value, summary: &str, log: &Path) {
    assert_eq!(stop["halted"], false, "{stop}");
    assert_eq!(stop["summary"], summary, "{stop}");
    assert!(stop.get("pc").is_none(), "{stop}");
    assert_eq!(commands(log, "read_register"), 0);
    assert_eq!(commands(log, "list_registers"), 0);
}

/// Calls `opi_debug_stop_reason` until its summary starts with the prefix
async fn stop_until(mcp: &mut Mcp, session: &str, prefix: &str) -> Value {
    call_until(
        mcp,
        "opi_debug_stop_reason",
        json!({"session_id": session}),
        prefix,
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_breakpoint_stop_names_the_pc_and_function_in_one_call() {
    let (mut bench, session) = halted_at(PC).await;
    let result = bench
        .mcp
        .call(
            "opi_debug_stop_reason",
            json!({"session_id": session, "elf": bench.elf}),
        )
        .await;
    assert!(!result.is_error(), "{}", result.0);
    assert_eq!(
        result.json(),
        json!({
            "halted": true,
            "stop_reason": "breakpoint",
            "pc": "0x08000274",
            "function": "main",
            "offset": "0x00000014",
            "summary": "halted (breakpoint) at 0x08000274 in main+0x14",
        })
    );
    let text = result.text();
    assert!(text.len() < REPLY_BUDGET, "{} bytes: {text}", text.len());
    assert_eq!(commands(&bench.log, "read_register"), 1);
    assert_eq!(commands(&bench.log, "list_registers"), 0);
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_an_elf_there_is_no_function() {
    let (mut bench, session) = halted_at(PC).await;
    let stop = bench
        .mcp
        .ok("opi_debug_stop_reason", json!({"session_id": session}))
        .await;
    assert_eq!(
        stop,
        json!({
            "halted": true,
            "stop_reason": "breakpoint",
            "pc": "0x08000274",
            "summary": "halted (breakpoint) at 0x08000274",
        })
    );
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pc_in_no_symbol_gives_a_null_function() {
    let (mut bench, session) = halted_at(NOWHERE).await;
    let stop = bench
        .mcp
        .ok(
            "opi_debug_stop_reason",
            json!({"session_id": session, "elf": bench.elf}),
        )
        .await;
    assert_eq!(stop["function"], Value::Null, "{stop}");
    assert!(stop.get("offset").is_none(), "{stop}");
    assert_eq!(
        stop["summary"],
        "halted (breakpoint) at 0x09000000 in no function"
    );
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn registers_true_lists_every_core_register_by_name() {
    let (mut bench, session) = halted_at(PC).await;
    let stop = bench
        .mcp
        .ok(
            "opi_debug_stop_reason",
            json!({"session_id": session, "registers": true}),
        )
        .await;
    assert_eq!(
        stop["registers"],
        json!({"pc": "0x08000274", "sp": "0x00000000"}),
        "{stop}"
    );
    assert_eq!(stop["pc"], "0x08000274", "{stop}");
    assert_eq!(commands(&bench.log, "list_registers"), 1);
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_alias_range_names_the_first_function_and_lists_the_others() {
    let (mut bench, session) = halted_at(u64::from(HANDLER) + 3).await;
    let stop = bench
        .mcp
        .ok(
            "opi_debug_stop_reason",
            json!({"session_id": session, "elf": bench.elf}),
        )
        .await;
    assert_eq!(stop["function"], "BusFault_Handler", "{stop}");
    assert_eq!(
        stop["aliases"],
        json!(["Default_Handler", "HardFault_Handler"]),
        "{stop}"
    );
    assert_eq!(stop["offset"], "0x00000004", "{stop}");
    assert_eq!(
        stop["summary"],
        "halted (breakpoint) at 0x08000304 in BusFault_Handler+0x4"
    );
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_target_reads_no_register_and_says_how_to_halt() {
    let mut bench = bench(&["success"]).await;
    let session = attached(&mut bench.mcp, json!({})).await;
    let stop = bench
        .mcp
        .ok("opi_debug_stop_reason", json!({"session_id": session}))
        .await;
    assert_not_halted(
        &stop,
        "running: opi_debug_halt, then opi_debug_stop_reason; \
             or opi_debug_wait_halt if a breakpoint is set",
        &bench.log,
    );
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_locked_up_core_reads_no_register_and_says_halt_first() {
    let (mut bench, session) = Bench::locked_up().await;
    let stop = bench
        .mcp
        .ok(
            "opi_debug_stop_reason",
            json!({"session_id": session, "elf": bench.elf, "registers": true}),
        )
        .await;
    assert_not_halted(
        &stop,
        "locked up: opi_debug_halt, then opi_debug_stack_trace; \
         if it has no frames, opi_debug_stop_reason with registers true",
        &bench.log,
    );
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_detached_session_says_attach_again() {
    let (mut bench, opener, id) = Bench::detached().await;
    let stop = stop_until(&mut bench.mcp, &id, "detached").await;
    assert_not_halted(
        &stop,
        "detached (worker_start_failed): opi_session_attach",
        &bench.log,
    );
    opener.close().await;
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recovering_session_says_to_read_the_reason_shortly() {
    // The replacement worker finds the first attach in the log and blocks
    let mut bench = bench_with(&["crash-on-read-reattach-block"], 1).await;
    let opener = client(&url(&bench.hub), "opener").await;
    let session = scripted_session(&opener).await;
    let id = session.id().to_string();
    let observed = stop_until(&mut bench.mcp, &id, "recovering");
    let stop = tokio::select! {
        stop = observed => stop,
        read = session.read_memory(RAM, 4, None) => panic!("read answered in recovery: {read:?}"),
    };
    assert_not_halted(
        &stop,
        "recovering: opi_debug_stop_reason shortly",
        &bench.log,
    );
    assert!(bench.mcp.close().await.success());
    opener.close().await;
    bench.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_elf_outside_the_read_folders_fails_naming_elf_before_the_hub() {
    let (_allowed, _outside, elf, mut mcp) = outside_elf().await;
    let elf = elf.as_str();

    let stop = mcp
        .call(
            "opi_debug_stop_reason",
            json!({"session_id": id(UNKNOWN), "elf": elf}),
        )
        .await;
    assert!(stop.is_error(), "{}", stop.0);
    assert_eq!(stop.json()["argument"], "elf", "{}", stop.0);
    let symbols = mcp
        .call("opi_elf_symbols", json!({"elf": elf, "name": "main"}))
        .await;
    assert_eq!(stop.json(), symbols.json());
    assert!(!stop.text().contains("cannot connect"), "{}", stop.text());
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_session_fails_as_register_read_does() {
    let bench = bench(&["success"]).await;
    let mut mcp = bench.mcp;
    let unknown = id(UNKNOWN);
    let stop = mcp
        .call("opi_debug_stop_reason", json!({"session_id": unknown}))
        .await;
    let register = mcp
        .call(
            "opi_register_read",
            json!({"session_id": unknown, "name": "pc"}),
        )
        .await;
    assert!(stop.is_error(), "{}", stop.0);
    assert!(register.is_error(), "{}", register.0);
    assert_eq!(stop.json()["code"], register.json()["code"]);
    assert!(stop.json()["code"].is_i64(), "{}", stop.0);
    assert!(mcp.close().await.success());
}

/// Unknown session refusal: the same call again without it
fn assert_pick_a_session(stop: &Value) {
    assert_eq!(stop["reason"], "unknown_session", "{stop}");
    assert!(stop.get("note").is_none(), "{stop}");
    let next = stop["next_step"].as_str().unwrap_or_default();
    assert!(
        next.contains("call the same tool again without session_id"),
        "{stop}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gone_session_names_the_same_call_without_session_id_as_the_next_step() {
    let (mut bench, session) = halted_at(PC).await;
    let never = bench
        .mcp
        .call("opi_debug_stop_reason", json!({"session_id": id(UNKNOWN)}))
        .await;
    assert!(never.is_error(), "{}", never.0);
    assert_pick_a_session(&never.json());

    // opi-hub removes a detached session, so it no longer knows it
    bench
        .mcp
        .ok("opi_session_detach", json!({"session_id": session}))
        .await;
    let detached = bench
        .mcp
        .call("opi_debug_stop_reason", json!({"session_id": session}))
        .await;
    assert!(detached.is_error(), "{}", detached.0);
    assert_pick_a_session(&detached.json());
    assert!(bench.mcp.close().await.success());
}

/// Status answered, pc read held, cancel there sends no register list
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_pc_read_sends_no_register_list() {
    let mut rig = common::rtt_rig(&["rtt"]).await;
    let session = rig.session.clone();
    rig.mcp
        .ok("opi_debug_halt", json!({"session_id": session}))
        .await;
    rig.frames
        .hold_once("debug.read_register", &session, common::HOLD_CHANGE);
    let arguments = json!({"session_id": session, "registers": true});
    let waiting = common::cancel_in_the_hold(
        &mut rig,
        "opi_debug_stop_reason",
        arguments,
        "debug.read_register",
    )
    .await;
    common::unanswered(&mut rig.mcp, waiting, "opi_debug_stop_reason").await;
    assert_eq!(commands(&rig.log, "list_registers"), 0);
    assert!(rig.mcp.close().await.success());
}
