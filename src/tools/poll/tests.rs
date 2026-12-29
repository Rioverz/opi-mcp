use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::tools::tests::{UNKNOWN_SESSION, assert_heard, cancelled_wait, stalled_hub};

/// Slack for a sleep or a step in the poll and pick tests
pub(crate) const SLACK: Duration = Duration::from_millis(50);

/// Poll loop whose step counts its calls and never ends
async fn counted(poll: &Poll<'_>, steps: &AtomicUsize) -> Polled<usize> {
    poll.every(|| async {
        Ok::<_, ()>(ControlFlow::Continue(
            steps.fetch_add(1, Ordering::SeqCst) + 1,
        ))
    })
    .await
    .unwrap()
}

#[test]
fn the_state_alone_picks_the_words_and_the_step() {
    let unknown = RunState::Unknown("frozen".into());
    for (read, words, step) in [
        (
            Some(&RunState::Halted),
            "halted",
            "opi_debug_stop_reason says why",
        ),
        (
            Some(&RunState::LockedUp),
            "locked up",
            "opi_debug_halt, then opi_debug_stack_trace; \
             if it has no frames, opi_debug_stop_reason with registers true",
        ),
        (Some(&RunState::Detached), "detached", "opi_session_attach"),
        (
            Some(&RunState::Recovering),
            "recovering",
            "opi_debug_stop_reason shortly",
        ),
        (Some(&unknown), "state not known", "opi_debug_stop_reason"),
        (None, "state not known", "opi_debug_stop_reason"),
    ] {
        let line = format!("target {words}: {step}");
        assert_eq!(state_step(read, false).to_string(), line);
        assert_eq!(state_step(read, true).to_string(), line);
    }
    let running = Some(&RunState::Running);
    assert_eq!(
        state_step(running, false).to_string(),
        "target running: opi_debug_halt, then opi_debug_stop_reason; \
             or opi_debug_wait_halt if a breakpoint is set"
    );
    assert_eq!(
        state_step(running, true).to_string(),
        "target running: opi_rtt_read for more, opi_debug_halt to stop"
    );
}

#[tokio::test]
async fn a_cancelled_call_runs_no_step() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let steps = AtomicUsize::new(0);
    let poll = Poll::new(Duration::from_secs(5), &cancel);
    assert_eq!(counted(&poll, &steps).await, Polled::Cancelled);
    assert_eq!(steps.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_cancel_during_a_sleep_ends_it() {
    let cancel = CancellationToken::new();
    let steps = AtomicUsize::new(0);
    let poll = Poll::new(Duration::from_secs(5), &cancel);
    let started = Instant::now();
    let canceller = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(HALT_POLL / 2).await;
        canceller.cancel();
    });
    assert_eq!(counted(&poll, &steps).await, Polled::Cancelled);
    assert_eq!(steps.load(Ordering::SeqCst), 1);
    assert!(started.elapsed() < HALT_POLL, "{:?}", started.elapsed());
}

#[tokio::test]
async fn a_timeout_gives_the_last_value() {
    let cancel = CancellationToken::new();
    let steps = AtomicUsize::new(0);
    let timeout = HALT_POLL * 3;
    let poll = Poll::new(timeout, &cancel);
    let started = Instant::now();
    let polled = counted(&poll, &steps).await;
    let took = started.elapsed();
    let ran = steps.load(Ordering::SeqCst);
    assert_eq!(polled, Polled::TimedOut(ran));
    assert!((3..=4).contains(&ran), "{ran} steps");
    assert!(took >= timeout && took < timeout + SLACK, "{took:?}");
}

#[test]
fn a_read_end_is_the_timeout_and_at_least_one_second_from_now() {
    let cancel = CancellationToken::new();
    let second = Duration::from_secs(1);
    for (timeout_ms, reads_ms) in [(500, 1000), (1000, 1000), (3000, 3000)] {
        let reads = Duration::from_millis(reads_ms);
        let before = Instant::now();
        let poll = Poll::new(Duration::from_millis(timeout_ms), &cancel);
        let made = Instant::now();
        let renewed = poll.renewed();
        let after = Instant::now();
        let end = poll.read_end();
        assert!(before + reads <= end && end <= made + reads, "{timeout_ms}");
        let end = renewed.read_end();
        assert!(
            made + second <= end && end <= after + second,
            "{timeout_ms}"
        );
    }
}

