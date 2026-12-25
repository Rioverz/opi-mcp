//! Polled tools halt wait and run until, with deadline and cancel

use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use opi_client::{Client, ClientError};
use opi_protocol::{
    AccessWidth, BreakpointKind, CONNECT_BOUND, Lenient, RunState, SessionId, SessionStatus,
    StopReason,
};
use rmcp::model::JsonObject;
use serde::Serialize;
use serde_json::Value;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::address::{Address, hex_words};
use super::pick::Pick;
use super::short;
use super::{
    APPROACH_LEAD, HALT_POLL, READ_FLOOR, RunUntilArgs, WaitArgs, arguments, json, status, timeout,
};
use crate::failure::{BLOCK_SEARCH, Failure};
use crate::hub::{Hub, raced};
use crate::progress::Progress;

/// Progress message of the halt wait
const HALT_WAIT: &str = "waiting for halt";
/// Progress message of the run-until wait
const CONDITION_WAIT: &str = "waiting for the condition";

/// One call's deadline and cancel token
pub(crate) struct Poll<'a> {
    deadline: Instant,
    read_end: Instant, // Every opi-hub read of the call ends here
    timeout_ms: u64,
    cancel: &'a CancellationToken,
}

/// How a poll loop ended
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Polled<T> {
    Ended(T),
    TimedOut(T),
    Cancelled,
}

impl<'a> Poll<'a> {
    pub(super) fn new(timeout: Duration, cancel: &'a CancellationToken) -> Self {
        let now = Instant::now();
        Self {
            deadline: now + timeout,
            read_end: now + timeout.max(READ_FLOOR),
            timeout_ms: millis(timeout),
            cancel,
        }
    }

    /// Call with the deadline and read end it computed itself
    pub(super) fn ending(
        deadline: Instant,
        read_end: Instant,
        timeout: Duration,
        cancel: &'a CancellationToken,
    ) -> Self {
        Self {
            deadline,
            read_end,
            timeout_ms: millis(timeout),
            cancel,
        }
    }

    /// Call with a fresh `READ_FLOOR` read end and no time left to wait
    pub(super) fn renewed(&self) -> Self {
        let now = Instant::now();
        Self {
            deadline: now,
            read_end: now + READ_FLOOR,
            timeout_ms: self.timeout_ms,
            cancel: self.cancel,
        }
    }

    /// Poll started once the hub connection is up, None once cancelled
    ///
    /// Connect ends by `CONNECT_BOUND` plus the read window
    pub(super) async fn connected(
        hub: &Hub,
        timeout: Duration,
        cancel: &'a CancellationToken,
    ) -> Result<Option<Self>, Failure> {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let end = Instant::now() + CONNECT_BOUND + timeout.max(READ_FLOOR);
        tokio::select! {
            () = cancel.cancelled() => return Ok(None),
            connected = tokio::time::timeout_at(end, hub.connected()) => {
                connected.unwrap_or_else(|_| Err(timed_out(millis(timeout))))?;
            }
        }
        Ok(Some(Self::new(timeout, cancel)))
    }

    /// opi-hub read cut at read end, not sent once it has passed
    pub(super) fn read<T>(
        &self,
        read: impl Future<Output = Result<T, Failure>>,
    ) -> impl Future<Output = Result<T, Failure>> {
        cut_at(self.read_end, self.timeout_ms, read)
    }

    /// opi-hub wait cut at read end and raced with cancel, None once cancelled
    ///
    /// Cancel wins over a ready wait
    pub(super) async fn heard<T>(
        &self,
        wait: impl Future<Output = Result<T, Failure>>,
    ) -> Option<Result<T, Failure>> {
        raced(self.cancel, self.read(wait)).await
    }

    /// True once the call is cancelled, check before a hub call
    pub(super) fn cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Cancel token of call, for wait not cut at read end
    pub(super) fn cancel(&self) -> &'a CancellationToken {
        self.cancel
    }

    /// Deadline of the call
    pub(super) fn deadline(&self) -> Instant {
        self.deadline
    }

    /// End of every hub read of the call
    pub(super) fn read_end(&self) -> Instant {
        self.read_end
    }

    /// True once the deadline has passed
    pub(super) fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }

    /// Step now, then each `HALT_POLL` until it breaks or the call ends
    pub(super) async fn every<T, E, F, Fut>(&self, mut step: F) -> Result<Polled<T>, E>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<ControlFlow<T, T>, E>>,
    {
        loop {
            if self.cancelled() {
                return Ok(Polled::Cancelled);
            }
            let last = match step().await? {
                ControlFlow::Break(value) => return Ok(Polled::Ended(value)),
                ControlFlow::Continue(value) => value,
            };
            let left = self.deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(Polled::TimedOut(last));
            }
            tokio::select! {
                () = self.cancel.cancelled() => return Ok(Polled::Cancelled),
                () = tokio::time::sleep(HALT_POLL.min(left)) => {}
            }
        }
    }
}

