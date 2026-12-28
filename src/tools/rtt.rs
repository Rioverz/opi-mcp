//! RTT read tool, one session channel read in a bounded loop

use std::num::NonZeroU32;
use std::ops::ControlFlow;
use std::time::Duration;

use opi_protocol::{
    Lenient, MAX_RTT_READ_BYTES, MAX_RTT_WAIT_MS, RttFrom, RttFromWord, RttReadLimit,
    RttReadParams, RttStopped, RttText, RttWaitMs, SessionId,
};
use rmcp::model::JsonObject;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::address::Address;
use super::pick::{Pick, session_schema};
use super::reader::{self, Connection, Cut, Opened, RttReading};
use super::{READ_FLOOR, arguments, json, poll, timeout, timeout_schema};
use crate::failure::Failure;
use crate::hub::{Hub, RttLast};
use crate::progress::Progress;

/// Progress message of an RTT read
pub(super) const READ_WAIT: &str = "reading RTT text";

/// Default bytes of one call, an agent context is the cost
pub(super) const DEFAULT_READ_BYTES: usize = 4096;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RttReadArgs {
    #[serde(default)]
    #[schemars(schema_with = "session_schema")]
    session_id: Option<SessionId>,
    /// Up channel number
    #[serde(default)]
    channel: u32,
    #[serde(default)]
    #[schemars(schema_with = "from_schema")]
    from: ReadFrom,
    #[serde(default = "default_read_bytes")]
    #[schemars(schema_with = "max_bytes_schema")]
    max_bytes: usize,
    #[serde(default)]
    #[schemars(schema_with = "idle_schema")]
    idle_ms: Option<u64>,
    #[schemars(schema_with = "timeout_schema")]
    timeout_ms: u64,
    /// `_SEGGER_RTT` address from `opi_elf_symbols`, a number or 0x hex
    #[serde(default)]
    control_block: Option<Address>,
}

/// Where a call starts, a byte offset or a word
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(untagged)]
pub(super) enum ReadFrom {
    Offset(u64),
    Word(ReadWord),
}

impl Default for ReadFrom {
    fn default() -> Self {
        Self::Word(ReadWord::Next)
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ReadWord {
    #[default]
    Next,
    Oldest,
    Latest,
}

pub(super) fn default_read_bytes() -> usize {
    DEFAULT_READ_BYTES
}

pub(super) fn from_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "anyOf": [
            {"type": "string", "enum": ["next", "oldest", "latest"]},
            {"type": "integer", "minimum": 0},
        ],
        "default": "next",
        "description": "Where to start: next, oldest, latest or a byte offset",
    })
}

pub(super) fn max_bytes_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "integer",
        "minimum": 1,
        "maximum": MAX_RTT_READ_BYTES,
        "default": DEFAULT_READ_BYTES,
        "description": format!("Most target bytes to read, 1 to {MAX_RTT_READ_BYTES}"),
    })
}

pub(super) fn idle_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "integer",
        "minimum": 1,
        "description": "After one byte, return after this many ms with no new byte",
    })
}

/// Call result so far, the tool answer
#[derive(Debug, Default, Serialize, JsonSchema, PartialEq, Eq)]
pub(super) struct Gathered {
    pub(super) text: String,
    next: Option<u64>,
    lost: u64,
    epoch: Option<u64>,
    #[schemars(with = "Option<String>")]
    pub(super) stopped: Option<Lenient<RttStopped>>,
    attached: Option<bool>,
    /// Reader held by another call until deadline
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    #[schemars(
        description = "True when another call held the session and channel, so nothing was read"
    )]
    busy: bool,
    /// Message of the failure that ended the read after this text
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(description = "Why the read ended early, the text before it is kept")]
    pub(super) ended_by: Option<String>,
    /// Bytes counted against max bytes
    #[serde(skip)]
    taken: usize,
    /// Text bytes of epochs below the floor, left out
    #[serde(skip)]
    pub(super) skipped: u64,
}

/// Lowest epoch whose text a call takes
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Floor {
    /// Every epoch
    None,
    /// This epoch and later
    Epoch(u64),
    /// The epoch of the subscribe the first read of the call makes
    Subscribed,
}

impl Floor {
    /// Floor now, Subscribed settled once the reading has subscribed
    pub(super) fn settle(&mut self, reading: &RttReading<'_>) -> Option<u64> {
        if *self == Self::Subscribed
            && let Some(epoch) = reading.subscribed_epoch()
        {
            *self = Self::Epoch(epoch);
        }
        match *self {
            Self::Epoch(epoch) => Some(epoch),
            Self::None | Self::Subscribed => None,
        }
    }
}

