//! Run until a text shows on RTT: start offset, run, read and poll

mod search;

use std::sync::Arc;
use std::time::Duration;

pub(super) use search::Search;

use opi_protocol::{
    Lenient, MAX_RTT_READ_BYTES, RttFrom, RttFromWord, RttReadLimit, RttReadParams, RttStopped,
    RttText, RttWaitMs, RunState, SessionId, SessionStatus,
};
use rmcp::model::JsonObject;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::address::Address;
use super::pick::{Pick, session_schema};
use super::poll::{
    Change, Poll, RAN, Stop, cancelled, change, millis, read_status, running, status_after_halt,
    status_now,
};
use super::reader::{self, Connection, Cut, Opened, RttReader, RttReading};
use super::rtt::{Floor, check_max_bytes, default_read_bytes, left_until, max_bytes_schema, plan};
use super::run_to::no_run;
use super::stop::status_info;
use super::{HALT_POLL, arguments, json, timeout, timeout_schema};
use crate::failure::{Failure, block_search_cut};
use crate::hub::{Hub, RttLast};
use crate::progress::Progress;
use crate::state::{self, state_step};
use search::Found;

/// Progress message of a wait for text
pub(super) const TEXT_WAIT: &str = "waiting for the text";

/// Longest wait after a halt for opi-hub to have read all text
///
/// On a core halted at boot, before opi-hub has found the RTT
/// block, opi-hub tries the first block address it knows on the
/// first status poll after it knows of the halt and the next one a
/// halted poll later (`HALTED_STATUS_POLL_INTERVAL`, 1 s, opi-hub
/// rpc/operation.rs), so 1.5 s covers two addresses
///
/// With the block known and a 100 ms hub tick, the longest measured
/// was 101 ms after a halt while running and 233 ms after a halt
/// right after the start, with 8 calls at once
const HALT_TEXT_WAIT: Duration = Duration::from_millis(1500);

/// Summary tail when a halt is answered before opi-hub read all text
const HALT_TEXT_UNREAD: &str = "; opi-hub has not said that it read all text printed before the halt: \
     opi_rtt_read on the same channel gives any later lines";

/// Wait of one read after a halt, a chosen value, not measured
const HALT_TEXT_POLL: Duration = Duration::from_millis(20);

/// Most bytes of the text to wait for
pub(super) const MAX_TEXT_BYTES: usize = 256;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RunToTextArgs {
    #[serde(default)]
    #[schemars(schema_with = "session_schema")]
    session_id: Option<SessionId>,
    #[schemars(schema_with = "text_schema")]
    text: String,
    /// Up channel number
    #[serde(default)]
    channel: u32,
    /// `_SEGGER_RTT` address from `opi_elf_symbols`, a number or 0x hex
    #[serde(default)]
    control_block: Option<Address>,
    #[serde(default = "default_read_bytes")]
    #[schemars(schema_with = "max_bytes_schema")]
    max_bytes: usize,
    #[schemars(schema_with = "timeout_schema")]
    timeout_ms: u64,
    /// Halt the core on the match, true when left out
    #[serde(default = "halt_default")]
    halt: bool,
}

fn halt_default() -> bool {
    true
}

pub(super) fn text_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "string",
        "description": format!("Plain text to wait for, 1 to {MAX_TEXT_BYTES} bytes"),
    })
}

/// Checked text from 1 to `MAX_TEXT_BYTES` bytes
pub(super) fn check_text(text: &str) -> Result<(), Failure> {
    if (1..=MAX_TEXT_BYTES).contains(&text.len()) {
        Ok(())
    } else {
        Err(Failure::argument(
            "text",
            format!("{} bytes is not from 1 to {MAX_TEXT_BYTES}", text.len()),
        ))
    }
}

/// Next read and its start offset from the cursor or first
fn read_start(last: Option<RttLast>, first: RttFrom) -> (RttFrom, Option<u64>) {
    match (last, first) {
        (Some(last), _) => (RttFrom::Offset(last.next), Some(last.next)),
        (None, RttFrom::Offset(offset)) => (first, Some(offset)),
        (None, RttFrom::Word(_)) => (first, None),
    }
}

