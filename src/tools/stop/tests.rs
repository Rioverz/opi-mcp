use serde_json::json;

use super::*;
use crate::tools::tests::{UNKNOWN_SESSION, session_status};

fn status(run_state: &str, detached_reason: &Value) -> SessionStatus {
    session_status(UNKNOWN_SESSION, run_state, None, detached_reason)
}

#[test]
fn each_state_but_halted_names_its_next_step() {
    for (state, reason, summary) in [
        (
            "running",
            Value::Null,
            "running: opi_debug_halt, then opi_debug_stop_reason; \
             or opi_debug_wait_halt if a breakpoint is set",
        ),
        (
            "detached",
            json!("worker_start_failed"),
            "detached (worker_start_failed): opi_session_attach",
        ),
        ("detached", Value::Null, "detached: opi_session_attach"),
        (
            "locked_up",
            Value::Null,
            "locked up: opi_debug_halt, then opi_debug_stack_trace; \
             if it has no frames, opi_debug_stop_reason with registers true",
        ),
        (
            "recovering",
            Value::Null,
            "recovering: opi_debug_stop_reason shortly",
        ),
        ("sleeping", Value::Null, "state sleeping: no stop info"),
    ] {
        let status = status(state, &reason);
        assert_eq!(not_halted(&status).as_deref(), Some(summary), "{state}");
    }
    assert_eq!(not_halted(&status("halted", &Value::Null)), None);
}

#[test]
fn a_pc_not_readable_is_said_with_or_without_a_reason() {
    assert_eq!(
        pc_unreadable(Some("breakpoint")),
        "halted (breakpoint), pc not readable"
    );
    assert_eq!(pc_unreadable(None), "halted, pc not readable");
    assert_eq!(halted_at(None, 0x0800_0274), "halted at 0x08000274");
}

#[test]
fn an_unavailable_register_is_left_out() {
    let listed = [
        RegisterValue {
            name: "pc".into(),
            value: 0x0800_0274,
            available: true,
        },
        RegisterValue {
            name: "fpscr".into(),
            value: 0,
            available: false,
        },
    ];
    let map = register_map(&listed);
    assert_eq!(Value::Object(map), json!({"pc": "0x08000274"}));
}
