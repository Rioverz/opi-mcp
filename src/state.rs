//! State of the core in words, and the next step for it

use std::fmt;

use opi_protocol::RunState;

/// State of the core in words, and the next step for it
#[derive(Debug)]
pub struct StateStep {
    pub words: &'static str,
    pub step: &'static str,
}

impl StateStep {
    /// Words and step of a wait that ended by its timeout
    pub fn after(&self, timeout_ms: u64) -> String {
        format!("target {} after {timeout_ms} ms: {}", self.words, self.step)
    }
}

impl fmt::Display for StateStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "target {}: {}", self.words, self.step)
    }
}

/// Whether the core is halted, None when its state is not known
pub fn halted(state: &RunState) -> Option<bool> {
    match state {
        RunState::Halted => Some(true),
        RunState::Running | RunState::LockedUp | RunState::Detached | RunState::Recovering => {
            Some(false)
        }
        RunState::NotRead | RunState::Unknown(_) => None,
    }
}

/// Words and next step for the last state read, None when not known
///
///   `reads_text`: the call reads RTT text, a running core can give more
pub fn state_step(read: Option<&RunState>, reads_text: bool) -> StateStep {
    let (words, step) = match read {
        Some(RunState::Running) if reads_text => {
            ("running", "opi_rtt_read for more, opi_debug_halt to stop")
        }
        Some(RunState::Running) => (
            "running",
            "opi_debug_halt, then opi_debug_stop_reason; or opi_debug_wait_halt if a breakpoint is set",
        ),
        Some(RunState::Halted) => ("halted", "opi_debug_stop_reason says why"),
        Some(RunState::LockedUp) => (
            "locked up",
            "opi_debug_halt, then opi_debug_stack_trace; if it has no frames, opi_debug_stop_reason with registers true",
        ),
        Some(RunState::Detached) => ("detached", "opi_session_attach"),
        Some(RunState::Recovering) => ("recovering", "opi_debug_stop_reason shortly"),
        // Another status read alone can say the same again
        Some(RunState::NotRead) => (
            "state not known",
            "opi_debug_halt if a halted core is fine, then opi_debug_stop_reason",
        ),
        Some(RunState::Unknown(_)) | None => ("state not known", "opi_debug_stop_reason"),
    };
    StateStep { words, step }
}