/// How the call ended
pub(super) enum End {
    /// Text seen, with the stop status or the read receipt, never both
    Found(Found, Option<SessionStatus>, Option<Instant>),
    /// Core stopped moving first
    Stopped(SessionStatus),
    /// Deadline or a read cut, no status with it
    TimedOut,
    /// Start state neither halted nor running, nothing read or sent
    NotStarted(SessionStatus),
    /// Another call held the channel the whole time
    Busy,
    /// Deadline passed before the run
    NoRun,
    /// Halted start read cut during the RTT block search, nothing run
    Searched,
    /// Failure after text was read, the ms to it and the stop seen before it
    Failed(Failure, u64, Option<SessionStatus>),
}

/// End of a call cut before the run, the target left as it was
fn cut_before_run(halted: bool) -> End {
    if halted { End::NoRun } else { End::TimedOut }
}

/// One run to text call
pub(super) struct RunToText<'a> {
    hub: &'a Hub,
    poll: Poll<'a>,
    session_id: SessionId,
    channel: u32,
    control_block: Option<u64>,
    timeout_ms: u64,
    cancel: &'a CancellationToken,
    started: Instant,
    halt: bool,
    running_hint: &'static str, // Summary end when seen and running on
}

/// Run until the text shows on RTT, answer with it
pub(super) async fn run_to_text(
    hub: &Hub,
    pick: &Pick<'_>,
    arguments_: JsonObject,
    cancel: &CancellationToken,
    progress: &Progress,
) -> Result<Value, Failure> {
    let RunToTextArgs {
        session_id,
        text,
        channel,
        control_block,
        max_bytes,
        timeout_ms,
        halt,
    } = arguments(arguments_)?;
    let timeout = timeout(timeout_ms)?;
    check_max_bytes(max_bytes)?;
    check_text(&text)?;
    let Some(poll) = Poll::connected(hub, timeout, cancel).await? else {
        return Ok(cancelled());
    };
    progress.waiting(TEXT_WAIT, millis(timeout));
    let picked = pick.session_before_a_read(session_id, &poll).await?;
    let Some(session_id) = picked else {
        return Ok(cancelled());
    };
    let call = RunToText::new(
        hub,
        poll,
        session_id,
        channel,
        control_block.map(|Address(address)| address),
        timeout_ms,
        cancel,
    )
    .with_halt(halt);
    call.started(Search::new(text, max_bytes)).await
}

impl<'a> RunToText<'a> {
    /// Call in the read window of the poll
    pub(super) fn new(
        hub: &'a Hub,
        poll: Poll<'a>,
        session_id: SessionId,
        channel: u32,
        control_block: Option<u64>,
        timeout_ms: u64,
        cancel: &'a CancellationToken,
    ) -> Self {
        Self {
            hub,
            poll,
            session_id,
            channel,
            control_block,
            timeout_ms,
            cancel,
            started: Instant::now(),
            halt: false,
            running_hint: "",
        }
    }

    /// The call halts the core on a match seen running
    pub(super) fn with_halt(self, halt: bool) -> Self {
        Self { halt, ..self }
    }

    /// Summary end when the text was seen and the core read as running
    pub(super) fn with_running_hint(self, running_hint: &'static str) -> Self {
        Self {
            running_hint,
            ..self
        }
    }

    async fn started(&self, mut search: Search) -> Result<Value, Failure> {
        let start = read_status(self.hub, &self.poll, self.session_id).await?;
        let halted = match start.run_state {
            RunState::Halted => true,
            RunState::Running | RunState::NotRead => false,
            RunState::Recovering
            | RunState::Detached
            | RunState::LockedUp
            | RunState::Unknown(_) => {
                let reader = self.hub.rtt_reader(self.session_id, self.channel);
                return self
                    .reply(End::NotStarted(start), &search, reader.last(), false, None)
                    .await;
            }
        };
        let reader = self.hub.rtt_reader(self.session_id, self.channel);
        let mut reading = match reader::open(
            &reader,
            self.poll.deadline(),
            self.poll.read_end(),
            self.control_block,
            self.cancel,
        )
        .await
        {
            Opened::Held(reading) => reading,
            Opened::Busy => {
                return self
                    .reply(End::Busy, &search, reader.last(), halted, None)
                    .await;
            }
            // Cut block change, nothing run and target left as it was
            Opened::Cut => {
                let end = cut_before_run(halted);
                return self.reply(end, &search, reader.last(), halted, None).await;
            }
            Opened::Cancelled => return Ok(cancelled()),
        };
        let end = self.wait(&mut reading, &mut search, halted).await;
        self.finish(&reader, reading, &search, end, halted).await
    }

