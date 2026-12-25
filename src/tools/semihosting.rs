//! Semihosting read tool, the console text of one session

use std::ops::ControlFlow;
use std::time::Duration;

use opi_client::Client;
use opi_protocol::{
    Lenient, RttFrom, RttStopped, SemihostingExit, SemihostingRead, SemihostingReadParams,
    SemihostingStream, SemihostingText, SessionId,
};
use rmcp::model::JsonObject;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::{Instant, timeout_at};
use tokio_util::sync::CancellationToken;

use super::pick::Pick;
use super::rtt::{
    ReadFrom, check_idle, check_max_bytes, counted, default_read_bytes, ends, from_schema,
    idle_schema, max_bytes_schema, plan,
};
use super::{READ_FLOOR, arguments, json, poll, timeout, timeout_schema};
use crate::failure::{Failure, session_gone};
use crate::hub::{Hub, failure, raced};
use crate::progress::Progress;

/// Name of the tool, its pick never attaches
pub(super) const TOOL: &str = "opi_semihosting_read";

/// Progress message of a semihosting read
const READ_WAIT: &str = "reading semihosting text";

/// Note of a call that waited for another read of the session
const READ_HELD: &str = "another opi_semihosting_read of this session was running";

/// Longest opi-hub wait of a read without `idle_ms`
///
/// A hub wait does not end on an exit, so this bounds how late the
/// exit shows. With an idle time the wait is not capped: the hub
/// counts idle only from text in the same wait, and a wait ends by
/// 10 s, so text just before that end and then silence show the
/// exit up to 10 s late
const EXIT_WAIT: Duration = Duration::from_secs(1);

/// Step of a read whose session is gone
///
/// The shared step omits semihosting
const REATTACH_CONSOLE: &str = "opi_session_attach with semihosting true, then opi_debug_reset, \
     then this tool with the new session_id";

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadArgs {
    #[serde(default)]
    #[schemars(schema_with = "console_session_schema")]
    session_id: Option<SessionId>,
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
}

/// `session_id` schema of this read, which never attaches a probe
fn console_session_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "string",
        "description": "The session's id; left out, the server picks the session (one held or \
                        one open; else it refuses with the choices)",
    })
}

/// Exit the firmware asked for
#[derive(Debug, Serialize, JsonSchema, PartialEq, Eq)]
pub(super) struct Exit {
    #[schemars(description = "True when the firmware reported success, a pass")]
    success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u32", description = "Exit reason code, sent on failure")]
    reason: Option<u32>,
    #[serde(rename = "exit_status", skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u32", description = "Exit status, sent on failure")]
    status: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u32", description = "Exit subcode, sent on failure")]
    subcode: Option<u32>,
}

impl From<SemihostingExit> for Exit {
    fn from(exit: SemihostingExit) -> Self {
        Self {
            success: exit.success,
            reason: exit.reason,
            status: exit.exit_status,
            subcode: exit.subcode,
        }
    }
}

/// Call answer, the members of the opi-hub replies taken
#[derive(Debug, Serialize, JsonSchema, PartialEq, Eq)]
pub(super) struct Console {
    text: String,
    #[schemars(with = "String", description = "stdout or stderr")]
    stream: Lenient<SemihostingStream>,
    #[schemars(description = "Offset after the text")]
    next: u64,
    #[schemars(description = "Bytes opi-hub no longer had")]
    lost: u64,
    #[schemars(description = "Calls OPI does not serve, session total")]
    unsupported: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Exit")]
    exit: Option<Exit>,
    #[schemars(with = "String")]
    stopped: Lenient<RttStopped>,
    /// Bytes counted against max bytes
    #[serde(skip)]
    taken: usize,
}

impl Console {
    /// Answer before its first reply, every member set by that reply
    fn empty(stream: Lenient<SemihostingStream>) -> Self {
        Self {
            text: String::new(),
            stream,
            next: 0,
            lost: 0,
            unsupported: 0,
            exit: None,
            stopped: RttStopped::Timeout.into(),
            taken: 0,
        }
    }