#[tokio::test]
async fn a_read_is_not_started_past_the_read_end() {
    let cancel = CancellationToken::new();
    let past = Instant::now();
    let poll = Poll::ending(past, past, SLACK, &cancel);
    let read = poll.read(async { panic!("a read past the read end started") });
    let read: Result<(), _> = read.await;
    assert!(matches!(read, Err(Failure::TimedOut { .. })), "{read:?}");
}

#[tokio::test]
async fn a_break_ends_the_loop_at_once() {
    let cancel = CancellationToken::new();
    let poll = Poll::new(Duration::from_secs(5), &cancel);
    let polled = poll
        .every(|| async { Ok::<_, ()>(ControlFlow::<u8, u8>::Break(7)) })
        .await;
    assert_eq!(polled, Ok(Polled::Ended(7)));
}

#[test]
fn the_lead_is_one_until_a_rising_rate_is_known() {
    let then = Instant::now();
    let second = then + Duration::from_secs(1);
    let tenth = then + Duration::from_millis(100);
    assert_eq!(lead(None, 5, then, then), 1);
    assert_eq!(lead(Some((5, then)), 9, then, then), 1);
    assert_eq!(lead(Some((9, then)), 5, second, second), 1);
    // 1000 per s over a 100 ms poll with no read time: the 200 ms floor
    assert_eq!(lead(Some((0, then)), 100, tenth, tenth), 200);
}

// Lead in counts for a poll period and the time its reads took
fn lead_at(rise: u64, period_ms: u64, reads_ms: u64) -> u64 {
    let then = Instant::now();
    let now = then + Duration::from_millis(period_ms);
    let started = now - Duration::from_millis(reads_ms);
    lead(Some((0, then)), rise, started, now)
}

#[test]
fn the_lead_covers_the_measured_poll_and_its_reads_rounded_up() {
    // Slow link, 300 ms of reads in a 400 ms poll: 6 x 700 / 400 = 10.5
    assert_eq!(lead_at(6, 400, 300), 11);
    // Whole count: 10 x (500 + 300) / 500
    assert_eq!(lead_at(10, 500, 300), 16);
    // Under the floor: 3 x 200 / 120, and a fraction there rounds up too
    assert_eq!(lead_at(3, 120, 30), 5);
    assert_eq!(lead_at(1, 120, 30), 2);
    // At least 1: 1 x 1000 / 1000
    assert_eq!(lead_at(1, 1000, 0), 1);
}

#[tokio::test]
async fn a_cancelled_run_until_answers_the_cancelled_reply() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    // Nothing is sent once cancelled, so no opi-hub listens here
    let hub = Hub::new(crate::tests::unconnected_at("wss://127.0.0.1:9"));
    let serde_json::Value::Object(arguments) = serde_json::json!({
        "session_id": UNKNOWN_SESSION,
        "address": 256,
        "until": {"address": 512, "at_least": 1},
        "timeout_ms": 1000,
    }) else {
        unreachable!()
    };
    let pick = Pick::new(
        &hub,
        crate::tools::Effect::Change,
        "opi_debug_run_until",
        &cancel,
    );
    let reply = Box::pin(run_until(
        &hub,
        &pick,
        arguments,
        &cancel,
        &crate::progress::Progress::off(),
    ))
    .await;
    assert_eq!(reply.ok(), Some(cancelled()));
}

#[tokio::test]
async fn a_cancel_ends_a_held_wait_at_once() {
    let cancel = CancellationToken::new();
    let poll = Poll::new(Duration::from_secs(5), &cancel);
    let wait = poll.heard(std::future::pending::<Result<(), Failure>>());
    let (outcome, heard) = cancelled_wait(&cancel, wait).await;
    assert!(outcome.is_none());
    assert_heard(heard);
}

#[tokio::test]
async fn a_cancel_in_the_connect_stops_the_change_of_a_poll() {
    let (hub, _listener) = stalled_hub();
    let cancel = CancellationToken::new();
    let poll = Poll::new(Duration::from_secs(5), &cancel);
    let session = UNKNOWN_SESSION.parse().unwrap();
    let wait = change(&hub, &poll, session, 0, Change::Halt);
    let (changed, heard) = cancelled_wait(&cancel, wait).await;
    assert!(matches!(changed, Err(Stop::Cancelled)));
    assert_heard(heard);
}

#[tokio::test]
async fn a_cancel_comes_before_a_ready_wait() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let poll = Poll::new(Duration::from_secs(5), &cancel);
    assert!(poll.heard(async { Ok(()) }).await.is_none());
}
