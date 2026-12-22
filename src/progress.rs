//! Progress notifications of one tool call, sent only when asked for

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use opi_protocol::{FlashProgressParams, FlashProgressStage};
use rmcp::RoleServer;
use rmcp::model::{ProgressNotificationParam, ProgressToken};
use rmcp::service::{Peer, RequestContext};
use tokio::sync::Notify;
use tokio::time::Instant;

#[cfg(test)]
mod tests;

/// Least time between two timed notifications of one call
///
/// 2.5 status polls, so a wait reports no faster than it looks
pub(crate) const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// Values of one notification
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Report {
    pub(crate) progress: u64,
    pub(crate) total: u64,
    pub(crate) message: String,
}

/// What the call is doing now
#[derive(Debug)]
enum Phase {
    /// Elapsed time against the timeout of the call
    Wait {
        message: &'static str,
        start: Instant,
        timeout_ms: u64,
    },
    /// One stage of one flash operation
    Flash {
        stage: FlashProgressStage,
        operation: u64,
        done: u64,
        total: u64,
    },
}

/// Progress of one call as one number that only rises
///
/// Each phase counts on top of the highest value before it
#[derive(Debug, Default)]
pub(crate) struct State {
    phase: Option<Phase>,
    // Highest value before the phase started
    base: u64,
    // Highest value any report reached
    high: u64,
    // Progress of the last report handed out
    sent: u64,
    // Reports at their total, kept until handed out
    finals: VecDeque<Report>,
}

impl State {
    /// Start a wait phase at now
    pub(crate) fn wait(&mut self, message: &'static str, timeout_ms: u64, now: Instant) {
        self.base = self.high;
        self.phase = Some(Phase::Wait {
            message,
            start: now,
            timeout_ms,
        });
    }

    /// Record a flash report, true when it is at its total and raises
    ///
    /// A new stage, operation or total, or fewer bytes, starts a phase
    pub(crate) fn flash(&mut self, report: &FlashProgressParams) -> bool {
        let continues = matches!(
            &self.phase,
            Some(Phase::Flash { stage, operation, done, total })
                if *stage == report.stage
                    && *operation == report.operation_id
                    && *total == report.total_bytes
                    && *done <= report.bytes_done
        );
        if !continues {
            self.base = self.high;
        }
        let done = report.bytes_done.min(report.total_bytes);
        self.phase = Some(Phase::Flash {
            stage: report.stage.clone(),
            operation: report.operation_id,
            done,
            total: report.total_bytes,
        });
        let progress = self.base.saturating_add(done);
        let raises = progress > self.high;
        self.high = self.high.max(progress);
        let at_total = raises && done == report.total_bytes;
        if at_total {
            self.finals.push_back(Report {
                progress,
                total: progress,
                message: flash_message(&report.stage),
            });
        }
        at_total
    }

    /// Oldest kept report at its total that still raises
    pub(crate) fn due(&mut self) -> Option<Report> {
        while let Some(report) = self.finals.pop_front() {
            if report.progress > self.sent {
                self.sent = report.progress;
                return Some(report);
            }
        }
        None
    }

    /// Report to send now, None when nothing raises the last one
    pub(crate) fn next(&mut self, now: Instant) -> Option<Report> {
        if let Some(report) = self.due() {
            return Some(report);
        }
        let (value, total, message) = match self.phase.as_ref()? {
            Phase::Wait {
                message,
                start,
                timeout_ms,
            } => {
                let elapsed = now.saturating_duration_since(*start).as_millis();
                // Never past the timeout, so the value fits
                let waited = u64::try_from(elapsed).map_or(*timeout_ms, |ms| ms.min(*timeout_ms));
                (waited, *timeout_ms, (*message).to_owned())
            }
            Phase::Flash {
                stage, done, total, ..
            } => (*done, *total, flash_message(stage)),
        };
        let progress = self.base.saturating_add(value);
        self.high = self.high.max(progress);
        if progress <= self.sent {
            return None;
        }
        self.sent = progress;
        Some(Report {
            progress,
            total: self.base.saturating_add(total),
            message,
        })
    }
}

