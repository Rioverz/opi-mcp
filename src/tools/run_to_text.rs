//! Run until a text shows on RTT: start offset, run, read and poll

mod search;

use std::sync::Arc;

pub(super) use search::Search;

use opi_protocol::{
    MAX_RTT_READ_BYTES, RttFrom, RttFromWord, RttReadLimit, RttReadParams, RttText, RttWaitMs,
    RunState, SessionId, SessionStatus,
};
use rmcp::model::JsonObject;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::address::Address;
use super::pick::{Pick, session_schema};
use super::poll::{Change, Poll, Stop, cancelled, change, millis, read_status, running};
use super::reader::{self, Connection, Cut, Opened, RttReader, RttReading};
use super::rtt::{Floor, check_max_bytes, default_read_bytes, max_bytes_schema, plan};
use super::run_to::no_run;
use super::stop::status_info;
use super::{HALT_POLL, arguments, timeout, timeout_schema};
use crate::failure::{Failure, block_search_cut};
use crate::hub::{Hub, RttLast};
use crate::progress::Progress;
use search::Found;

/// Progress message of a wait for text
pub(super) const TEXT_WAIT: &str = "waiting for the text";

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
    /// Deadline or a read cut, target left as it was
    TimedOut,
    /// Start state neither halted nor running, nothing read or sent
    NotStarted(SessionStatus),
    /// Another call held the channel the whole time
    Busy,
    /// Deadline passed before the run
    NoRun,
    /// Halted start read cut during the RTT block search, nothing run
    Searched,
}

