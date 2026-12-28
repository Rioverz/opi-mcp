use opi_client::ClientError;

use std::time::Duration;

use super::*;
use crate::failure::PICK_AGAIN;
use crate::tools::tests::{assert_heard, cancelled_wait, session_on, stalled_hub};

/// Address stop is checked against
const ADDRESS: u64 = 0x0800_0260;
/// Run window of call
const TIMEOUT_MS: u64 = 500;

#[test]
fn a_timeout_names_the_next_step_by_the_last_state() {
    for (last, summary) in [
        (
            Some(RunState::Running),
            "target running after 500 ms: opi_debug_halt, then opi_debug_stop_reason; \
             or opi_debug_wait_halt if a breakpoint is set",
        ),
        (
            Some(RunState::Recovering),
            "target recovering after 500 ms: opi_debug_stop_reason shortly",
        ),
        (
            None,
            "target state not known after 500 ms: opi_debug_stop_reason",
        ),
    ] {
        assert_eq!(timed_out(last.as_ref(), 500), summary);
    }
}

#[test]
fn the_pc_is_at_an_address_or_its_even_half_word() {
    for (pc, address, at) in [
        (None, ADDRESS, false),
        (Some(ADDRESS), ADDRESS, true),
        (Some(ADDRESS), ADDRESS + 1, true),
        (Some(ADDRESS + 1), ADDRESS + 1, true),
        (Some(ADDRESS + 1), ADDRESS, false),
        (Some(ADDRESS - 1), ADDRESS, false),
        (Some(ADDRESS + 2), ADDRESS + 1, false),
        (Some(0), 0, true),
        (Some(0), 1, true),
        (None, 0, false),
        (Some(u64::MAX - 1), u64::MAX, true),
        (Some(u64::MAX), u64::MAX, true),
        (Some(0), u64::MAX, false),
    ] {
        assert_eq!(at_address(pc, address), at, "{pc:x?} {address:#x}");
    }
}

#[test]
fn a_refused_clear_names_the_address_and_the_tool() {
    assert_eq!(
        may_remain(0x0800_0260),
        "; breakpoint at 0x08000260 may remain: opi_breakpoint_clear"
    );
}

#[test]
fn a_refusal_after_a_drop_clears_as_the_bare_refusal() {
    let refusal = || Failure::Client(ClientError::Closed);
    let argument = || Failure::argument("elf", "outside");
    assert!(clears_after(&refusal()));
    assert!(clears_after(&refusal().after_a_drop()));
    assert!(!clears_after(&argument()));
    assert!(!clears_after(&argument().after_a_drop()));
}

#[test]
fn a_noted_refusal_clears_as_the_bare_refusal() {
    let refusal = || Failure::Client(ClientError::Closed).noted(PICK_AGAIN);
    assert!(clears_after(&refusal()));
    assert!(!clears_after(
        &Failure::argument("elf", "outside").noted(PICK_AGAIN)
    ));
}

#[test]
fn no_run_says_the_target_is_halted() {
    assert_eq!(
        no_run(1),
        "1 ms passed before the run: nothing was run, the target is halted; opi_debug_run lets it run"
    );
}

#[tokio::test]
async fn a_cancel_reaches_the_pc_read_of_a_stop() {
    let (hub, _listener) = stalled_hub();
    let status = session_on("probe", None, Value::Null);
    let cancel = CancellationToken::new();
    let call = RunTo {
        hub: &hub,
        poll: Poll::new(Duration::from_millis(TIMEOUT_MS), &cancel),
        session_id: status.session_id,
        address: ADDRESS,
        timeout_ms: TIMEOUT_MS,
        symbols: None,
    };
    let (info, heard) = cancelled_wait(&cancel, call.stop_info(&status)).await;
    assert!(matches!(info, Err(Stop::Cancelled)));
    assert_heard(heard);
}

#[test]
fn an_access_refusal_tries_no_clear() {
    let refusal = || {
        Failure::Client(ClientError::Access(opi_client::AccessError::NotTheHub {
            url: "wss://127.0.0.1:1".to_owned(),
            path: "access.key".into(),
        }))
    };
    assert!(!clears_after(&refusal()));
    assert!(!clears_after(&refusal().after_a_drop()));
    assert!(!clears_after(&refusal().noted(PICK_AGAIN)));
}
