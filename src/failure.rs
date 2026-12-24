//! Tool failure as JSON error result with opi-hub refusal fields kept

use opi_client::{AccessError, ClientError};
use opi_protocol::{
    ErrorAction, ErrorCode, HubStateReason, Lenient, Method, RpcErrorData, WorkerErrorCode,
};
use rmcp::model::CallToolResult;
use serde_json::{Map, Value, json};

/// Note for connection lost during call
pub const LOST: &str = "the connection to opi-hub was lost during this call; it may have \
     reached the hub and was not sent again. The next call connects again; opi_session_acquire \
     takes a session's control back if no one else holds it, and a read of the target \
     (opi_debug_stop_reason) comes before its next change.";

/// Note for refusal on session held before drop
pub const HELD_BEFORE_A_DROP: &str = "the connection to opi-hub was lost after this server \
     took control of this session, and the hub released that control; opi_session_acquire takes \
     it back if no one else holds it, and a read of the target (opi_debug_stop_reason) comes before \
     its next change.";

/// Note for refusal on a session this server held and lost
pub const PICK_AGAIN: &str = "this server no longer holds this session: it is gone, detached \
     or controlled by another client. The next call without session_id picks again.";

/// Note on a failure before the image was all at opi-hub
pub const UNSENT_NOTE: &str = "the image did not all reach opi-hub, so nothing was erased or \
     written on the target";

/// Note on a program failure that came after the main flash erase
pub const ERASED_NOTE: &str = "the main flash was erased before this failure";

/// Note for refused attach of a call that named no session
pub const NO_TARGET_NAMED: &str = "the call named no session, so the server attached to the \
     one available probe and left the target to opi-hub; opi_session_attach with probe and \
     target attaches it by name.";

/// Note for a pick cut while another call held the pick lock
pub const PICK_WAIT: &str = "this call sent nothing: it waited for another call's session \
     pick (its opi-hub reads, attach or acquire), which had not ended by the read end; a call \
     with session_id does not wait for it.";

const RETRY: &str = "call the same tool again";
const RETRY_LATER: &str = "call the same tool again in a moment";
const CHECK_TARGET: &str =
    "opi_debug_stop_reason reads the target's state; read it before the next change";
const ACQUIRE_CONTROL: &str = "opi_session_acquire acquires control when no other client holds it; \
     opi_session_list shows who holds it";
const REATTACH: &str = "opi_session_attach, or a call without session_id";
const REPLUG_PROBE: &str = "a person unplugs and replugs the probe, opi_probe_list shows it, then \
     opi_session_attach attaches again";
const FIX_REQUEST: &str =
    "change the call as the message says; the tool list shows each tool's arguments";
const FIX_SETUP: &str = "a person changes opi-hub's or this server's setup as the message says";
const START_HUB: &str = "a person starts opi-hub with `opi hub start` on the hub's machine, or \
     starts this server with --hub naming a running one; then call the same tool again";
const CONFIRM: &str = "a person starts this server with --accept-failed-checks for this probe \
     and chip, or fixes the target";
const STOP: &str = "a person reads the message before more calls";

/// Step of a failed check refusal that offers the receipt
const ACCEPT_STEP: &str = "call the same tool again with accept_failed_checks as given; a person \
     allowed this probe and chip at start";

/// Added to the step when the hub says the flash may be partly written
const FLASH_AGAIN: &str = "; then opi_flash_program again: the flash may be partial";

/// Step when the read after a good flash found no RTT control block
const NO_CONTROL_BLOCK: &str = "the image was written; opi_rtt_read reads RTT once the image has \
     a control block (opi_elf_symbols finds _SEGGER_RTT)";

/// Step of a refusal on a session the hub does not know
const PICK_STEP: &str = "call the same tool again without session_id (a new session is fine), \
     or one from opi_session_list if it needs one; ask first only before a write, flash or reset";

/// Step of a refusal on a probe that already has a session
const IN_SESSION_STEP: &str = "this probe already has a session: opi_session_list shows it, and \
     opi_session_acquire takes control of it";