    /// Keep cursor, release reading, halt a match seen running, then answer
    pub(super) async fn finish(
        &self,
        reader: &Arc<RttReader>,
        reading: RttReading<'_>,
        search: &Search,
        end: Result<End, Stop>,
        halted: bool,
    ) -> Result<Value, Failure> {
        let end = match end {
            // Nothing to halt for a dropped client
            Ok(End::Found(_, _, Some(_))) if self.halt && self.poll.cancelled() => {
                Err(Stop::Cancelled)
            }
            end => end,
        };
        let end = match end {
            Ok(end) => end,
            Err(stop) => {
                reading.end(self.hub).await;
                return match stop {
                    Stop::Cancelled => Ok(cancelled()),
                    Stop::Failed(failure) => Err(self.without_text(failure)),
                };
            }
        };
        let kept = match &end {
            End::Found(found, ..) => search.last.map(|last| RttLast {
                next: found.next,
                ..last
            }),
            End::Stopped(_)
            | End::TimedOut
            | End::NotStarted(_)
            | End::Busy
            | End::NoRun
            | End::Searched
            | End::Failed(..) => search.last,
        };
        if let Some(kept) = kept {
            reading.keep(kept);
        }
        reading.end(self.hub).await;
        let last = kept.or_else(|| reader.last());
        let (found, seen) = match end {
            End::Found(found, None, Some(seen)) if self.halt => (found, seen),
            end => {
                let answer = self.reply(end, search, last, halted, None).await;
                return answer.map_err(|failure| self.without_text(failure));
            }
        };
        let members = found_members(true, found.text.clone(), found.skipped, search, last);
        match change(self.hub, &self.poll, self.session_id, 0, Change::Halt).await {
            Ok(()) => {}
            Err(Stop::Cancelled) => return Ok(cancelled()),
            Err(Stop::Failed(failure)) => return Err(failure.after_match(members, None)),
        }
        let halt_ms = u64::try_from(seen.elapsed().as_millis()).unwrap_or(u64::MAX);
        let answer = match status_after_halt(self.hub, &self.poll, self.session_id).await {
            None => return Ok(cancelled()),
            Some(Ok(status)) => {
                let end = End::Found(found, Some(status), None);
                self.reply(end, search, last, halted, Some(halt_ms)).await
            }
            Some(Err(failure)) => Err(failure),
        };
        answer.map_err(|failure| failure.after_match(members, Some(halt_ms)))
    }

    /// Failure with no text to answer with, naming a run by this call
    fn without_text(&self, failure: Failure) -> Failure {
        if self.poll.ran() {
            failure.with_core(RAN.to_owned()).after_run()
        } else {
            failure
        }
    }

    /// Start offset, the run of a halted start, then read and poll to an end
    async fn wait(
        &self,
        reading: &mut RttReading<'_>,
        search: &mut Search,
        halted: bool,
    ) -> Result<End, Stop> {
        let latest = self.params(RttFrom::Word(RttFromWord::Latest), wait_now(), whole_read());
        // A cut start read ran nothing
        let reply = match self.read(reading, latest).await {
            Ok(Some(reply)) => reply,
            Ok(None) => return Ok(cut_before_run(halted)),
            Err(Stop::Failed(Failure::Searching { .. })) if halted => return Ok(End::Searched),
            Err(Stop::Failed(Failure::TimedOut { .. })) if halted => return Ok(End::NoRun),
            Err(stop) => return Err(stop),
        };
        if let Some(found) = search.add(&reply, None) {
            // A halted start ran nothing
            return Ok(End::Found(found, None, (!halted).then(Instant::now)));
        }
        if halted {
            // Nothing run past the deadline
            if self.poll.expired() {
                return Ok(End::NoRun);
            }
            let run = Instant::now();
            change(self.hub, &self.poll, self.session_id, 0, Change::Run).await?;
            // No window cuts the run, so its time is not in the window
            self.poll.move_by(run.elapsed());
        }
        let latest = RttFrom::Word(RttFromWord::Latest);
        self.wait_running(reading, search, latest, Floor::None)
            .await
    }

    /// Read and poll a running target to an end
    ///
    ///   first: read used before any reply
    /// Text below the floor is never searched
    /// A failure after text was read is an end with that text
    pub(super) async fn wait_running(
        &self,
        reading: &mut RttReading<'_>,
        search: &mut Search,
        first: RttFrom,
        floor: Floor,
    ) -> Result<End, Stop> {
        match self.watch(reading, search, first, floor).await {
            Err(Stop::Failed(failure)) => self.failed(search, failure, None).map_err(Stop::Failed),
            end => end,
        }
    }