/// opi-hub wait raced with the poll when there is one or else with cancel
pub(crate) async fn heard<T>(
    cancel: &CancellationToken,
    poll: Option<&Poll<'_>>,
    wait: impl Future<Output = Result<T, Failure>>,
) -> Result<Option<T>, Failure> {
    match poll {
        None => raced(cancel, wait).await.transpose(),
        Some(poll) => poll.heard(wait).await.transpose(),
    }
}

/// Reply to a cancelled call the client has dropped
pub(super) fn cancelled() -> Value {
    serde_json::json!({"cancelled": true})
}

/// New hub connection and the time it took, None once cancelled
///
/// Ends by `CONNECT_BOUND` plus `READ_FLOOR`, not at a read end
/// Caller moves its read end by that time
pub(super) async fn connect(
    hub: &Hub,
    timeout_ms: u64,
    cancel: &CancellationToken,
) -> Result<Option<(Client, Duration)>, Failure> {
    let start = Instant::now();
    let end = start + CONNECT_BOUND + READ_FLOOR;
    let connected = raced(cancel, cut_at(end, timeout_ms, hub.connect())).await;
    Ok(connected
        .transpose()?
        .map(|client| (client, start.elapsed())))
}

/// opi-hub read cut at its read end, not sent once it has passed
///
/// A cut is the `TimedOut` failure of the timeout
pub(super) async fn cut_at<T>(
    read_end: Instant,
    timeout_ms: u64,
    read: impl Future<Output = Result<T, Failure>>,
) -> Result<T, Failure> {
    if Instant::now() >= read_end {
        return Err(timed_out(timeout_ms));
    }
    tokio::time::timeout_at(read_end, read)
        .await
        .unwrap_or_else(|_| Err(timed_out(timeout_ms)))
}

/// A hub read, or the connect before it, cut at its end
fn timed_out(timeout_ms: u64) -> Failure {
    Failure::TimedOut {
        timeout_ms,
        floor_ms: millis(READ_FLOOR),
    }
}

/// An RTT read cut while the hub searched RAM for the block
pub(super) fn search_cut(timeout_ms: u64) -> Failure {
    timed_out(timeout_ms).noted(BLOCK_SEARCH)
}

/// Duration in whole milliseconds, the unit of a call timeout
pub(super) fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Status as a call answers it, short or whole
fn answered(status: &SessionStatus, detail: bool) -> Value {
    if detail {
        json(status)
    } else {
        short::session(status)
    }
}

/// Halt wait result
#[derive(Debug, Serialize)]
struct Waited {
    halted: bool,
    status: Value,
}

/// Wait for a halt, halted or the last status when it ends otherwise
pub(super) async fn wait_halt(
    hub: &Hub,
    pick: &Pick<'_>,
    arguments_: JsonObject,
    cancel: &CancellationToken,
    progress: &Progress,
) -> Result<Value, Failure> {
    let WaitArgs {
        session_id,
        timeout_ms,
        detail,
    } = arguments(arguments_)?;
    let timeout = timeout(timeout_ms)?;
    let Some(poll) = Poll::connected(hub, timeout, cancel).await? else {
        return Ok(cancelled());
    };
    progress.waiting(HALT_WAIT, millis(timeout));
    let Some(session_id) = pick.session_in(session_id, &poll).await? else {
        return Ok(cancelled());
    };
    let (halted, status) = match wait_stop(hub, &poll, session_id).await? {
        Polled::Ended(status) => (status.run_state == RunState::Halted, status),
        Polled::TimedOut(status) => (false, status),
        Polled::Cancelled => return Ok(cancelled()),
    };
    Ok(json(Waited {
        halted,
        status: answered(&status, detail),
    }))
}

/// Session status, the read cut at the read end of the call
pub(super) async fn read_status(
    hub: &Hub,
    poll: &Poll<'_>,
    session_id: SessionId,
) -> Result<SessionStatus, Failure> {
    poll.read(status(hub, session_id)).await
}

