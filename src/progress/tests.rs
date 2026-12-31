use std::sync::Mutex;
use std::time::Duration;

use opi_protocol::{FlashProgressParams, FlashProgressStage, SessionId};
use rmcp::model::{NumberOrString, ProgressToken};
use rmcp::{ServerHandler, ServiceExt};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Notify, oneshot};
use tokio::time::Instant;

use super::{PROGRESS_INTERVAL, Progress, Report, Sink, State};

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

/// Server end of an MCP pair in memory, whose peer takes the notifications
struct Quiet;

impl ServerHandler for Quiet {}

/// Client side of the handshake, one JSON message per line
const INITIALIZE: &str = concat!(
    r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","#,
    r#""capabilities":{},"clientInfo":{"name":"test","version":"0"}}}"#,
    "\n",
    r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    "\n",
);

/// Bytes the pipe holds before a write waits
const PIPE_BYTES: usize = 64 * 1024;

#[tokio::test(start_paused = true)]
async fn a_report_at_its_total_reaches_the_client_at_once_not_at_the_next_tick() {
    let (server, client) = tokio::io::duplex(PIPE_BYTES);
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    write.write_all(INITIALIZE.as_bytes()).await.unwrap();
    let running = Quiet.serve(server).await.unwrap();
    let answer = lines.next_line().await.unwrap().unwrap();
    assert!(answer.contains(r#""id":1"#), "{answer}");
    let progress = Progress {
        sink: Some(Sink {
            peer: running.peer().clone(),
            token: ProgressToken(NumberOrString::Number(1)),
        }),
        state: Mutex::default(),
        due: Notify::new(),
    };
    let (end, ended) = oneshot::channel::<()>();
    let client = async {
        // Mid interval, so the next tick is far
        tokio::time::sleep(PROGRESS_INTERVAL / 2).await;
        progress.flashed(&report(FIRST, FlashProgressStage::Program, 1, 1));
        let flashed = Instant::now();
        let line = tokio::time::timeout(PROGRESS_INTERVAL * 2, lines.next_line());
        let note = line.await.expect("a report is sent").unwrap().unwrap();
        let arrived = Instant::now();
        end.send(()).unwrap();
        (note, arrived - flashed)
    };
    let (_, (note, waited)) = tokio::join!(progress.during(ended), client);
    assert!(note.contains("flash: program"), "{note}");
    // The clock only moves while every task waits, so this is no wall time
    assert_eq!(waited, Duration::ZERO, "{note}");
}
