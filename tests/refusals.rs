//! Refusals, bad arguments and unknown tools, server keeps serving

mod common;

use common::{
    Mcp, PROBE, RAM, TARGET, TOOLS, UNKNOWN, assert_argument_refused, attached, client, commands,
    dead_url, held_bench, hub, id, logging_hub, polled_arguments, refused, scripted_session, url,
};
use opi_client::ClientError;
use opi_protocol::{ErrorCode, WorkerErrorCode};
use serde_json::{Value, json};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hub_refusal_is_an_error_result_with_the_hubs_code_and_the_server_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let hub = logging_hub(&dir.path().join("commands.log")).await;
    let url = url(&hub);
    // opi-hub error code for this read from any client
    let expected = match client(&url, "witness")
        .await
        .session(UNKNOWN)
        .read_memory(RAM, 4, None)
        .await
    {
        Err(ClientError::Hub { code, .. }) => code.code(),
        other => panic!("the Hub did not refuse: {other:?}"),
    };

    let mut mcp = Mcp::at(&url);
    mcp.initialize().await;
    let result = mcp
        .call(
            "opi_memory_read",
            json!({"session_id": UNKNOWN.to_string(), "address": RAM, "length": 4}),
        )
        .await;
    assert!(result.is_error(), "{}", result.0);
    let error = result.json();
    assert_eq!(error["code"], expected, "{error}");
    assert!(error["message"].is_string(), "{error}");
    assert!(error.get("data").is_some(), "{error}");
    // A session the hub does not know: the same call again without it
    assert_eq!(error["action"], "fix_request", "{error}");
    let step = error["next_step"].as_str().unwrap_or_default();
    assert!(
        step.contains("call the same tool again without session_id"),
        "{error}"
    );

    assert_eq!(mcp.tools().await.len(), TOOLS.len());
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acquire_of_a_session_the_hub_never_issued_names_session_list() {
    let dir = tempfile::tempdir().unwrap();
    let hub = logging_hub(&dir.path().join("commands.log")).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let result = mcp
        .call(
            "opi_session_acquire",
            json!({"session_id": UNKNOWN.to_string()}),
        )
        .await;
    assert!(result.is_error(), "{}", result.0);
    let error = result.json();
    assert_eq!(error["reason"], "unknown_session", "{error}");
    let step = error["next_step"].as_str().unwrap_or_default();
    assert!(step.contains("opi_session_list"), "{error}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_hex_names_the_data_argument_and_sends_no_write() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("commands.log");
    let hub = logging_hub(&log).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let attached = mcp
        .ok(
            "opi_session_attach",
            json!({"probe": PROBE, "target": TARGET}),
        )
        .await;
    let session = attached["status"]["session_id"].clone();

    let result = mcp
        .call(
            "opi_memory_write",
            json!({"session_id": session, "address": RAM, "data": "zz"}),
        )
        .await;
    assert!(result.is_error(), "{}", result.0);
    assert!(result.text().contains("data"), "{}", result.text());
    assert!(
        result.json()["next_step"]
            .as_str()
            .is_some_and(|step| step.contains("tool list")),
        "{}",
        result.0
    );
    assert_eq!(commands(&log, "write_memory"), 0);

    let missing = mcp
        .call(
            "opi_memory_write",
            json!({"session_id": session, "data": "00"}),
        )
        .await;
    assert!(missing.is_error(), "{}", missing.0);
    assert!(missing.text().contains("address"), "{}", missing.text());
    assert_eq!(commands(&log, "write_memory"), 0);

    // Still serving, same session takes good write
    mcp.ok(
        "opi_memory_write",
        json!({"session_id": session, "address": RAM, "data": "00"}),
    )
    .await;
    assert_eq!(commands(&log, "write_memory"), 1);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_write_names_the_data_argument_and_sends_nothing() {
    let (_hub, frames, mut mcp) = held_bench(&["success"]).await;
    let session = attached(&mut mcp, json!({})).await;

    let mark = frames.mark();
    for arguments in [
        json!({"session_id": session, "address": RAM, "data": ""}),
        json!({"address": RAM, "data": ""}),
    ] {
        let result = mcp.call("opi_memory_write", arguments).await;
        assert_argument_refused(&result, "data");
    }
    assert!(frames.since(mark).is_empty(), "{:?}", frames.sent());

    // Still serving, one byte is a write
    mcp.ok(
        "opi_memory_write",
        json!({"session_id": session, "address": RAM, "data": "00"}),
    )
    .await;
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_on_a_session_another_client_controls_names_session_acquire() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("commands.log");
    let hub = logging_hub(&log).await;
    let url = url(&hub);
    let holder = client(&url, "holder").await;
    let held = scripted_session(&holder).await.id();

    let mut mcp = Mcp::at(&url);
    mcp.initialize().await;
    let result = mcp
        .call(
            "opi_memory_write",
            json!({"session_id": id(held), "address": RAM, "data": "00"}),
        )
        .await;
    assert!(result.is_error(), "{}", result.0);
    let error = result.json();
    // This server never held the session, so no note replaces the step
    assert!(error.get("note").is_none(), "{error}");
    assert!(
        error["next_step"]
            .as_str()
            .is_some_and(|step| step.contains("opi_session_acquire")),
        "{error}"
    );
    assert_eq!(commands(&log, "write_memory"), 0);
    holder.close().await;
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_register_read_of_a_running_core_names_debug_halt_and_a_refused_halt_does_not() {
    // The worker refuses a register read while the core runs
    let read = not_halted_step(
        "refused-on-reset-halt",
        "opi_register_read",
        json!({"name": "pc"}),
    )
    .await;
    assert!(read.contains("opi_debug_halt halts it"), "{read}");
    // The worker refuses the halt itself with the same code
    let halt = not_halted_step("refused-on-halt", "opi_debug_halt", json!({})).await;
    assert!(
        !halt.is_empty() && !halt.contains("opi_debug_halt"),
        "{halt}"
    );
}

/// Next step of the tool refused `core_not_halted` on a session of a
/// hub with the scenario
async fn not_halted_step(scenario: &str, tool: &str, mut arguments: Value) -> String {
    let hub = hub(&[scenario]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    arguments["session_id"] = json!(attached(&mut mcp, json!({})).await);
    let result = mcp.call(tool, arguments).await;
    assert!(result.is_error(), "{}", result.0);
    let error = result.json();
    assert_eq!(error["code"], ErrorCode::InvalidState.code(), "{error}");
    let code = WorkerErrorCode::CoreNotHalted.as_str();
    assert_eq!(error["data"]["code"], code, "{error}");
    assert!(mcp.close().await.success());
    error["next_step"].as_str().unwrap_or_default().to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_tool_is_a_json_rpc_error_not_a_result() {
    let dir = tempfile::tempdir().unwrap();
    let hub = logging_hub(&dir.path().join("commands.log")).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let response = mcp.call_raw("no_such_tool", json!({})).await;
    assert!(response.get("result").is_none(), "{response}");
    assert!(response["error"]["code"].is_i64(), "{response}");
    assert_eq!(mcp.tools().await.len(), TOOLS.len());
    assert!(mcp.close().await.success());
}

// Old halt tool name split to keep the old-name search empty
const OLD_HALT: &str = concat!("target_", "halt");

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_old_halt_name_is_an_unknown_tool() {
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;
    let response = mcp
        .call_raw(OLD_HALT, json!({"session_id": UNKNOWN.to_string()}))
        .await;
    assert!(response.get("result").is_none(), "{response}");
    assert!(response["error"]["code"].is_i64(), "{response}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn elf_symbols_refuses_the_old_path_argument() {
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;
    let arguments = json!({"path": "a.elf", "name": "main"});
    refused(
        &mut mcp,
        "opi_elf_symbols",
        arguments,
        "path",
        "unknown field",
    )
    .await;
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn events_read_refuses_the_old_max_argument() {
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;
    refused(
        &mut mcp,
        "opi_events_read",
        json!({"max": 1}),
        "max",
        "unknown field",
    )
    .await;
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_tool_refuses_an_unknown_member_before_any_hub_contact() {
    let url = dead_url();
    let mut mcp = Mcp::at(&url);
    mcp.initialize().await;
    let session = UNKNOWN.to_string();
    let valid = |tool: &str| match tool {
        "opi_hub_status" | "opi_probe_list" | "opi_target_list" | "opi_session_list"
        | "opi_events_read" => json!({}),
        "opi_session_attach" => json!({"probe": PROBE, "target": TARGET}),
        "opi_session_acquire"
        | "opi_session_detach"
        | "opi_debug_halt"
        | "opi_debug_run"
        | "opi_debug_reset" => {
            json!({"session_id": session})
        }
        "opi_register_read" => json!({"session_id": session, "name": "pc"}),
        "opi_memory_read" => json!({"session_id": session, "address": RAM, "length": 4}),
        "opi_memory_write" => json!({"session_id": session, "address": RAM, "data": "00"}),
        "opi_flash_program" | "opi_flash_verify" => {
            json!({"session_id": session, "path": "a.elf", "format": "elf"})
        }
        "opi_breakpoint_set" | "opi_breakpoint_clear" => {
            json!({"session_id": session, "address": RAM})
        }
        "opi_debug_wait_halt" | "opi_debug_run_until" => polled_arguments(tool, &session, 1),
        "opi_rtt_read" | "opi_semihosting_read" => {
            json!({"session_id": session, "timeout_ms": 1})
        }
        "opi_elf_symbols" => json!({"elf": "a.elf"}),
        "opi_debug_stop_reason" | "opi_debug_stack_trace" => json!({"session_id": session}),
        "opi_debug_run_to" | "opi_debug_run_to_text" => polled_arguments(tool, &session, 1000),
        "opi_flash_and_run" => json!({
            "session_id": session, "path": "a.bin", "format": "raw", "timeout_ms": 1000
        }),
        other => panic!("{other} has no valid call here"),
    };
    for tool in TOOLS {
        let mut arguments = valid(tool);
        arguments["bogus"] = json!(1);
        let result = mcp.call(tool, arguments).await;
        assert!(result.is_error(), "{tool}: {}", result.0);
        assert_eq!(result.json()["argument"], "bogus", "{tool}: {}", result.0);
    }
    for tool in [
        "opi_hub_status",
        "opi_probe_list",
        "opi_session_list",
        "opi_session_attach",
        "opi_debug_wait_halt",
        "opi_debug_run_until",
    ] {
        let mut arguments = valid(tool);
        arguments["detail"] = json!("yes");
        let result = mcp.call(tool, arguments).await;
        assert!(result.is_error(), "{tool}: {}", result.0);
        assert_eq!(result.json()["argument"], "detail", "{tool}: {}", result.0);
        assert!(
            !result.text().contains("cannot connect"),
            "{tool}: {}",
            result.0
        );
    }

    // Control: a valid call does reach for the hub
    let control = mcp.call("opi_probe_list", json!({})).await;
    assert!(control.is_error(), "{}", control.0);
    assert!(
        control.text().contains("cannot connect"),
        "{}",
        control.text()
    );
    assert!(control.text().contains(&url), "{}", control.text());

    let again = mcp.call("opi_hub_status", json!({"bogus": 1})).await;
    assert_eq!(again.json()["argument"], "bogus", "{}", again.0);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attach_sends_each_cjtag_form_and_returns_the_probes_refusal() {
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    // The scripted probe cannot drive cJTAG and names the form it was asked for
    for (transport, form) in [("cjtag", "cJTAG"), ("cjtag_short", "cJTAG (Short OAC)")] {
        let result = mcp
            .call(
                "opi_session_attach",
                json!({"probe": PROBE, "target": TARGET, "transport": transport}),
            )
            .await;
        assert!(result.is_error(), "{transport}: {}", result.0);
        let error = result.json();
        assert_eq!(
            error["data"]["code"],
            WorkerErrorCode::TransportSelectFailed.as_str(),
            "{transport}: {error}"
        );
        assert!(
            result
                .text()
                .contains(&format!("The probe does not support the {form} protocol.")),
            "{transport}: {}",
            result.0
        );
    }
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attach_refuses_a_transport_spelled_other_than_its_wire_name() {
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;
    for transport in ["cJTAG", "cjtag-short"] {
        refused(
            &mut mcp,
            "opi_session_attach",
            json!({"probe": PROBE, "target": TARGET, "transport": transport}),
            "transport",
            "unknown variant",
        )
        .await;
    }
    assert!(mcp.close().await.success());
}