/// Status each `HALT_POLL` until the core stops moving or the call ends
///
/// A read cut after a status ends as timed out with that status
pub(super) async fn wait_stop(
    hub: &Hub,
    poll: &Poll<'_>,
    session_id: SessionId,
) -> Result<Polled<SessionStatus>, Failure> {
    // Last status read, the end when a later read is cut
    let held = Mutex::new(None);
    let held = &held;
    let polled = poll
        .every(|| async move {
            let status = read_status(hub, poll, session_id).await?;
            *locked(held) = Some(status.clone());
            Ok::<_, Failure>(if running(&status) {
                ControlFlow::Continue(status)
            } else {
                ControlFlow::Break(status)
            })
        })
        .await;
    match polled {
        Err(failure @ Failure::TimedOut { .. }) => match locked(held).take() {
            Some(status) => Ok(Polled::TimedOut(status)),
            None => Err(failure),
        },
        polled => polled,
    }
}

/// True when one breakpoint clear is tried after the failure
///
/// Connection up, noted or not, never a hub stop or key refusal
pub(super) fn clears_after(failure: &Failure) -> bool {
    match failure {
        Failure::Noted(failure, _) => clears_after(failure),
        failure => matches!(
            failure,
            Failure::Client(error)
                if !matches!(error, ClientError::HubStopped(_) | ClientError::Access(_))
        ),
    }
}

/// Run control or breakpoint call, nothing sent once cancelled
pub(super) async fn change(
    hub: &Hub,
    poll: &Poll<'_>,
    session_id: SessionId,
    breakpoint: u64,
    change: Change,
) -> Result<(), Stop> {
    let sent = hub
        .send_change(poll.cancel(), |client| async move {
            let session = client.session(session_id);
            match change {
                Change::Run => session.run().await,
                Change::Halt => session.halt(None).await,
                Change::Set => {
                    session
                        .set_breakpoint(breakpoint, BreakpointKind::Hardware)
                        .await
                }
                Change::Clear => session.clear_breakpoint(breakpoint).await,
            }
        })
        .await
        .map_err(|failure| hub.refused(failure, session_id))?;
    sent.map(drop).ok_or(Stop::Cancelled)
}

/// Core still moving, running or the hub recovering it
pub(super) fn running(status: &SessionStatus) -> bool {
    match status.run_state {
        RunState::Running | RunState::Recovering => true,
        RunState::Halted | RunState::Detached | RunState::LockedUp | RunState::Unknown(_) => false,
    }
}

/// Lock held by no panicking step, poison ignored
pub(super) fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Coarse halt lead in counts, 1 until a rising rate is known
fn lead(previous: Option<(u64, Instant)>, word: u64, started: Instant, now: Instant) -> u64 {
    let Some((earlier, then)) = previous else {
        return 1;
    };
    let elapsed = now.saturating_duration_since(then).as_millis();
    if elapsed == 0 {
        return 1;
    }
    // The reads stand in for the halt, which takes the same link
    let reads = now.saturating_duration_since(started).as_millis();
    let ahead = APPROACH_LEAD.as_millis().max(elapsed + reads);
    let rise = u128::from(word.saturating_sub(earlier));
    // Rounded up, a slow counter rises by only 1 or 2 per poll
    u64::try_from((rise * ahead).div_ceil(elapsed))
        .unwrap_or(u64::MAX)
        .max(1)
}

/// Why a run call stopped early
pub(super) enum Stop {
    Cancelled,
    Failed(Failure),
}

impl From<Failure> for Stop {
    fn from(failure: Failure) -> Self {
        Self::Failed(failure)
    }
}

/// Run control or breakpoint change
#[derive(Debug, Clone, Copy)]
pub(super) enum Change {
    Run,
    Halt,
    Set,
    Clear,
}

/// Last word read, value and its hex at the width
#[derive(Debug, Clone)]
struct Word {
    value: u64,
    hex: Option<String>,
}

/// Where a phase left the call
struct End {
    status: SessionStatus,
    word: Option<Word>,
    overshot: bool,
    cut: bool, // Ended by cut read, never met
}

impl End {
    fn new(status: SessionStatus, word: Option<Word>) -> Self {
        Self {
            status,
            word,
            overshot: false,
            cut: false,
        }
    }
}

/// Run until result
#[derive(Debug, Serialize)]
struct RanUntil {
    met: bool,
    overshot: bool,
    hits: u32,
    word: Option<String>,
    halted: bool,
    status: Value,
}

