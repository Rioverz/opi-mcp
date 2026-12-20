use super::*;
use crate::tools::tests::UNKNOWN_SESSION;

/// opi-hub status of a session with every member set
fn full_status() -> Value {
    json!({
        "session_id": UNKNOWN_SESSION,
        "run_state": "halted",
        "controller": {
            "role": "controller",
            "connection_id": 7,
            "client_id": "agent",
            "kind": "rpc",
        },
        "observers": 2,
        "target": {
            "probe_rs_target": "STM32F072RB",
            "transport": "swd",
            "provenance": "builtin",
            "identity_confidence": "explicit",
            "identity_warning": "identity_unverified",
        },
        "probe": {
            "selector": "probe-1",
            "serial": "0001",
            "kind": "cmsis_dap",
            "connection_state": "in_use",
        },
        "target_epoch": 3,
        "stop_reason": "breakpoint",
        "detached_reason": "reattach_failed",
        "gdb_address": "127.0.0.1:3333",
        "gdb_port_fallback": true,
        "flash_uncertain_since_ms": 1_700_000_000_000_u64,
        "flash_step_ms": 250,
    })
}

/// Short form of `full_status`, built by hand
fn short_status() -> Value {
    json!({
        "session_id": UNKNOWN_SESSION,
        "run_state": "halted",
        "stop_reason": "breakpoint",
        "detached_reason": "reattach_failed",
        "controller": {"role": "controller", "client_id": "agent"},
        "target": {"probe_rs_target": "STM32F072RB", "identity_warning": "identity_unverified"},
        "probe": {"selector": "probe-1"},
        "gdb_address": "127.0.0.1:3333",
        "flash_uncertain_since_ms": 1_700_000_000_000_u64,
    })
}

fn status(value: Value) -> SessionStatus {
    serde_json::from_value(value).unwrap()
}

/// Members of a JSON object
fn keys(value: &Value) -> Vec<&str> {
    let mut keys: Vec<&str> = value
        .as_object()
        .unwrap_or_else(|| panic!("not an object: {value}"))
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    keys
}

#[test]
fn the_short_session_keeps_exactly_its_members() {
    assert_eq!(session(&status(full_status())), short_status());
}

#[test]
fn the_short_session_keeps_the_probe_clock_when_set() {
    let clock = json!(4000);
    let mut full = full_status();
    full["speed_khz"] = clock.clone();
    let mut short = short_status();
    short["speed_khz"] = clock;
    assert_eq!(session(&status(full)), short);
}

#[test]
fn the_short_attach_answer_is_the_short_status() {
    let attach: SessionAttachResult =
        serde_json::from_value(json!({"operation_id": 9, "status": full_status()})).unwrap();
    assert_eq!(attached(&attach), json!({"status": short_status()}));
}

#[test]
fn the_short_session_list_is_short_sessions() {
    let list: SessionListResult =
        serde_json::from_value(json!({"sessions": [full_status(), full_status()]})).unwrap();
    assert_eq!(
        sessions(&list),
        json!({"sessions": [short_status(), short_status()]})
    );
}

#[test]
fn the_short_hub_status_keeps_versions_endpoint_and_logging() {
    let logging = json!({
        "state": "degraded",
        "stopped_sinks": [{"sink": "hub", "reason": "rotation_failed"}],
    });
    let full: HubStatusResult = serde_json::from_value(json!({
        "api_version": "1.4.0",
        "hub_version": "0.9.0",
        "pid": 4242,
        "uptime_ms": 1000,
        "endpoint": "wss://127.0.0.1:8391",
        "discovery_path": "/run/opi/endpoint.json",
        "log_dir": "/var/log/opi",
        "logging": logging,
    }))
    .unwrap();
    assert_eq!(
        hub_status(&full),
        json!({
            "api_version": "1.4.0",
            "hub_version": "0.9.0",
            "endpoint": "wss://127.0.0.1:8391",
            "logging": logging,
        })
    );
}

#[test]
fn the_short_probe_keeps_selector_serial_kind_state_and_voltage() {
    let list: ProbeListResult = serde_json::from_value(json!({"probes": [{
        "selector": "probe-1",
        "serial": "0001",
        "firmware_version": "2.1",
        "board_revision": "B",
        "capabilities": ["swd"],
        "kind": "cmsis_dap",
        "connection_state": "available",
        "target_voltage_mv": 3300,
    }]}))
    .unwrap();
    assert_eq!(
        probes(&list),
        json!({"probes": [{
            "selector": "probe-1",
            "serial": "0001",
            "kind": "cmsis_dap",
            "connection_state": "available",
            "target_voltage_mv": 3300,
        }]})
    );
}

#[test]
fn a_short_status_keeps_its_safety_members() {
    let short = session(&status(full_status()));
    assert_eq!(short["target"]["identity_warning"], "identity_unverified");
    assert_eq!(short["flash_uncertain_since_ms"], 1_700_000_000_000_u64);
}

#[test]
fn null_members_are_absent_not_null() {
    let short = session(&status(json!({
        "session_id": UNKNOWN_SESSION,
        "run_state": "running",
        "controller": null,
        "target": null,
        "target_epoch": 1,
        "stop_reason": null,
        "detached_reason": null,
        "gdb_address": null,
    })));
    assert_eq!(keys(&short), ["run_state", "session_id"], "{short}");

    let mut unnamed = full_status();
    unnamed["controller"]["client_id"] = Value::Null;
    unnamed["target"]
        .as_object_mut()
        .unwrap()
        .remove("identity_warning");
    let short = session(&status(unnamed));
    assert_eq!(keys(&short["controller"]), ["role"], "{short}");
    assert_eq!(keys(&short["target"]), ["probe_rs_target"], "{short}");

    let list: ProbeListResult = serde_json::from_value(json!({"probes": [{
        "selector": "probe-1",
        "serial": null,
        "firmware_version": null,
        "board_revision": null,
        "kind": "other",
        "connection_state": "available",
        "target_voltage_mv": null,
    }]}))
    .unwrap();
    let short = probes(&list);
    assert_eq!(
        keys(&short["probes"][0]),
        ["connection_state", "kind", "selector"],
        "{short}"
    );
}