impl Gathered {
    /// Answer with nothing read, cursor and flags from the last call
    fn waited(last: Option<RttLast>) -> Self {
        Self {
            next: last.map(|last| last.next),
            epoch: last.map(|last| last.epoch),
            attached: last.map(|last| last.attached),
            stopped: Some(RttStopped::Timeout.into()),
            ..Self::default()
        }
    }

    /// Waited answer of a reader held by another call
    fn busy(last: Option<RttLast>) -> Self {
        Self {
            busy: true,
            ..Self::waited(last)
        }
    }

    /// Add one reply as add, below the floor only move the cursor
    ///
    /// Text below the floor counts as skipped
    pub(super) fn add_above(
        &mut self,
        reply: RttText,
        start: Option<u64>,
        max_bytes: usize,
        floor: Option<u64>,
    ) -> ControlFlow<()> {
        if floor.is_none_or(|floor| reply.epoch >= floor) {
            return self.add(reply, start, max_bytes);
        }
        let skipped = u64::try_from(reply.text.len()).unwrap_or(u64::MAX);
        self.skipped = self.skipped.saturating_add(skipped);
        self.next = Some(reply.next);
        self.epoch = Some(reply.epoch);
        self.attached = Some(reply.attached);
        ControlFlow::Continue(())
    }

    /// Add one reply as add above and move start to the next read
    fn step(
        &mut self,
        reply: RttText,
        start: &mut Option<u64>,
        max_bytes: usize,
        floor: Option<u64>,
    ) -> ControlFlow<()> {
        let flow = self.add_above(reply, *start, max_bytes, floor);
        *start = self.next;
        flow
    }

    /// Add one reply, Break when the call is done
    //   start is the read offset, None for a first word read
    fn add(&mut self, reply: RttText, start: Option<u64>, max_bytes: usize) -> ControlFlow<()> {
        let RttText {
            text,
            next,
            lost,
            epoch,
            stopped,
            attached,
            read_halt_seq: _,
            data: _,
        } = reply;
        // Text never spans an epoch or a gap, the next call reads this reply
        if !self.text.is_empty() && (self.epoch != Some(epoch) || lost > 0) {
            self.stopped = Some(RttStopped::Epoch.into());
            return ControlFlow::Break(());
        }
        self.taken = self.taken.saturating_add(counted(start, next, lost, &text));
        if self.text.is_empty() {
            self.text = text;
        } else {
            self.text.push_str(&text);
        }
        self.lost = self.lost.saturating_add(lost);
        self.next = Some(next);
        self.epoch = Some(epoch);
        self.attached = Some(attached);
        // Unknown word ends call, as idle
        let done = match &stopped {
            Lenient::Known(RttStopped::Timeout) => self.taken >= max_bytes,
            Lenient::Known(RttStopped::Bytes | RttStopped::Epoch | RttStopped::Idle)
            | Lenient::Unknown(_) => true,
        };
        self.stopped = Some(stopped);
        if done {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }

    /// Cursor to keep, None before any read answered
    pub(super) fn last(&self) -> Option<RttLast> {
        Some(RttLast {
            next: self.next?,
            epoch: self.epoch?,
            attached: self.attached?,
        })
    }
}

/// Least wait of the first read of a call, sent also with no time left
const LEAST_WAIT: Duration = Duration::from_millis(1);

/// Time left to a deadline, the least wait before any read was answered
pub(super) fn left_until(deadline: Instant, answered: bool) -> Duration {
    let left = deadline.saturating_duration_since(Instant::now());
    if answered { left } else { left.max(LEAST_WAIT) }
}

/// Limits of one read from what is left, None when used up
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Plan {
    pub(super) wait: RttWaitMs,
    pub(super) max_bytes: RttReadLimit,
    pub(super) idle: Option<NonZeroU32>,
}

pub(super) fn plan(
    left: Duration,
    taken: usize,
    max_bytes: usize,
    idle_ms: Option<u64>,
) -> Option<Plan> {
    let rest = max_bytes.saturating_sub(taken);
    let wait_ms = u32::try_from(left.as_millis())
        .unwrap_or(u32::MAX)
        .min(MAX_RTT_WAIT_MS);
    if rest == 0 || wait_ms == 0 {
        return None;
    }
    let idle = idle_ms
        .map(|idle| u32::try_from(idle).unwrap_or(u32::MAX).min(wait_ms))
        .and_then(NonZeroU32::new);
    Some(Plan {
        wait: RttWaitMs::new(wait_ms).ok()?,
        max_bytes: RttReadLimit::new(rest).ok()?,
        idle,
    })
}

/// Checked call with deadline, byte limit and idle wait
pub(super) struct Call {
    session_id: SessionId,
    channel: u32,
    from: ReadFrom,
    max_bytes: usize,
    idle_ms: Option<u64>,
    control_block: Option<u64>,
    timeout_ms: u64,
    deadline: Instant,
    read_end: Instant, // Every opi-hub read of the call ends here
}

/// Deadline after wait from now and the read end `READ_FLOOR` past it
pub(super) fn ends(wait: Duration) -> (Instant, Instant) {
    let deadline = Instant::now() + wait;
    (deadline, deadline + READ_FLOOR)
}

impl Call {
    /// Checked wait of the arguments, nothing sent
    fn check(args: &RttReadArgs) -> Result<Duration, Failure> {
        let wait = timeout(args.timeout_ms)?;
        check_max_bytes(args.max_bytes)?;
        check_idle(args.idle_ms, args.timeout_ms)?;
        Ok(wait)
    }