/// One run until call
struct RunUntil<'a> {
    hub: &'a Hub,
    poll: Poll<'a>,
    session_id: SessionId,
    breakpoint: u64,
    address: u64,
    width: AccessWidth,
    at_least: u64,
    breakpoint_set: AtomicBool, // Set by this call
    hits: AtomicU32,
    seen: Mutex<(Option<SessionStatus>, Option<Word>)>, // Last status and word read
    detail: bool,
}

/// Run until a word reaches a value, coarse polls then breakpoint hits
pub(super) async fn run_until(
    hub: &Hub,
    pick: &Pick<'_>,
    arguments_: JsonObject,
    cancel: &CancellationToken,
    progress: &Progress,
) -> Result<Value, Failure> {
    let RunUntilArgs {
        session_id,
        address: Address(breakpoint),
        until,
        timeout_ms,
        detail,
    } = arguments(arguments_)?;
    let Address(at_least) = until.at_least;
    let most = u64::MAX >> (64 - until.width.bits());
    if at_least > most {
        return Err(Failure::argument(
            "until.at_least",
            format!(
                "{at_least} is above {most}, the most a {}-bit word holds",
                until.width.bits()
            ),
        ));
    }
    let timeout = timeout(timeout_ms)?;
    let Some(poll) = Poll::connected(hub, timeout, cancel).await? else {
        return Ok(cancelled());
    };
    progress.waiting(CONDITION_WAIT, millis(timeout));
    let Some(session_id) = pick.session_in(session_id, &poll).await? else {
        return Ok(cancelled());
    };
    let call = RunUntil {
        hub,
        poll,
        session_id,
        breakpoint,
        address: until.address.0,
        width: until.width,
        at_least,
        breakpoint_set: AtomicBool::new(false),
        hits: AtomicU32::new(0),
        seen: Mutex::new((None, None)),
        detail,
    };
    let outcome = match call.start().await {
        Ok(end) => call.finish(end).await,
        Err(Stop::Failed(failure))
            if call.breakpoint_set.load(Ordering::Relaxed) && clears_after(&failure) =>
        {
            // Try one clear and keep the failure
            let _ = call.change(Change::Clear).await;
            Err(Stop::Failed(failure))
        }
        Err(Stop::Failed(failure @ Failure::TimedOut { .. })) => match call.seen() {
            Some(end) => call.finish(end).await,
            None => Err(Stop::Failed(failure)),
        },
        Err(stop) => Err(stop),
    };
    match outcome {
        Ok(reply) => Ok(reply),
        Err(Stop::Cancelled) => Ok(cancelled()),
        Err(Stop::Failed(failure)) => Err(failure),
    }
}