    /// Add one reply, Break when the call is done
    //   start is the read offset, None for a first word read
    fn add(
        &mut self,
        reply: SemihostingText,
        start: Option<u64>,
        max_bytes: usize,
    ) -> ControlFlow<()> {
        let SemihostingText {
            text,
            stream,
            next,
            lost,
            unsupported,
            exit,
            stopped,
        } = reply;
        // Text never spans two streams or a gap, the next call reads this reply
        if !self.text.is_empty() && (self.stream != stream || lost > 0) {
            self.stopped = RttStopped::Epoch.into();
            return ControlFlow::Break(());
        }
        self.taken = self.taken.saturating_add(counted(start, next, lost, &text));
        self.text.push_str(&text);
        self.stream = stream;
        self.next = next;
        self.lost = self.lost.saturating_add(lost);
        self.unsupported = unsupported;
        self.exit = exit.map(Exit::from);
        // After an exit the core is halted, so a timeout ends the call
        // (text may still follow)
        let done = match &stopped {
            Lenient::Known(RttStopped::Timeout) => self.taken >= max_bytes || self.exit.is_some(),
            Lenient::Known(RttStopped::Bytes | RttStopped::Epoch | RttStopped::Idle)
            | Lenient::Unknown(_) => true,
        };
        self.stopped = stopped;
        if done {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }
}

/// Checked call with deadline, byte limit and idle wait
struct Call {
    session_id: SessionId,
    from: ReadFrom,
    max_bytes: usize,
    idle_ms: Option<u64>,
    timeout_ms: u64,
    deadline: Instant,
    read_end: Instant,
}

impl Call {
    /// The timeout failure of this call
    fn timed_out(&self) -> Failure {
        Failure::TimedOut {
            timeout_ms: self.timeout_ms,
            floor_ms: poll::millis(READ_FLOOR),
        }
    }
}

/// Semihosting read tool, on a connection of its own
pub(super) async fn read(
    hub: &Hub,
    pick: &Pick<'_>,
    arguments_: JsonObject,
    cancel: &CancellationToken,
    progress: &Progress,
) -> Result<Value, Failure> {
    let args: ReadArgs = arguments(arguments_)?;
    let wait = timeout(args.timeout_ms)?;
    check_max_bytes(args.max_bytes)?;
    check_idle(args.idle_ms, args.timeout_ms)?;
    // The connect a pick needs has its own time, before the window of this call
    if args.session_id.is_none() && poll::Poll::connected(hub, wait, cancel).await?.is_none() {
        return Ok(poll::cancelled());
    }
    let (deadline, read_end) = ends(wait);
    progress.waiting(READ_WAIT, poll::millis(wait));
    let poll = poll::Poll::ending(deadline, read_end, wait, cancel);
    let Some(session_id) = pick.session_in(args.session_id, &poll).await? else {
        return Ok(poll::cancelled());
    };
    let mut call = Call {
        session_id,
        from: args.from,
        max_bytes: args.max_bytes,
        idle_ms: args.idle_ms,
        timeout_ms: poll::millis(wait),
        deadline,
        read_end,
    };
    // One read of a session at a time, a second waits within its time
    let console = hub.console_next(session_id);
    let mut kept = match raced(cancel, timeout_at(deadline, console.lock())).await {
        Some(Ok(kept)) => kept,
        Some(Err(_)) => return Err(call.timed_out().noted(READ_HELD)),
        None => return Ok(poll::cancelled()),
    };
    let Some((client, took)) = poll::connect(hub, call.timeout_ms, cancel).await? else {
        return Ok(poll::cancelled());
    };
    call.deadline += took;
    call.read_end += took;
    let gathered = gather(&client, &call, *kept, cancel).await;
    client.close().await;
    match gathered {
        Ok(Some(answer)) => {
            *kept = Some(answer.next);
            Ok(json(answer))
        }
        Ok(None) => Ok(poll::cancelled()),
        Err(failure) => {
            if session_gone(&failure) {
                hub.forget_console(session_id);
                return Err(failure.noted(REATTACH_CONSOLE));
            }
            Err(failure)
        }
    }
}

/// Read until a stop, None when cancelled, no reply is the timeout
async fn gather(
    client: &Client,
    call: &Call,
    next: Option<u64>,
    cancel: &CancellationToken,
) -> Result<Option<Console>, Failure> {
    let (mut from, mut start) = call.from.first(next);
    let mut answer: Option<Console> = None;
    loop {
        let mut left = call.deadline.saturating_duration_since(Instant::now());
        if call.idle_ms.is_none() {
            left = left.min(EXIT_WAIT);
        }
        let taken = answer.as_ref().map_or(0, |answer| answer.taken);
        let Some(plan) = plan(left, taken, call.max_bytes, call.idle_ms) else {
            break;
        };
        let params = SemihostingReadParams {
            session_id: call.session_id,
            from,
            max_bytes: plan.max_bytes,
            wait_ms: plan.wait,
            idle_ms: plan.idle,
        };
        let read = async {
            client
                .call::<SemihostingRead>(params)
                .await
                .map_err(failure)
        };
        let cut = poll::cut_at(call.read_end, call.timeout_ms, read);
        let reply = match raced(cancel, cut).await {
            Some(Ok(reply)) => reply,
            Some(Err(Failure::TimedOut { .. })) if answer.is_some() => break,
            Some(Err(failure)) => return Err(failure),
            None => return Ok(None),
        };
        from = RttFrom::Offset(reply.next);
        let answer = answer.get_or_insert_with(|| Console::empty(reply.stream.clone()));
        let flow = answer.add(reply, start, call.max_bytes);
        start = Some(answer.next);
        if flow.is_break() {
            break;
        }
    }
    answer.map(Some).ok_or_else(|| call.timed_out())
}