    /// End of a failed read, the failure itself with no text to answer
    fn failed(
        &self,
        search: &Search,
        failure: Failure,
        stopped: Option<SessionStatus>,
    ) -> Result<End, Failure> {
        if search.kept().0.is_empty() {
            return Err(failure);
        }
        let ms = millis(self.started.elapsed());
        Ok(End::Failed(failure, ms, stopped))
    }

    async fn watch(
        &self,
        reading: &mut RttReading<'_>,
        search: &mut Search,
        first: RttFrom,
        mut floor: Floor,
    ) -> Result<End, Stop> {
        let mut polled = Instant::now();
        let mut answered = false;
        loop {
            let left = left_until(self.poll.deadline(), answered);
            let Some(plan) = plan(left.min(HALT_POLL), 0, MAX_RTT_READ_BYTES, None) else {
                return Ok(End::TimedOut);
            };
            let Some((reply, start)) = self
                .read_on(reading, search, first, plan.wait, plan.max_bytes)
                .await?
            else {
                return Ok(End::TimedOut);
            };
            answered = true;
            if let Some(epoch) = floor.settle(reading) {
                search.floor(epoch);
            }
            if let Some(found) = search.add(&reply, start) {
                return Ok(End::Found(found, None, Some(Instant::now())));
            }
            if self.poll.expired() {
                return Ok(End::TimedOut);
            }
            if polled.elapsed() < HALT_POLL {
                continue;
            }
            if self.poll.cancelled() {
                return Err(Stop::Cancelled);
            }
            let status = match read_status(self.hub, &self.poll, self.session_id).await {
                Ok(status) => status,
                Err(Failure::TimedOut { .. }) => return Ok(End::TimedOut),
                Err(failure) => return Err(Stop::Failed(failure)),
            };
            polled = Instant::now();
            if running(&status) {
                continue;
            }
            let end = self
                .read_stopped(reading, search, first, status.clone(), polled)
                .await;
            return match end {
                Err(Stop::Failed(failure)) => self
                    .failed(search, failure, Some(status))
                    .map_err(Stop::Failed),
                end => end,
            };
        }
    }

    /// Read what opi-hub has after a stop, on a halt until it has all text
    async fn read_stopped(
        &self,
        reading: &mut RttReading<'_>,
        search: &mut Search,
        first: RttFrom,
        status: SessionStatus,
        seen: Instant,
    ) -> Result<End, Stop> {
        let end = self.poll.deadline().min(seen + HALT_TEXT_WAIT);
        let mut wait = wait_now();
        // True when the wait ends before opi-hub said it read all text
        let unread = loop {
            let Some((reply, start)) = self
                .read_on(reading, search, first, wait, whole_read())
                .await?
            else {
                break status.run_state == RunState::Halted;
            };
            if let Some(found) = search.add(&reply, start) {
                return Ok(End::Found(found, Some(status), None));
            }
            // A reply cut at its size or an epoch leaves text in opi-hub
            let whole = matches!(reply.stopped, Lenient::Known(RttStopped::Timeout));
            if status.run_state != RunState::Halted || (whole && reply.read_halt_seq.is_some()) {
                break false;
            }
            let left = end.saturating_duration_since(Instant::now());
            let Some(plan) = plan(left.min(HALT_TEXT_POLL), 0, MAX_RTT_READ_BYTES, None) else {
                break true;
            };
            wait = plan.wait;
        };
        search.halt_text_unread = unread;
        Ok(End::Stopped(status))
    }

    /// One read from the cursor, with the offset it asked from
    async fn read_on(
        &self,
        reading: &mut RttReading<'_>,
        search: &Search,
        first: RttFrom,
        wait: RttWaitMs,
        max_bytes: RttReadLimit,
    ) -> Result<Option<(RttText, Option<u64>)>, Stop> {
        let (from, start) = read_start(search.last, first);
        let reply = self
            .read(reading, self.params(from, wait, max_bytes))
            .await?;
        Ok(reply.map(|reply| (reply, start)))
    }

