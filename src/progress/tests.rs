use std::time::Duration;

use opi_protocol::{FlashProgressParams, FlashProgressStage, SessionId};
use tokio::time::Instant;

use super::{Report, State};

/// Timeout of the test waits
const TIMEOUT_MS: u64 = 1000;
/// Operation ids of two flash operations of one call
const FIRST: u64 = 7;
const SECOND: u64 = 8;

fn report(operation: u64, stage: FlashProgressStage, done: u64, total: u64) -> FlashProgressParams {
    FlashProgressParams {
        event_seq: 0,
        time_ms: None,
        session_id: SessionId::from_be_bytes([1; 16]),
        operation_id: operation,
        stage,
        bytes_done: done,
        total_bytes: total,
    }
}

fn sent(progress: u64, total: u64, message: &str) -> Report {
    Report {
        progress,
        total,
        message: message.to_owned(),
    }
}

#[test]
fn nothing_to_send_with_no_phase() {
    let mut state = State::default();
    assert_eq!(state.next(Instant::now()), None);
    assert_eq!(state.due(), None);
}

#[test]
fn a_wait_sends_elapsed_ms_against_its_timeout_capped_there() {
    let mut state = State::default();
    let start = Instant::now();
    state.wait("waiting", TIMEOUT_MS, start);
    let at = |ms| start + Duration::from_millis(ms);
    assert_eq!(state.next(at(250)), Some(sent(250, TIMEOUT_MS, "waiting")));
    // Same or earlier value does not raise
    assert_eq!(state.next(at(250)), None);
    assert_eq!(state.next(at(600)), Some(sent(600, TIMEOUT_MS, "waiting")));
    assert_eq!(
        state.next(at(5000)),
        Some(sent(TIMEOUT_MS, TIMEOUT_MS, "waiting"))
    );
    assert_eq!(state.next(at(6000)), None);
}

#[test]
fn a_new_stage_counts_on_top_and_reports_at_their_total_go_once() {
    let mut state = State::default();
    assert!(!state.flash(&report(FIRST, FlashProgressStage::Erase, 0, 10)));
    assert!(!state.flash(&report(FIRST, FlashProgressStage::Erase, 4, 10)));
    assert_eq!(
        state.next(Instant::now()),
        Some(sent(4, 10, "flash: erase"))
    );
    assert!(state.flash(&report(FIRST, FlashProgressStage::Erase, 10, 10)));
    // A repeated final does not raise
    assert!(!state.flash(&report(FIRST, FlashProgressStage::Erase, 10, 10)));
    assert_eq!(state.due(), Some(sent(10, 10, "flash: erase")));
    assert_eq!(state.due(), None);
    assert!(!state.flash(&report(FIRST, FlashProgressStage::Program, 0, 20)));
    assert!(!state.flash(&report(FIRST, FlashProgressStage::Program, 5, 20)));
    assert_eq!(
        state.next(Instant::now()),
        Some(sent(15, 30, "flash: program"))
    );
}

#[test]
fn a_second_operation_keeps_rising_past_the_first() {
    let mut state = State::default();
    assert!(state.flash(&report(FIRST, FlashProgressStage::Erase, 1, 1)));
    assert_eq!(state.due(), Some(sent(1, 1, "flash: erase")));
    assert!(state.flash(&report(SECOND, FlashProgressStage::Erase, 1, 1)));
    assert_eq!(state.due(), Some(sent(2, 2, "flash: erase")));
}

#[test]
fn two_finals_kept_together_both_come_out_in_order() {
    let mut state = State::default();
    assert!(state.flash(&report(FIRST, FlashProgressStage::Erase, 1, 1)));
    assert!(state.flash(&report(FIRST, FlashProgressStage::Program, 1, 1)));
    assert_eq!(state.due(), Some(sent(1, 1, "flash: erase")));
    assert_eq!(state.due(), Some(sent(2, 2, "flash: program")));
    assert_eq!(state.due(), None);
}

#[test]
fn a_final_below_a_timed_report_is_dropped() {
    let mut state = State::default();
    assert!(state.flash(&report(FIRST, FlashProgressStage::Erase, 3, 3)));
    // The timer takes the kept final first
    assert_eq!(state.next(Instant::now()), Some(sent(3, 3, "flash: erase")));
    assert_eq!(state.due(), None);
}

#[test]
fn a_wait_after_a_flash_counts_on_top_with_its_total_on_top() {
    let mut state = State::default();
    assert!(state.flash(&report(FIRST, FlashProgressStage::Verify, 3, 3)));
    assert_eq!(state.due(), Some(sent(3, 3, "flash: verify")));
    let start = Instant::now();
    state.wait("waiting", TIMEOUT_MS, start);
    let at = start + Duration::from_millis(250);
    assert_eq!(state.next(at), Some(sent(253, 3 + TIMEOUT_MS, "waiting")));
}