/// End of a call cut before the run, the target left as it was
fn cut_before_run(halted: bool, searched: bool) -> End {
    match (halted, searched) {
        (true, true) => End::Searched,
        (true, false) => End::NoRun,
        (false, _) => End::TimedOut,
    }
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
    halt: bool,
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
    let Some(session_id) = pick.session_in(session_id, &poll).await? else {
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
            halt: false,
        }
    }

    /// The call halts the core on a match seen running
    pub(super) fn with_halt(self, halt: bool) -> Self {
        Self { halt, ..self }
    }

    async fn started(&self, mut search: Search) -> Result<Value, Failure> {
        let start = read_status(self.hub, &self.poll, self.session_id).await?;
        let halted = match start.run_state {
            RunState::Halted => true,
            RunState::Running => false,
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
                let end = cut_before_run(halted, false);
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
                    Stop::Failed(failure) => Err(failure),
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
            | End::Searched => search.last,
        };
        if let Some(kept) = kept {
            reading.keep(kept);
        }
        reading.end(self.hub).await;
        let last = kept.or_else(|| reader.last());
        let (found, seen) = match end {
            End::Found(found, None, Some(seen)) if self.halt => (found, seen),
            end => return self.reply(end, search, last, halted, None).await,
        };
        let members = found_members(true, found.text.clone(), found.skipped, search, last);
        match change(self.hub, &self.poll, self.session_id, 0, Change::Halt).await {
            Ok(()) => {}
            Err(Stop::Cancelled) => return Ok(cancelled()),
            Err(Stop::Failed(failure)) => return Err(failure.after_match(members, None)),
        }
        if self.poll.cancelled() {
            return Ok(cancelled());
        }
        let halt_ms = u64::try_from(seen.elapsed().as_millis()).unwrap_or(u64::MAX);
        // Status read gets its own read end, the call end may have passed
        let answer = match read_status(self.hub, &self.poll.renewed(), self.session_id).await {
            Ok(status) => {
                let end = End::Found(found, Some(status), None);
                self.reply(end, search, last, halted, Some(halt_ms)).await
            }
            Err(failure) => Err(failure),
        };
        answer.map_err(|failure| failure.after_match(members, Some(halt_ms)))
    }

    /// Start offset, the run of a halted start, then read and poll to an end
    async fn wait(
        &self,
        reading: &mut RttReading<'_>,
        search: &mut Search,
        halted: bool,
    ) -> Result<End, Stop> {
        let searches = reading.searches();
        let latest = self.params(RttFrom::Word(RttFromWord::Latest), wait_now(), whole_read());
        let Some(reply) = self.read(reading, latest).await? else {
            // Start read cut, nothing run
            return Ok(cut_before_run(halted, searches));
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
            change(self.hub, &self.poll, self.session_id, 0, Change::Run).await?;
        }
        let latest = RttFrom::Word(RttFromWord::Latest);
        self.wait_running(reading, search, latest, Floor::None)
            .await
    }

    /// Read and poll a running target to an end
    ///
    ///   first: read used before any reply
    /// Text below the floor is never searched
    pub(super) async fn wait_running(
        &self,
        reading: &mut RttReading<'_>,
        search: &mut Search,
        first: RttFrom,
        mut floor: Floor,
    ) -> Result<End, Stop> {
        let mut polled = Instant::now();
        loop {
            let left = self
                .poll
                .deadline()
                .saturating_duration_since(Instant::now());
            let Some(plan) = plan(left.min(HALT_POLL), 0, MAX_RTT_READ_BYTES, None) else {
                return Ok(End::TimedOut);
            };
            let Some((reply, start)) = self
                .read_on(reading, search, first, plan.wait, plan.max_bytes)
                .await?
            else {
                return Ok(End::TimedOut);
            };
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
            // Take what opi-hub already has before answering with the stop
            let Some((reply, start)) = self
                .read_on(reading, search, first, wait_now(), whole_read())
                .await?
            else {
                return Ok(End::Stopped(status));
            };
            return Ok(match search.add(&reply, start) {
                Some(found) => End::Found(found, Some(status), None),
                None => End::Stopped(status),
            });
        }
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
    async fn read(
        &self,
        reading: &mut RttReading<'_>,
        params: RttReadParams,
    ) -> Result<Option<RttText>, Stop> {
        // Closed on a cut, so a late reply never lands on the next read
        let cut = Cut {
            at: self.poll.read_end(),
            timeout_ms: self.timeout_ms,
            then: Connection::Close,
        };
        match reading.read(self.hub, params, cut, self.cancel).await {
            Ok(Some(reply)) => Ok(Some(reply)),
            Ok(None) => Err(Stop::Cancelled),
            Err(Failure::TimedOut { .. }) => Ok(None),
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
            End::Stopped(_) | End::TimedOut => (false, search.kept()),
            End::NotStarted(_) | End::Busy | End::NoRun | End::Searched => {
                (false, (String::new(), 0))
            }
        };
        let mut reply = Map::new();
        let stop = match &end {
            End::Found(_, Some(status), _) | End::Stopped(status) | End::NotStarted(status) => {
                let info = status_info(self.hub, self.session_id, status, None, self.cancel);
                let Some((info, _)) = info.await? else {
                    return Ok(cancelled());
                };
                reply.extend(info);
                reply
                    .get("summary")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            }
            End::Found(_, None, _) | End::TimedOut | End::Busy | End::NoRun | End::Searched => None,
        };
        let summary = match (&end, stop) {
            (End::Found(..), Some(stop)) => format!("{quoted} seen; {stop}"),
            (End::Found(..), None) => {
                format!(
                    "{quoted} seen; target running: opi_rtt_read for more, opi_debug_halt to stop"
                )
            }
            // status_info always sets the summary of a status
            (End::Stopped(_) | End::NotStarted(_), stop) => stop.unwrap_or_else(|| unreachable!()),
            (End::TimedOut, _) => {
                format!(
                    "{quoted} not seen after {} ms; target running",
                    self.timeout_ms
                )
            }
            (End::Busy, _) => format!(
                "{quoted} not seen: channel {} was read by another call for {} ms; {}",
                self.channel,
                self.timeout_ms,
                if halted {
                    "nothing was run, the target is halted"
                } else {
                    "the target keeps running"
                }
            ),
            (End::NoRun, _) => no_run(self.timeout_ms),
            (End::Searched, _) => block_search_cut(self.timeout_ms),
        };
        if matches!(end, End::TimedOut | End::Busy | End::NoRun | End::Searched) {
            reply.insert(
                "halted".into(),
                Value::Bool(matches!(end, End::Busy | End::NoRun | End::Searched) && halted),
            );
        }
        reply.extend(found_members(found, text, skipped, search, last));
        if let Some(halt_ms) = halt_ms {
            reply.insert("halt_ms".into(), Value::from(halt_ms));
        }
        reply.insert("summary".into(), Value::from(summary));
        Ok(Value::Object(reply))
    }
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