    /// One read cut at the read end, None when cut (the reading closed)
    ///
    /// A cut before opi-hub had the read is a failure
    async fn read(
        &self,
        reading: &mut RttReading<'_>,
        params: RttReadParams,
    ) -> Result<Option<RttText>, Stop> {
        // Closed on a cut, so a late reply never lands on the next read
        let mut cut = Cut {
            at: self.poll.read_end(),
            deadline: self.poll.deadline(),
            timeout_ms: self.timeout_ms,
            then: Connection::Close,
        };
        let read_end = cut.at;
        let read = reading.read(self.hub, params, &mut cut, self.cancel).await;
        self.poll.move_by(cut.at - read_end);
        match read {
            Ok(Some(reply)) => Ok(Some(reply)),
            Ok(None) => Err(Stop::Cancelled),
            Err(cut @ Failure::TimedOut { .. }) => match reading.unsent(cut) {
                Some(cut) => Err(Stop::Failed(cut)),
                None => Ok(None),
            },
            Err(failure) => Err(Stop::Failed(failure)),
        }
    }

    fn params(&self, from: RttFrom, wait: RttWaitMs, max_bytes: RttReadLimit) -> RttReadParams {
        RttReadParams {
            session_id: self.session_id,
            channel: self.channel,
            from,
            max_bytes,
            wait_ms: wait,
            idle_ms: None,
            raw: false,
        }
    }

    /// Tool answer of an end, cursor and flags from last
    ///
    /// Time from match to halt when this call halted
    async fn reply(
        &self,
        end: End,
        search: &Search,
        last: Option<RttLast>,
        halted: bool,
        halt_ms: Option<u64>,
    ) -> Result<Value, Failure> {
        let quoted = Value::from(search.needle.as_str()).to_string();
        let (found, (text, skipped)) = match &end {
            End::Found(found, ..) => (true, (found.text.clone(), found.skipped)),
            End::Stopped(_) | End::TimedOut | End::Failed(..) => (false, search.kept()),
            End::NotStarted(_) | End::Busy | End::NoRun | End::Searched => {
                (false, (String::new(), 0))
            }
        };
        // These ends carry no status
        let now = match &end {
            End::Found(_, None, _) | End::TimedOut | End::Busy => {
                let read = status_now(self.hub, &self.poll, self.session_id);
                match Box::pin(read).await {
                    Ok(status) => status.map(|status| status.run_state),
                    Err(_) => return Ok(cancelled()),
                }
            }
            _ => None,
        };
        let state = state_step(now.as_ref(), true);
        let mut reply = Map::new();
        let stop = match &end {
            End::Found(_, Some(status), _) | End::Stopped(status) | End::NotStarted(status) => {
                let info = status_info(self.hub, self.session_id, status, None, self.cancel);
                match info.await {
                    Ok(Some((info, _))) => reply.extend(info),
                    Ok(None) => return Ok(cancelled()),
                    // Text taken is answered, after a halt by this call the caller adds it
                    Err(failure) if halt_ms.is_none() && (!text.is_empty() || skipped > 0) => {
                        reply.extend(stop_unread(status, &failure));
                    }
                    Err(failure) => return Err(failure),
                }
                reply
                    .get("summary")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            }
            End::Found(_, None, _)
            | End::TimedOut
            | End::Busy
            | End::NoRun
            | End::Searched
            | End::Failed(..) => None,
        };
        let summary = match (&end, stop) {
            (End::Found(..), Some(stop)) => format!("{quoted} seen; {stop}"),
            (End::Found(..), None) => {
                let hint = if now == Some(RunState::Running) {
                    self.running_hint
                } else {
                    ""
                };
                format!("{quoted} seen; {state}{hint}")
            }
            // status_info always sets the summary of a status
            (End::Stopped(_) | End::NotStarted(_), stop) => {
                halt_tail(stop.unwrap_or_else(|| unreachable!()), search)
            }
            (End::TimedOut, _) => {
                format!("{quoted} not seen after {} ms; {state}", self.timeout_ms)
            }
            (End::Busy, _) => format!(
                "{quoted} not seen: channel {} was read by another call for {} ms; nothing was run; \
                 target {}; call again when that read has ended",
                self.channel, self.timeout_ms, state.words
            ),
            (End::NoRun, _) => no_run(self.timeout_ms),
            (End::Searched, _) => block_search_cut(self.timeout_ms),
            (End::Failed(failure, ms, stopped), _) => {
                let cause = if failure.disconnected() {
                    "the connection to opi-hub was lost"
                } else {
                    "the read failed"
                };
                let read = stopped.as_ref().map(|status| &status.run_state);
                let target = state_step(read, true);
                format!("{quoted} not seen: {cause} after {ms} ms; {target}")
            }
        };
        match end {
            End::TimedOut | End::Busy => {
                let halted = now.as_ref().and_then(state::halted);
                reply.insert("halted".into(), halted.into());
            }
            End::NoRun | End::Searched => {
                reply.insert("halted".into(), halted.into());
            }
            End::Failed(failure, _, stopped) => {
                let halted = stopped.and_then(|status| state::halted(&status.run_state));
                reply.insert("halted".into(), halted.into());
                reply.insert("ended_by".into(), Value::from(failure.message()));
            }
            End::Found(..) | End::Stopped(_) | End::NotStarted(_) => {}
        }
        reply.extend(found_members(found, text, skipped, search, last));
        if let Some(halt_ms) = halt_ms {
            reply.insert("halt_ms".into(), Value::from(halt_ms));
        }
        reply.insert("summary".into(), Value::from(summary));
        Ok(Value::Object(reply))
    }
}