impl RunUntil<'_> {
    /// Session status, nothing sent once cancelled
    async fn status(&self) -> Result<SessionStatus, Stop> {
        if self.poll.cancelled() {
            return Err(Stop::Cancelled);
        }
        let status = read_status(self.hub, &self.poll, self.session_id).await?;
        locked(&self.seen).0 = Some(status.clone());
        Ok(status)
    }

    /// Word read little-endian at the width
    async fn word(&self) -> Result<Word, Stop> {
        if self.poll.cancelled() {
            return Err(Stop::Cancelled);
        }
        let (session_id, address, width) = (self.session_id, self.address, self.width);
        let length = usize::try_from(width.bytes()).unwrap_or(usize::MAX);
        let block = self
            .poll
            .read(async {
                self.hub
                    .run(|client| async move {
                        client
                            .session(session_id)
                            .read_memory(address, length, Some(width))
                            .await
                    })
                    .await
                    .map_err(|failure| self.hub.refused(failure, session_id))
            })
            .await?;
        let value = block
            .data
            .iter()
            .take(length)
            .rev()
            .fold(0_u64, |value, byte| value << 8 | u64::from(*byte));
        let hex = hex_words(&block.data, width).into_iter().next();
        let word = Word { value, hex };
        locked(&self.seen).1 = Some(word.clone());
        Ok(word)
    }

    /// End from last status and word read, None before any status
    fn seen(&self) -> Option<End> {
        let (status, word) = locked(&self.seen).clone();
        status.map(|status| End {
            cut: true,
            ..End::new(status, word)
        })
    }

    /// Run control or breakpoint call, nothing sent once cancelled
    async fn change(&self, change: Change) -> Result<(), Stop> {
        self::change(
            self.hub,
            &self.poll,
            self.session_id,
            self.breakpoint,
            change,
        )
        .await
    }

    /// Read start state as overshot, fine, coarse or ended
    async fn start(&self) -> Result<End, Stop> {
        let status = self.status().await?;
        match status.run_state {
            RunState::Halted => {
                let word = self.word().await?;
                if word.value >= self.at_least {
                    Ok(End {
                        overshot: true,
                        ..End::new(status, Some(word))
                    })
                } else if word.value + 1 == self.at_least {
                    self.fine(status, word).await
                } else if self.poll.expired() {
                    Ok(End::new(status, Some(word)))
                } else {
                    self.change(Change::Run).await?;
                    self.coarse(Some(word)).await
                }
            }
            RunState::Running | RunState::Recovering => self.coarse(None).await,
            RunState::Detached | RunState::LockedUp | RunState::Unknown(_) => {
                Ok(End::new(status, None))
            }
        }
    }

    /// Poll running word and halt within lead
    async fn coarse(&self, word: Option<Word>) -> Result<End, Stop> {
        // Last rate point and last word read
        let last = Mutex::new((None, word));
        let last = &last;
        let polled = self
            .poll
            .every(|| async move {
                let started = Instant::now();
                let status = self.status().await?;
                if status.run_state != RunState::Running {
                    let word = locked(last).1.clone();
                    let flow = if running(&status) {
                        ControlFlow::Continue
                    } else {
                        ControlFlow::Break
                    };
                    return Ok(flow((status, word, false)));
                }
                let word = self.word().await?;
                let now = Instant::now();
                let mut last = locked(last);
                let near = self.at_least.saturating_sub(word.value)
                    <= lead(last.0, word.value, started, now);
                *last = (Some((word.value, now)), Some(word.clone()));
                drop(last);
                let flow = if near {
                    ControlFlow::Break
                } else {
                    ControlFlow::Continue
                };
                Ok::<_, Stop>(flow((status, Some(word), near)))
            })
            .await?;
        match polled {
            Polled::Ended((_, _, true)) => {
                self.change(Change::Halt).await?;
                let status = self.status().await?;
                let word = self.word().await?;
                if status.run_state != RunState::Halted {
                    Ok(End::new(status, Some(word)))
                } else if word.value >= self.at_least {
                    Ok(End {
                        overshot: true,
                        ..End::new(status, Some(word))
                    })
                } else {
                    self.fine(status, word).await
                }
            }
            Polled::Ended((status, word, false)) | Polled::TimedOut((status, word, _)) => {
                Ok(End::new(status, word))
            }
            Polled::Cancelled => Err(Stop::Cancelled),
        }
    }

    /// Run breakpoint hits until word reached
    async fn fine(&self, status: SessionStatus, word: Word) -> Result<End, Stop> {
        let mut end = End::new(status, Some(word));
        // Nothing set or run past the deadline
        if self.poll.expired() {
            return Ok(end);
        }
        self.change(Change::Set).await?;
        self.breakpoint_set.store(true, Ordering::Relaxed);
        loop {
            // Nothing run past the deadline
            if self.poll.expired() {
                return Ok(end);
            }
            self.change(Change::Run).await?;
            let status = match wait_stop(self.hub, &self.poll, self.session_id).await? {
                Polled::Ended(status) => status,
                Polled::TimedOut(status) => return Ok(End { status, ..end }),
                Polled::Cancelled => return Err(Stop::Cancelled),
            };
            locked(&self.seen).0 = Some(status.clone());
            let hit = status.run_state == RunState::Halted
                && status.stop_reason == Some(Lenient::Known(StopReason::Breakpoint));
            end.status = status;
            if !hit {
                return Ok(end);
            }
            self.hits.fetch_add(1, Ordering::Relaxed);
            let word = self.word().await?;
            let reached = word.value >= self.at_least;
            end.word = Some(word);
            if reached {
                return Ok(end);
            }
        }
    }

    /// Clear set breakpoint and build reply
    async fn finish(&self, end: End) -> Result<Value, Stop> {
        if self.breakpoint_set.load(Ordering::Relaxed) {
            self.change(Change::Clear).await?;
        }
        let value = end.word.as_ref().map(|word| word.value);
        Ok(json(RanUntil {
            met: !end.overshot && !end.cut && value.is_some_and(|value| value >= self.at_least),
            overshot: end.overshot,
            hits: self.hits.load(Ordering::Relaxed),
            word: end.word.and_then(|word| word.hex),
            halted: end.status.run_state == RunState::Halted,
            status: answered(&end.status, self.detail),
        }))
    }
}

#[cfg(test)]
pub(crate) mod tests;
