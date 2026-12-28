use std::ops::ControlFlow;

use opi_protocol::{RttStopped, RunState, SessionStatus};
use serde_json::{Value, json};

use super::{flashed_summary, read_reply, split};
use crate::tools::rtt::{DEFAULT_READ_BYTES, Gathered, reply};
use crate::tools::spec;
use crate::tools::tests::{UNKNOWN_SESSION, properties, session_on};

/// Most characters of the tool description
const MAX_DESCRIPTION: usize = 500;

#[test]
fn the_description_is_at_most_500_characters() {
    let spec = spec("opi_flash_and_run").unwrap();
    let length = spec.description.chars().count();
    assert!(length <= MAX_DESCRIPTION, "{length} characters");
}

#[test]
fn the_flash_arguments_are_those_of_flash_program() {
    let flash = properties("opi_flash_program");
    let run = properties("opi_flash_and_run");
    for name in [
        "session_id",
        "path",
        "format",
        "base_address",
        "verify",
        "erase",
    ] {
        assert_eq!(run[name], flash[name], "{name}");
        assert!(!run[name].is_null(), "{name}");
    }
}

#[test]
fn the_summary_counts_the_flash_warnings() {
    let verified = json!({"outcome": "verified", "bytes_written": 64});
    let with = |warnings: Value| {
        let mut flashed = verified.clone();
        flashed["warnings"] = warnings;
        flashed
    };
    assert_eq!(flashed_summary(&verified), "flashed 64 bytes, verified");
    assert_eq!(
        flashed_summary(&with(json!([]))),
        "flashed 64 bytes, verified"
    );
    assert_eq!(
        flashed_summary(&with(json!(["a"]))),
        "flashed 64 bytes, verified, 1 warning in flash.warnings"
    );
    assert_eq!(
        flashed_summary(&with(json!(["a", "b"]))),
        "flashed 64 bytes, verified, 2 warnings in flash.warnings"
    );
    assert_eq!(
        flashed_summary(&json!({"outcome": "verified", "warnings": ["a"]})),
        "flashed, verified, 1 warning in flash.warnings"
    );
}

#[test]
fn the_summary_of_a_read_names_the_state_that_was_read_and_its_step() {
    let flashed = json!({"outcome": "verified", "bytes_written": 64});
    for (state, words, step) in [
        (
            Some(RunState::Halted),
            "halted",
            "opi_debug_stop_reason says why",
        ),
        (
            Some(RunState::LockedUp),
            "locked up",
            "opi_debug_halt, then opi_debug_stack_trace; \
             if it has no frames, opi_debug_stop_reason with registers true",
        ),
        (
            Some(RunState::Recovering),
            "recovering",
            "opi_debug_stop_reason shortly",
        ),
        (Some(RunState::Detached), "detached", "opi_session_attach"),
        (
            Some(RunState::Unknown("frozen".into())),
            "state not known",
            "opi_debug_stop_reason",
        ),
        (None, "state not known", "opi_debug_stop_reason"),
    ] {
        let status = state.map(|run_state| SessionStatus {
            run_state,
            ..session_on("probe", None, Value::Null)
        });
        let reply = read_reply(flashed.clone(), Gathered::default(), status.as_ref());
        assert_eq!(
            reply["summary"],
            format!("flashed 64 bytes, verified; target {words}: {step}")
        );
    }
}

/// Refusal of a valid call with the member set to the value
fn refusal(member: &str, value: Value) -> Value {
    let mut call = json!({"session_id": UNKNOWN_SESSION,
        "path": "a.bin", "format": "raw", "timeout_ms": 1000});
    call[member] = value;
    let Value::Object(call) = call else {
        unreachable!()
    };
    match split(call) {
        Ok(_) => panic!("{member} taken"),
        Err(failure) => failure.to_json(),
    }
}

#[test]
fn a_member_neither_part_declares_is_refused_naming_every_member() {
    let refusal = refusal("bogus", json!(1));
    assert_eq!(refusal["argument"], "bogus", "{refusal}");
    let message = refusal["message"].as_str().unwrap();
    for name in [
        "session_id",
        "path",
        "format",
        "base_address",
        "verify",
        "channel",
        "control_block",
        "max_bytes",
        "idle_ms",
        "text",
        "timeout_ms",
    ] {
        assert!(message.contains(&format!("`{name}`")), "{name}: {message}");
    }
}

#[test]
fn a_bad_member_of_either_part_is_refused_by_its_name() {
    assert_eq!(refusal("format", json!("zip"))["argument"], "format");
    assert_eq!(refusal("channel", json!("one"))["argument"], "channel");
}

#[test]
fn text_below_the_floor_is_skipped_and_counted_and_moves_the_cursor() {
    let mut gathered = Gathered::default();
    let old = reply("tick 1\ntick 2\n", 21, 0, 1, RttStopped::Epoch);
    assert_eq!(
        gathered.add_above(old, Some(7), DEFAULT_READ_BYTES, Some(2)),
        ControlFlow::Continue(())
    );
    assert_eq!(gathered.text, "");
    assert_eq!(gathered.skipped, 14);
    assert_eq!(
        gathered.last().map(|last| (last.next, last.epoch)),
        Some((21, 1))
    );

    let new = reply("tick 0\n", 28, 0, 2, RttStopped::Idle);
    assert_eq!(
        gathered.add_above(new, Some(21), DEFAULT_READ_BYTES, Some(2)),
        ControlFlow::Break(())
    );
    assert_eq!(gathered.text, "tick 0\n");
    assert_eq!(gathered.skipped, 14);
    assert_eq!(
        gathered.last().map(|last| (last.next, last.epoch)),
        Some((28, 2))
    );
}

#[test]
fn above_the_floor_a_later_epoch_ends_the_call() {
    let mut gathered = Gathered::default();
    let mut add = |reply, start| gathered.add_above(reply, start, DEFAULT_READ_BYTES, Some(2));
    let old = reply("tick 1\n", 14, 0, 1, RttStopped::Epoch);
    assert_eq!(add(old, Some(7)), ControlFlow::Continue(()));
    let new = reply("tick 0\n", 21, 0, 2, RttStopped::Timeout);
    assert_eq!(add(new, Some(14)), ControlFlow::Continue(()));
    let later = reply("tick 0\n", 28, 0, 3, RttStopped::Timeout);
    assert_eq!(add(later, Some(21)), ControlFlow::Break(()));
    assert_eq!(gathered.text, "tick 0\n");
    assert_eq!(gathered.skipped, 7);
    assert_eq!(gathered.stopped, Some(RttStopped::Epoch.into()));
    assert_eq!(
        gathered.last().map(|last| (last.next, last.epoch)),
        Some((21, 2))
    );
}

#[test]
fn with_no_floor_every_epoch_is_taken() {
    let mut gathered = Gathered::default();
    let _ = gathered.add_above(
        reply("tick 0\n", 7, 0, 1, RttStopped::Timeout),
        None,
        DEFAULT_READ_BYTES,
        None,
    );
    assert_eq!(gathered.text, "tick 0\n");
    assert_eq!(gathered.skipped, 0);
}

#[test]
fn halt_is_a_boolean_named_with_text() {
    let halt = &properties("opi_flash_and_run")["halt"];
    assert!(
        halt["description"]
            .as_str()
            .unwrap()
            .contains("only with text"),
        "{halt}"
    );
}