    fn new(
        args: &RttReadArgs,
        session_id: SessionId,
        wait: Duration,
        (deadline, read_end): (Instant, Instant),
    ) -> Self {
        Self {
            session_id,
            channel: args.channel,
            from: args.from,
            max_bytes: args.max_bytes,
            idle_ms: args.idle_ms,
            control_block: args.control_block.map(|Address(address)| address),
            timeout_ms: poll::millis(wait),
            deadline,
            read_end,
        }
    }

    /// Call after a flash, from the kept cursor or the oldest text
    pub(super) fn after_flash(
        session_id: SessionId,
        channel: u32,
        max_bytes: usize,
        idle_ms: Option<u64>,
        wait: Duration,
    ) -> Self {
        let (deadline, read_end) = ends(wait);
        Self {
            session_id,
            channel,
            from: ReadFrom::default(),
            max_bytes,
            idle_ms,
            control_block: None,
            timeout_ms: poll::millis(wait),
            deadline,
            read_end,
        }
    }

    /// First read start, None for a word with no known offset
    fn first(&self, last: Option<RttLast>) -> (RttFrom, Option<u64>) {
        self.from.first(last.map(|last| last.next))
    }
}

impl ReadFrom {
    /// First read start from the kept offset, None for a word read
    pub(super) fn first(self, next: Option<u64>) -> (RttFrom, Option<u64>) {
        match (self, next) {
            (Self::Offset(offset), _) => (RttFrom::Offset(offset), Some(offset)),
            (Self::Word(ReadWord::Next), Some(next)) => (RttFrom::Offset(next), Some(next)),
            (Self::Word(ReadWord::Next), None) | (Self::Word(ReadWord::Oldest), _) => {
                (RttFrom::Word(RttFromWord::Oldest), None)
            }
            (Self::Word(ReadWord::Latest), _) => (RttFrom::Word(RttFromWord::Latest), None),
        }
    }
}

/// Bytes a reply counts against max bytes
//   start is the read offset, None for a first word read
pub(super) fn counted(start: Option<u64>, next: u64, lost: u64, text: &str) -> usize {
    match start {
        Some(start) => {
            usize::try_from(next.saturating_sub(start).saturating_sub(lost)).unwrap_or(usize::MAX)
        }
        None => text.len(),
    }
}

/// Checked idle wait from 1 to the timeout
pub(super) fn check_idle(idle_ms: Option<u64>, timeout_ms: u64) -> Result<(), Failure> {
    match idle_ms {
        Some(idle) if !(1..=timeout_ms).contains(&idle) => Err(Failure::argument(
            "idle_ms",
            format!("{idle} is not from 1 to timeout_ms {timeout_ms}"),
        )),
        _ => Ok(()),
    }
}

/// Checked max bytes from 1 to the largest opi-hub read
pub(super) fn check_max_bytes(max_bytes: usize) -> Result<(), Failure> {
    if (1..=MAX_RTT_READ_BYTES).contains(&max_bytes) {
        Ok(())
    } else {
        Err(Failure::argument(
            "max_bytes",
            format!("{max_bytes} is not from 1 to {MAX_RTT_READ_BYTES}"),
        ))
    }
}

/// RTT read tool
pub(super) async fn read(
    hub: &Hub,
    pick: &Pick<'_>,
    arguments_: JsonObject,
    cancel: &CancellationToken,
    progress: &Progress,
) -> Result<Value, Failure> {
    let args: RttReadArgs = arguments(arguments_)?;
    let wait = Call::check(&args)?;
    // The connect a pick needs has its own time, before the window of this call
    if args.session_id.is_none() && poll::Poll::connected(hub, wait, cancel).await?.is_none() {
        return Ok(poll::cancelled());
    }
    progress.waiting(READ_WAIT, poll::millis(wait));
    let poll = poll::Poll::new(wait, cancel);
    let picked = pick.session_before_a_read(args.session_id, &poll).await?;
    let Some(session_id) = picked else {
        return Ok(poll::cancelled());
    };
    // One window for the pick and the read, the read past it by the floor
    let deadline = poll.deadline();
    let call = Call::new(&args, session_id, wait, (deadline, deadline + READ_FLOOR));
    progress.waiting(READ_WAIT, poll::millis(wait));
    let reader = hub.rtt_reader(call.session_id, call.channel);
    let opened = reader::open(
        &reader,
        call.deadline,
        call.read_end,
        call.control_block,
        cancel,
    )
    .await;
    let mut reading = match opened {
        Opened::Held(reading) => reading,
        Opened::Busy => return Ok(json(Gathered::busy(reader.last()))),
        Opened::Cut => return Ok(json(Gathered::waited(reader.last()))),
        Opened::Cancelled => return Ok(poll::cancelled()),
    };
    let last = reader.last();
    let answer = match gather_from(hub, &mut reading, &call, last, cancel).await {
        Ok(Some(gathered)) if gathered.last().is_some() => Ok(json(gathered)),
        Ok(Some(_)) => Ok(json(Gathered::waited(last))),
        Ok(None) => Ok(poll::cancelled()),
        Err(failure) => Err(failure),
    };
    reading.end(hub).await;
    answer
}

/// Read until a stop, None when cancelled
///
/// Cursor kept only when the call answers
pub(super) async fn gather_from(
    hub: &Hub,
    reading: &mut RttReading<'_>,
    call: &Call,
    last: Option<RttLast>,
    cancel: &CancellationToken,
) -> Result<Option<Gathered>, Failure> {
    let (mut from, mut start) = call.first(last);
    // Text of the image before the last flash is never the next text
    let mut floor = match call.from {
        ReadFrom::Word(ReadWord::Next) => reading.kept_floor(),
        ReadFrom::Offset(_) | ReadFrom::Word(ReadWord::Oldest | ReadWord::Latest) => Floor::None,
    };
    let mut gathered = Gathered::default();
    let mut cut = Cut {
        at: call.read_end,
        deadline: call.deadline,
        timeout_ms: call.timeout_ms,
        then: Connection::Keep,
    };
    loop {
        let left = left_until(cut.deadline, gathered.next.is_some());
        let Some(plan) = plan(left, gathered.taken, call.max_bytes, call.idle_ms) else {
            break;
        };
        let params = RttReadParams {
            session_id: call.session_id,
            channel: call.channel,
            from,
            max_bytes: plan.max_bytes,
            wait_ms: plan.wait,
            idle_ms: plan.idle,
            raw: false,
        };
        let failure = match reading.read(hub, params, &mut cut, cancel).await {
            Ok(Some(reply)) => {
                from = RttFrom::Offset(reply.next);
                let floor = floor.settle(reading);
                let flow = gathered.step(reply, &mut start, call.max_bytes, floor);
                if flow.is_break() {
                    break;
                }
                continue;
            }
            Ok(None) => return Ok(None),
            Err(cut @ Failure::TimedOut { .. }) => match reading.unsent(cut) {
                Some(failure) => failure,
                // The window ended while opi-hub had the read
                None => break,
            },
            Err(failure) => failure,
        };
        // Text taken is the answer of any end, the failure goes with it
        if gathered.text.is_empty() {
            return Err(failure);
        }
        gathered.ended_by = Some(failure.message());
        break;
    }
    if let Some(kept) = gathered.last() {
        reading.keep(kept);
    }
    Ok(Some(gathered))
}

/// Gather text and skipped bytes of replies as rtt read takes them
//   start: first read offset or None for a word read
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn gather_for_fuzzing(
    replies: &[RttText],
    mut start: Option<u64>,
    max_bytes: usize,
    floor: Option<u64>,
) -> (String, u64) {
    let mut gathered = Gathered::default();
    for reply in replies {
        let flow = gathered.step(reply.clone(), &mut start, max_bytes, floor);
        if flow.is_break() {
            break;
        }
    }
    (gathered.text, gathered.skipped)
}

/// Attached opi-hub reply with the fields given, for unit tests
#[cfg(test)]
pub(crate) fn reply(text: &str, next: u64, lost: u64, epoch: u64, stopped: RttStopped) -> RttText {
    RttText {
        text: text.to_owned(),
        next,
        lost,
        epoch,
        stopped: stopped.into(),
        attached: true,
        read_halt_seq: None,
        data: None,
    }
}

/// Stop word no hub build sends, for unit tests
#[cfg(test)]
pub(crate) const UNKNOWN_STOP: &str = "synthetic";

#[cfg(test)]
mod tests;
