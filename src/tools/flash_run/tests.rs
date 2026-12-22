use std::ops::ControlFlow;

use opi_protocol::RttStopped;
use serde_json::{Value, json};

use super::{HALT_HINT, flashed_summary, split, text_reply};
use crate::tools::rtt::{DEFAULT_READ_BYTES, Gathered, reply};
use crate::tools::spec;
use crate::tools::tests::{UNKNOWN_SESSION, properties};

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
fn only_a_found_the_core_runs_on_after_names_halt_when_halt_is_off() {
    let flashed = json!({"bytes": 64, "outcome": "verified"});
    let running = json!({"found": true, "summary": "\"tick 1\" seen; target running"});
    let stopped = json!({"found": true, "stop_reason": "request",
        "summary": "\"tick 1\" seen; halted at 0x8000100"});
    let not_found = json!({"found": false, "summary": "\"tick 1\" not seen"});
    let summary = |answer: &Value, halt: bool| {
        text_reply(flashed.clone(), answer.clone(), halt)["summary"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert!(summary(&running, false).ends_with(HALT_HINT));
    for (answer, halt) in [(&running, true), (&stopped, false), (&not_found, false)] {
        assert!(!summary(answer, halt).contains(HALT_HINT), "{answer}");
    }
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