/// Step of a refusal to clear a breakpoint the session does not have
const NO_BREAKPOINT_STEP: &str = "this session has no breakpoint at that address, so nothing \
     was cleared; opi_breakpoint_set makes one";

/// Step of a refusal on an RTT up channel the target does not list
const NO_CHANNEL_STEP: &str = "the target's RTT block has no such up channel; call again with a \
     channel the firmware has, or flash firmware that has it";

/// Step of a refusal on an RTT read this server no longer subscribes to
const RESUBSCRIBE_STEP: &str = "this server dropped its RTT read connection; call the same tool \
     again and it subscribes again";

/// Step of a call refused on a core not halted
const HALT_FIRST_STEP: &str = "the core is not halted: opi_debug_halt halts it, then call this \
     tool again";

/// Step of a walk refused for want of debug info
const PASS_ELF_STEP: &str = "this session has no debug info: call this tool again with elf, \
     the ELF you flashed";

/// Step of a walk refused after a flash or an event gap since the load
const REFLASHED_STEP: &str = "call this tool again with elf, the ELF you flashed, or, while \
     another client holds control, have that client load it, then call this tool again \
     without elf";

const NEEDS_LOAD_STEP: &str = "this server runs read-only (--read-only) and loads no ELF: \
     a client that may load must load it (opi stack --elf, or this tool on a server without \
     --read-only), then call this tool again without elf";

/// opi-hub refusal text of a session attached without semihosting
//   The hub gives it no data code, so the text is matched
const SEMIHOSTING_OFF: &str = "semihosting is off for this session";

/// Step of that refusal, on the read
const SEMIHOSTING_STEP: &str = "semihosting is set when a session starts: opi_session_detach \
     (this ends the session for every client), then opi_session_attach with semihosting true, \
     then opi_debug_reset";

/// Step of a hub refusal by its reason, before the step of the action
const REASON_STEPS: [(HubStateReason, &str); 4] = [
    (HubStateReason::ProbeInSession, IN_SESSION_STEP),
    (HubStateReason::BreakpointNotSet, NO_BREAKPOINT_STEP),
    (HubStateReason::RttChannelMissing, NO_CHANNEL_STEP),
    (HubStateReason::RttNotSubscribed, RESUBSCRIBE_STEP),
];

/// Message end of a failure after this call halted the core
const HALTED_AFTER_MATCH: &str = "; but this call halted the core after the match";

/// Cause and step of a read cut while the hub searched RAM for the block
pub const BLOCK_SEARCH: &str = "opi-hub's search of RAM for the RTT block used the time; call \
     again with control_block, the _SEGGER_RTT address opi_elf_symbols gives, to skip the \
     search";

/// Summary head of a halted start that ended before the run
pub fn nothing_run(timeout_ms: u64) -> String {
    format!("{timeout_ms} ms passed before the run: nothing was run, the target is halted")
}

/// Summary of a halted start cut by the RAM search for the RTT block
pub fn block_search_cut(timeout_ms: u64) -> String {
    format!("{}; {BLOCK_SEARCH}", nothing_run(timeout_ms))
}