/// Stop summary, with the unread tail when the halt wait gave up
fn halt_tail(stop: String, search: &Search) -> String {
    if search.halt_text_unread {
        format!("{stop}{HALT_TEXT_UNREAD}")
    } else {
        stop
    }
}

/// Stop members of an answer whose pc read failed
fn stop_unread(status: &SessionStatus, failure: &Failure) -> Map<String, Value> {
    let stop_reason = json(&status.stop_reason);
    let summary = match stop_reason.as_str() {
        Some(reason) => format!("halted ({reason}), the pc read failed"),
        None => "halted, the pc read failed".to_owned(),
    };
    Map::from_iter([
        (
            "halted".to_owned(),
            Value::Bool(status.run_state == RunState::Halted),
        ),
        ("stop_reason".to_owned(), stop_reason),
        ("ended_by".to_owned(), Value::from(failure.message())),
        ("summary".to_owned(), Value::from(summary)),
    ])
}

/// Text members of an answer, cursor and flags from last
fn found_members(
    found: bool,
    text: String,
    skipped: u64,
    search: &Search,
    last: Option<RttLast>,
) -> Map<String, Value> {
    let mut members = Map::new();
    members.insert("found".into(), Value::Bool(found));
    members.insert("text".into(), Value::from(text));
    members.insert("skipped".into(), Value::from(skipped));
    members.insert("next".into(), Value::from(last.map(|last| last.next)));
    members.insert("lost".into(), Value::from(search.lost));
    members.insert("epoch".into(), Value::from(last.map(|last| last.epoch)));
    members.insert(
        "attached".into(),
        Value::from(last.map(|last| last.attached)),
    );
    members
}

/// Read wait that takes what opi-hub has now
fn wait_now() -> RttWaitMs {
    RttWaitMs::default()
}

/// Read limit of a read that takes all opi-hub has
fn whole_read() -> RttReadLimit {
    // The protocol most is always a valid limit
    RttReadLimit::new(MAX_RTT_READ_BYTES).unwrap_or_else(|_| unreachable!())
}

/// Settings line of the fuzz entry with the tool arguments
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FuzzSettings {
    text: String,
    pub(crate) max_bytes: usize,
    // Required and null for every epoch
    #[serde(deserialize_with = "Option::deserialize")]
    pub(crate) floor: Option<u64>,
    // Required and null for a word read
    #[serde(deserialize_with = "Option::deserialize")]
    pub(crate) start: Option<u64>,
}

#[cfg(any(test, feature = "test-support"))]
impl FuzzSettings {
    /// Settings of a line or None when it or the tools refuse it
    pub(crate) fn checked(line: &str) -> Option<Self> {
        let settings: Self = serde_json::from_str(line).ok()?;
        check_text(&settings.text).ok()?;
        check_max_bytes(settings.max_bytes).ok()?;
        Some(settings)
    }
}

/// Found flag and answer of replies as the text tools search them
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn search_for_fuzzing(replies: &[RttText], settings: &FuzzSettings) -> (bool, String) {
    let mut search = Search::new(settings.text.clone(), settings.max_bytes);
    if let Some(epoch) = settings.floor {
        search.floor(epoch);
    }
    let first = settings
        .start
        .map_or(RttFrom::Word(RttFromWord::Latest), RttFrom::Offset);
    for reply in replies {
        let (_, start) = read_start(search.last, first);
        if let Some(found) = search.add(reply, start) {
            return (true, found.text);
        }
    }
    (false, search.kept().0)
}

#[cfg(test)]
mod tests;
