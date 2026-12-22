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
    assert_eq!(lead(None, 5, then), 1);
    assert_eq!(lead(Some((5, then)), 9, then), 1);
    assert_eq!(lead(Some((9, then)), 5, second), 1);
    assert_eq!(lead(Some((0, then)), 1000, second), 200);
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