#[derive(Debug)]
pub enum Failure {
    /// opi-hub refusal or call failure with connection still up
    Client(ClientError),
    /// Connection dropped during change call
    Lost,
    /// opi-hub stop cut a change call, the error names the cause
    Stopped(ClientError),
    /// Connect failed
    Connect { endpoint: String, error: String },
    /// Connect refused, or no discovery file: no opi-hub is running there
    NoHub { endpoint: String, error: String },
    /// Bad argument, nothing sent
    Argument { name: String, problem: String },
    /// opi-hub read still unanswered when timeout ended, nothing changed
    TimedOut { timeout_ms: u64, floor_ms: u64 },
    /// Flash readback differed, or outcome unknown, opi-hub result kept
    Flash {
        unknown_outcome: Option<String>,
        result: Value,
    },
    /// Refusal on session held before drop
    AfterADrop(Box<Failure>),
    /// No session or probe named and no single one to pick, nothing changed
    Choice {
        argument: &'static str,
        message: String,
        candidates: Vec<Value>,
    },
    /// Failure with a note on the next step
    Noted(Box<Failure>, &'static str),
    /// Call refused on a core not halted
    HaltFirst(Box<Failure>),
    /// Walk with no current debug info on a server that loads none
    NeedsLoad(Box<Failure>),
    /// Failure after the flash of `opi_flash_and_run`, the flash result kept
    AfterFlash { failure: Box<Failure>, flash: Value },
    /// Failure after text seen, with text members and answered halt time
    AfterMatch {
        failure: Box<Failure>,
        found: Map<String, Value>,
        halt_ms: Option<u64>,
    },
    /// Refused failed target check with board, receipt and clash
    CheckFailed {
        failure: Box<Failure>,
        board: Value,
        receipt: Option<Value>,
        clash: Option<Vec<String>>,
    },
    /// `accept_failed_checks` matching no pair or session, nothing changed
    Receipt(String),
    /// Call to a tool read-only mode hides, nothing sent
    ReadOnly(&'static str),
    /// Session busy with another changing call of this server
    Busy(&'static str),
    /// Session target state unknown after a change until a read answers
    OutcomeUncertain(&'static str),
    /// Drop, stop or timeout before a change reached the target
    Unsent(Box<Failure>),
    /// Walk after a flash or an event gap since the load, or a walk
    /// that found one itself, with or without elf
    Reflashed,
}

impl Failure {
    pub fn argument(name: &str, problem: impl Into<String>) -> Self {
        Self::Argument {
            name: name.to_owned(),
            problem: problem.into(),
        }
    }

    /// Connect failure, opi-hub key refusal kept as client error
    pub fn connect(endpoint: String, error: ClientError) -> Self {
        match error {
            ClientError::Access(ref access)
                if !matches!(access, AccessError::NoSecureConnection { .. }) =>
            {
                Self::Client(error)
            }
            error if error.no_listener() => Self::NoHub {
                endpoint,
                error: error.to_string(),
            },
            error => Self::Connect {
                endpoint,
                error: error.to_string(),
            },
        }
    }

    #[must_use]
    pub fn after_a_drop(self) -> Self {
        Self::AfterADrop(Box::new(self))
    }

    #[must_use]
    pub fn noted(self, note: &'static str) -> Self {
        Self::Noted(Box::new(self), note)
    }

    /// Failure marked as a call refused on a core not halted
    #[must_use]
    pub fn halt_first(self) -> Self {
        if not_halted(&self) {
            Self::HaltFirst(Box::new(self))
        } else {
            self
        }
    }

    /// Failure marked as needing a load by another client, in read-only mode
    #[must_use]
    pub fn needs_load(self, read_only: bool) -> Self {
        if read_only && (matches!(self, Self::Reflashed) || no_debug_info(&self)) {
            Self::NeedsLoad(Box::new(self))
        } else {
            self
        }
    }

    /// The failure with the flash result it came after
    #[must_use]
    pub fn after_flash(self, flash: Value) -> Self {
        Self::AfterFlash {
            failure: Box::new(self),
            flash,
        }
    }

    /// The failure with the text members of the call it ended
    #[must_use]
    pub fn after_match(self, found: Map<String, Value>, halt_ms: Option<u64>) -> Self {
        Self::AfterMatch {
            failure: Box::new(self),
            found,
            halt_ms,
        }
    }

    /// Failure as JSON, view members and next step if no note
    pub fn to_json(&self) -> Value {
        let mut members = self.members_json();
        if let Value::Object(members) = &mut members
            && !members.contains_key("note")
        {
            members.insert("next_step".to_owned(), json!(self.next_step()));
        }
        members
    }

    /// Members of the failure, the view included, no next step
    fn members_json(&self) -> Value {
        let mut members = match self {
            Self::Client(ClientError::Hub {
                code,
                message,
                data,
                raw_data,
            }) => {
                let data = match (data, raw_data) {
                    (Some(data), _) => json!(data),
                    (None, Some(raw)) => raw.clone(),
                    (None, None) => Value::Null,
                };
                json!({"code": code.code(), "message": message, "data": data})
            }
            Self::Client(error) => match error.unreadable_result() {
                Some(method) => json!({"message": format!(
                    "opi-hub answered {} but its reply does not read ({error}); what the call \
                     did on the target is not known",
                    method.name()
                )}),
                None => json!({"message": error.to_string()}),
            },
            Self::Lost => json!({"message": LOST}),
            Self::Stopped(error) => json!({"message": format!("{error}; {LOST}")}),
            Self::Connect { endpoint, error } => connect_members(endpoint, error),
            Self::NoHub { endpoint, error } => no_hub_members(endpoint, error),
            Self::Argument { name, problem } => json!({
                "message": format!("argument `{name}`: {problem}; nothing was sent to opi-hub"),
                "argument": name,
            }),
            Self::TimedOut {
                timeout_ms,
                floor_ms,
            } => json!({
                "message": format!(
                    "opi-hub did not answer within timeout_ms ({timeout_ms} ms, at least \
                     {floor_ms} ms); the read was dropped and nothing was changed on the target"
                ),
                "timeout_ms": timeout_ms,
            }),
            Self::Flash {
                unknown_outcome,
                result,
            } => {
                let message = match unknown_outcome {
                    None => "the image was written but does not read back the same".to_owned(),
                    Some(outcome) => format!(
                        "opi-hub's flash outcome is `{outcome}`, which this server does not \
                         know; the flash is not taken as good"
                    ),
                };
                json!({"message": message, "result": result})
            }
            Self::AfterADrop(failure) => return with_note(failure, HELD_BEFORE_A_DROP),
            Self::Noted(failure, note) => return with_note(failure, note),
            Self::Unsent(failure) => return unsent_members(failure, self.judged()),
            Self::HaltFirst(failure) | Self::NeedsLoad(failure) => return failure.members_json(),
            Self::AfterFlash { failure, flash } => {
                let mut members = failure.members_json();
                if let Value::Object(members) = &mut members {
                    members.insert("flash".to_owned(), flash.clone());
                }
                return members;
            }
            Self::AfterMatch {
                failure,
                found,
                halt_ms,
            } => return after_match_members(failure, found, *halt_ms),
            Self::CheckFailed {
                failure,
                board,
                receipt,
                clash,
            } => return check_failed_members(failure, board, receipt.as_ref(), clash.as_deref()),
            Self::ReadOnly(tool) => json!({
                "message": format!("{tool} is not run: this server runs read-only (--read-only)")
            }),
            Self::Busy(_) | Self::OutcomeUncertain(_) | Self::Reflashed => self.refusal(),
            Self::Receipt(problem) => json!({
                "message": format!(
                    "argument `accept_failed_checks`: {problem}; nothing was changed on the target"
                ),
                "argument": "accept_failed_checks",
            }),
            Self::Choice {
                argument,
                message,
                candidates,
            } => json!({
                "message": format!("{message}; nothing was changed on opi-hub"),
                "argument": argument,
                "candidates": candidates,
            }),
        };
        if let Value::Object(members) = &mut members {
            members.extend(self.view().1.map(|(name, value)| (name.to_owned(), value)));
        }
        members
    }

    /// Members of a session guard or reflash refusal
    fn refusal(&self) -> Value {
        let message = match self {
            Self::OutcomeUncertain(tool) => format!(
                "the target's state after {tool} is unknown; nothing was sent: check the \
                 target, then call again"
            ),
            Self::Busy(tool) => format!(
                "{tool} is still running on this session; nothing was sent: call again when it \
                 has answered"
            ),
            _ => "a flash by any client, or lost hub events that may hide one, came since \
                  this session last loaded debug info, which may be of the old image; no \
                  stack is given"
                .to_owned(),
        };
        json!({"message": message})
    }

    /// Text of the next step, by the action of the view
    fn next_step(&self) -> String {
        if let Self::AfterFlash { failure, .. } = self
            && failure.no_control_block()
        {
            return NO_CONTROL_BLOCK.to_owned();
        }
        if let Self::CheckFailed {
            receipt: Some(_), ..
        } = self
        {
            return ACCEPT_STEP.to_owned();
        }
        if self.detached() {
            return REATTACH.to_owned();
        }
        if self.gone() {
            return PICK_STEP.to_owned();
        }
        if let Self::HaltFirst(_) = self {
            return HALT_FIRST_STEP.to_owned();
        }
        if let Self::NeedsLoad(_) = self {
            return NEEDS_LOAD_STEP.to_owned();
        }
        if let Self::Reflashed = self {
            return REFLASHED_STEP.to_owned();
        }
        if let Self::NoHub { .. } = self {
            return START_HUB.to_owned();
        }
        if semihosting_off(self.inner()) {
            return SEMIHOSTING_STEP.to_owned();
        }
        if let Some(step) = reason_step_of(self.inner()) {
            return step.to_owned();
        }
        let step = action_step(self.view().0);
        if self.flash_again() {
            format!("{step}{FLASH_AGAIN}")
        } else {
            step.to_owned()
        }
    }

    /// The failure inside the text and flash wrappers
    fn inner(&self) -> &Self {
        match self {
            Self::AfterFlash { failure, .. } | Self::AfterMatch { failure, .. } => failure.inner(),
            failure => failure,
        }
    }

    /// opi-hub refusal saying the session is gone, through wrappers
    fn gone(&self) -> bool {
        session_gone(self.inner())
    }

    /// Session detached refusal, any action word, through wrappers
    fn detached(&self) -> bool {
        session_detached(self.inner())
    }

    /// opi-hub refusal saying the flash may be partly written
    fn flash_again(&self) -> bool {
        if let Self::AfterFlash { failure, .. }
        | Self::AfterMatch { failure, .. }
        | Self::CheckFailed { failure, .. } = self
        {
            return failure.flash_again();
        }
        let Self::Client(ClientError::Hub {
            data: Some(data), ..
        }) = self
        else {
            return false;
        };
        data.next_step
            .as_deref()
            .is_some_and(|name| Method::from_name(name) == Some(Method::FlashProgram))
    }

    /// opi-hub refusal of an RTT read that found no control block
    fn no_control_block(&self) -> bool {
        let Self::Client(ClientError::Hub {
            data: Some(data), ..
        }) = self
        else {
            return false;
        };
        data.code.as_deref() == Some(WorkerErrorCode::RttNotFound.as_str())
            && matches!(data.action, Some(Lenient::Known(ErrorAction::FixRequest)))
    }

    /// Error view from opi-hub error data, else action and flag set here
    ///
    /// Own failure takes action and flag by the hub error rules
    /// Own failure has no reason or origin
    /// Hub detail text stays in data and is not repeated here
    /// Uncertainty wins where the effect is unknown
    fn view(&self) -> (ErrorAction, [(&'static str, Value); 4]) {
        let (action, uncertain) = self.judged();
        let data = self.hub_data();
        let view = members(
            data.and_then(|data| data.code.as_ref()),
            action,
            uncertain,
            data.and_then(|data| data.origin.as_ref()),
        );
        (action, view)
    }

    /// Whether target state is unknown after this failure
    pub fn uncertain(&self) -> bool {
        self.judged().1
    }

    /// Action and uncertain flag of the view
    fn judged(&self) -> (ErrorAction, bool) {
        match self {
            // No typed data, action or flag reads as stop and uncertain
            // Unknown action word reads as stop
            Self::Client(ClientError::Hub { data, .. }) => {
                opi_client::error_reading(data.as_deref())
            }
            Self::Argument { .. } | Self::Choice { .. } | Self::Receipt(_) | Self::Reflashed => {
                (ErrorAction::FixRequest, false)
            }
            Self::Connect { .. }
            | Self::NoHub { .. }
            | Self::ReadOnly(_)
            | Self::Client(ClientError::Access(
                AccessError::Unreadable { .. }
                | AccessError::Unsafe { .. }
                | AccessError::NamedUnsafe { .. }
                | AccessError::OtherOwner { .. }
                | AccessError::NotTheHub { .. }
                | AccessError::NoSecureConnection { .. }
                | AccessError::NamedRefused { .. }
                | AccessError::SavedPinMismatch { .. }
                | AccessError::TrustMismatch { .. }
                | AccessError::PinStore { .. }
                | AccessError::CertUnusable { .. },
            )) => (ErrorAction::FixSetup, false),
            Self::TimedOut { .. }
            | Self::Busy(_)
            | Self::Unsent(_)
            | Self::Client(
                ClientError::HubStopped(_) | ClientError::Access(AccessError::Refused { .. }),
            ) => (ErrorAction::RetryLater, false),
            Self::Client(error @ ClientError::Transport(_))
                if error.unreadable_result().is_some() =>
            {
                (ErrorAction::CheckTarget, true)
            }
            Self::Lost
            | Self::Stopped(_)
            | Self::OutcomeUncertain(_)
            | Self::Flash {
                unknown_outcome: Some(_),
                ..
            } => (ErrorAction::CheckTarget, true),
            Self::Flash {
                unknown_outcome: None,
                ..
            } => (ErrorAction::CheckTarget, false),
            Self::Client(
                ClientError::Transport(_)
                | ClientError::Closed
                | ClientError::Timeout
                | ClientError::Incompatible { .. },
            ) => (ErrorAction::Stop, true),
            Self::AfterADrop(failure)
            | Self::Noted(failure, _)
            | Self::HaltFirst(failure)
            | Self::NeedsLoad(failure)
            | Self::AfterFlash { failure, .. }
            | Self::AfterMatch { failure, .. }
            | Self::CheckFailed { failure, .. } => failure.judged(),
        }
    }

    /// opi-hub error data, through the wrappers, or None for an own failure
    fn hub_data(&self) -> Option<&RpcErrorData> {
        match self {
            Self::Client(ClientError::Hub { data, .. }) => data.as_deref(),
            Self::AfterADrop(failure)
            | Self::Noted(failure, _)
            | Self::HaltFirst(failure)
            | Self::NeedsLoad(failure)
            | Self::Unsent(failure)
            | Self::AfterFlash { failure, .. }
            | Self::AfterMatch { failure, .. }
            | Self::CheckFailed { failure, .. } => failure.hub_data(),
            Self::Client(_)
            | Self::Lost
            | Self::Stopped(_)
            | Self::Connect { .. }
            | Self::NoHub { .. }
            | Self::Argument { .. }
            | Self::TimedOut { .. }
            | Self::Flash { .. }
            | Self::Choice { .. }
            | Self::Receipt(_)
            | Self::ReadOnly(_)
            | Self::Busy(_)
            | Self::OutcomeUncertain(_)
            | Self::Reflashed => None,
        }
    }

    /// Tool error result, view as structured content and text
    pub fn result(&self) -> CallToolResult {
        CallToolResult::structured_error(self.to_json())
    }
}

/// opi-hub refusal with this data code
pub fn coded(error: &ClientError, code: &str) -> bool {
    matches!(error, ClientError::Hub { data: Some(data), .. } if data.code.as_deref() == Some(code))
}

/// opi-hub `-32012` refusal with worker code `core_not_halted`
fn not_halted(failure: &Failure) -> bool {
    matches!(failure, Failure::Client(error @ ClientError::Hub {
            code: ErrorCode::InvalidState,
            ..
        }) if coded(error, WorkerErrorCode::CoreNotHalted.as_str()))
}

/// opi-hub refused a stack walk, the session has no debug info
fn no_debug_info(failure: &Failure) -> bool {
    matches!(failure, Failure::Client(error)
        if coded(error, WorkerErrorCode::NoDebugInfo.as_str()))
}

/// opi-hub `-32602` refusal of a session attached without semihosting
fn semihosting_off(failure: &Failure) -> bool {
    matches!(failure, Failure::Client(ClientError::Hub {
            code: ErrorCode::InvalidParams,
            message,
            ..
        }) if message == SEMIHOSTING_OFF)
}

/// opi-hub refused the session as unknown or detached
pub fn session_gone(failure: &Failure) -> bool {
    session_detached(failure)
        || matches!(failure, Failure::Client(error)
            if coded(error, HubStateReason::UnknownSession.as_str()))
}

/// opi-hub refused the session as detached
fn session_detached(failure: &Failure) -> bool {
    matches!(failure, Failure::Client(error)
        if coded(error, HubStateReason::SessionDetached.as_str()))
}

/// Step of the first reason in the table the hub refusal is coded with
fn reason_step_of(failure: &Failure) -> Option<&'static str> {
    if no_debug_info(failure) {
        return Some(PASS_ELF_STEP);
    }
    let Failure::Client(error) = failure else {
        return None;
    };
    REASON_STEPS
        .iter()
        .find(|(reason, _)| coded(error, reason.as_str()))
        .map(|(_, step)| *step)
}

/// Failure JSON after a match with text members and answered halt time
fn after_match_members(
    failure: &Failure,
    found: &Map<String, Value>,
    halt_ms: Option<u64>,
) -> Value {
    let mut members = failure.members_json();
    if let Value::Object(members) = &mut members {
        members.extend(found.clone());
        if let Some(halt_ms) = halt_ms {
            members.insert("halt_ms".to_owned(), json!(halt_ms));
            if let Some(Value::String(message)) = members.get_mut("message") {
                message.push_str(HALTED_AFTER_MATCH);
            }
        }
    }
    members
}

/// Failure JSON of a failed check with board, receipt and clash
fn check_failed_members(
    failure: &Failure,
    board: &Value,
    receipt: Option<&Value>,
    clash: Option<&[String]>,
) -> Value {
    let mut members = failure.members_json();
    if let Value::Object(members) = &mut members {
        members.insert("board".to_owned(), board.clone());
        if let Some(receipt) = receipt {
            members.insert("accept_failed_checks".to_owned(), receipt.clone());
        }
        if let Some(clash) = clash {
            members.insert("probe_clash".to_owned(), json!(clash));
        }
    }
    members
}

/// Members of a connect to opi-hub that failed
fn connect_members(endpoint: &str, error: &str) -> Value {
    json!({"message": format!("cannot connect to opi-hub at {endpoint}: {error}")})
}

/// Members of a connect that found no opi-hub running
fn no_hub_members(endpoint: &str, error: &str) -> Value {
    json!({"message": format!(
        "cannot connect to opi-hub: none is running at {endpoint} ({error})"
    )})
}

/// Failure JSON with a note member, after any earlier note
fn with_note(failure: &Failure, note: &str) -> Value {
    let mut members = match failure.members_json() {
        Value::Object(members) => members,
        other => Map::from_iter([("message".to_owned(), other)]),
    };
    let note = match members.get("note").and_then(Value::as_str) {
        Some(earlier) => format!("{earlier} {note}"),
        None => note.to_owned(),
    };
    members.insert("note".to_owned(), json!(note));
    Value::Object(members)
}

/// Members of an unsent upload, with its own action and flag
///
/// The inner drop or stop judged a flash that never began
fn unsent_members(failure: &Failure, (action, uncertain): (ErrorAction, bool)) -> Value {
    let mut members = with_note(failure, UNSENT_NOTE);
    if let Value::Object(members) = &mut members {
        members.insert("action".to_owned(), json!(action));
        members.insert("target_state_uncertain".to_owned(), json!(uncertain));
    }
    members
}

/// Text of an action, one arm per word
fn action_step(action: ErrorAction) -> &'static str {
    match action {
        ErrorAction::Retry => RETRY,
        ErrorAction::RetryLater => RETRY_LATER,
        ErrorAction::CheckTarget => CHECK_TARGET,
        ErrorAction::AcquireControl => ACQUIRE_CONTROL,
        ErrorAction::Reattach => REATTACH,
        ErrorAction::ReplugProbe => REPLUG_PROBE,
        ErrorAction::FixRequest => FIX_REQUEST,
        ErrorAction::FixSetup => FIX_SETUP,
        ErrorAction::Confirm => CONFIRM,
        ErrorAction::Stop => STOP,
    }
}

/// View members in order, absent as null
fn members(
    reason: Option<&String>,
    action: ErrorAction,
    uncertain: bool,
    origin: Option<&Lenient<opi_protocol::ErrorOrigin>>,
) -> [(&'static str, Value); 4] {
    [
        ("reason", json!(reason)),
        ("action", json!(action)),
        ("target_state_uncertain", json!(uncertain)),
        ("origin", json!(origin)),
    ]
}

#[cfg(test)]
pub(crate) mod tests;