fn flash_message(stage: &FlashProgressStage) -> String {
    format!("flash: {}", stage.as_str())
}

/// Where the notifications of a call go
#[derive(Debug)]
struct Sink {
    peer: Peer<RoleServer>,
    token: ProgressToken,
}

impl Sink {
    /// Send one notification, a client that is gone is not an error
    async fn send(&self, report: Report) {
        let notification =
            ProgressNotificationParam::new(self.token.clone(), number(report.progress))
                .with_total(number(report.total))
                .with_message(report.message);
        let _ = self.peer.notify_progress(notification).await;
    }
}

/// JSON number of a count, exact below 2^53
#[expect(
    clippy::cast_precision_loss,
    reason = "MCP progress is a JSON number, counts stay far below 2^53"
)]
fn number(count: u64) -> f64 {
    count as f64
}

/// Why the sender woke
enum Wake<T> {
    Ended(T),
    Sent,
    Tick,
    Due,
}

/// A send in flight
type Sending<'a> = Option<Pin<Box<dyn Future<Output = ()> + Send + 'a>>>;

/// Ends when the send in flight ends, never with none
async fn flight(sending: &mut Sending<'_>) {
    match sending {
        Some(send) => send.await,
        None => std::future::pending().await,
    }
}

/// Progress handle of one tool call
///
/// Without a progress token in the request it sends nothing
#[derive(Debug)]
pub(crate) struct Progress {
    sink: Option<Sink>,
    state: Mutex<State>,
    // Wakes the sender for a report at its total
    due: Notify,
}

impl Progress {
    /// Handle for the request, sending only if it carries a token
    pub(crate) fn of(context: &RequestContext<RoleServer>) -> Self {
        let sink = context.meta.get_progress_token().map(|token| Sink {
            peer: context.peer.clone(),
            token,
        });
        Self {
            sink,
            state: Mutex::default(),
            due: Notify::new(),
        }
    }

    /// Handle that sends nothing, for a call with no request
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn off() -> Self {
        Self {
            sink: None,
            state: Mutex::default(),
            due: Notify::new(),
        }
    }

    /// True when the request asked for progress
    pub(crate) fn wanted(&self) -> bool {
        self.sink.is_some()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The wait of the call starts now, its timeout in ms
    pub(crate) fn waiting(&self, message: &'static str, timeout_ms: u64) {
        if self.wanted() {
            self.state().wait(message, timeout_ms, Instant::now());
        }
    }

    /// A flash report of an operation this call sent arrived
    pub(crate) fn flashed(&self, report: &FlashProgressParams) {
        if self.wanted() && self.state().flash(report) {
            self.due.notify_one();
        }
    }

    /// Run the call, sending its progress until it ends
    ///
    /// Every send ends before this returns, so none follows the result
    pub(crate) async fn during<T>(&self, call: impl Future<Output = T>) -> T {
        let Some(sink) = &self.sink else {
            return call.await;
        };
        tokio::pin!(call);
        let timer = tokio::time::sleep(PROGRESS_INTERVAL);
        tokio::pin!(timer);
        let mut sending: Sending<'_> = None;
        loop {
            let idle = sending.is_none();
            let wake = tokio::select! {
                output = &mut call => Wake::Ended(output),
                () = flight(&mut sending) => Wake::Sent,
                () = &mut timer, if idle => Wake::Tick,
                () = self.due.notified(), if idle => Wake::Due,
            };
            let report = match wake {
                Wake::Ended(output) => {
                    if let Some(send) = sending {
                        send.await;
                    }
                    // A report at its total that came with the result
                    loop {
                        let Some(report) = self.state().due() else {
                            break;
                        };
                        sink.send(report).await;
                    }
                    return output;
                }
                Wake::Tick => {
                    timer.as_mut().reset(Instant::now() + PROGRESS_INTERVAL);
                    self.state().next(Instant::now())
                }
                // After a send too: two reports at their totals share one wake
                Wake::Sent | Wake::Due => self.state().due(),
            };
            sending = report.map(|report| Box::pin(sink.send(report)) as _);
        }
    }
}
