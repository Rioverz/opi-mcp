//! Live event feed of newest session events and lost count

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use opi_client::Event;
use opi_protocol::{
    FlashProgress, HubStopping, Notice, SessionControlChanged, SessionOperation,
    SessionStateChanged, SessionTargetRecovered,
};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::Serialize;
use serde_json::{Value, json};

/// Kept event count
pub const KEPT: usize = 1_000;

/// opi-hub start tolerance
///
/// Covers status reply travel and clock reads
const HUB_START_MARGIN: Duration = Duration::from_secs(1);

/// opi-hub process reached by a connection
#[derive(Debug, Clone, Copy)]
pub struct HubId {
    pid: u64,
    uptime: Duration,
    at: Instant,
}

impl HubId {
    /// opi-hub process from status reply
    ///
    ///   at: local time of reply
    pub fn new(pid: u64, uptime_ms: u64, at: Instant) -> Self {
        Self {
            pid,
            uptime: Duration::from_millis(uptime_ms),
            at,
        }
    }

    /// Same pid and start time as the later reply
    fn same(&self, later: &HubId) -> bool {
        let expected = self.uptime + later.at.saturating_duration_since(self.at);
        self.pid == later.pid && expected.abs_diff(later.uptime) <= HUB_START_MARGIN
    }
}

/// Kept events and lost count
#[derive(Debug, Default)]
pub struct Feed {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    events: VecDeque<Value>,
    lost: u64,
    /// Event sequence reached across connections
    seq: Option<u64>,
    hub: Option<HubId>,
    lost_unknown: bool,
}

/// Events read result
#[derive(Debug, Serialize, JsonSchema, PartialEq)]
pub struct Batch {
    #[schemars(schema_with = "events_schema")]
    pub events: Vec<Value>,
    /// Events lost since last read
    ///
    /// Pushed out or skipped by overflow
    /// Missed across reconnect to same hub
    #[schemars(description = "Events lost since the last read")]
    pub lost: u64,
    /// Loss not countable since last read
    #[schemars(description = "True when some lost events could not be counted")]
    pub lost_unknown: bool,
}

/// Events as opi-hub notifications, the methods an open list
fn events_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "array",
        "items": {
            "type": "object",
            "properties": {"method": {"type": "string"}, "params": {}},
            "required": ["method", "params"],
        },
    })
}

impl Feed {
    /// Count gap before new connection subscription
    ///
    ///   hub: opi-hub reached, none when its status failed
    pub fn subscribed(&self, seq: u64, hub: Option<HubId>) {
        let mut state = self.lock();
        if let Some(reached) = state.seq {
            let same = matches!((state.hub, hub), (Some(kept), Some(new)) if kept.same(&new));
            state.count(missed(reached, seq, same));
        }
        state.seq = Some(seq);
        state.hub = hub;
    }

    /// Resume after overflow on same connection
    pub fn resume(&self, seq: u64) {
        let mut state = self.lock();
        if let Some(reached) = state.seq {
            state.count(missed(reached, seq, true));
        }
        state.seq = Some(seq);
    }

    /// Keep event, drop oldest when full
    pub fn push(&self, event: Value) {
        let mut state = self.lock();
        if let Some(seq) = event["params"]["event_seq"].as_u64() {
            state.seq = Some(seq);
        }
        if state.events.len() == KEPT {
            state.events.pop_front();
            state.lost += 1;
        }
        state.events.push_back(event);
    }

    /// Take oldest events up to limit, all without limit, and lost count
    pub fn take(&self, limit: Option<usize>) -> Batch {
        let mut state = self.lock();
        let count = limit.map_or(state.events.len(), |limit| limit.min(state.events.len()));
        Batch {
            events: state.events.drain(..count).collect(),
            lost: std::mem::take(&mut state.lost),
            lost_unknown: std::mem::take(&mut state.lost_unknown),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl State {
    /// Add known gap or mark loss unknown
    fn count(&mut self, missed: Option<u64>) {
        match missed {
            Some(count) => self.lost += count,
            None => self.lost_unknown = true,
        }
    }
}

/// Events missed from reached to seq
///
/// None for another hub or seq below reached
fn missed(reached: u64, seq: u64, same_hub: bool) -> Option<u64> {
    (same_hub && seq >= reached).then(|| seq - reached)
}

/// Event as opi-hub notification JSON, overflow events not kept
pub fn notification(event: Event) -> Option<Value> {
    fn of<N: Notice>(params: &N::Params) -> Value {
        json!({"method": N::NOTIFICATION.name(), "params": params})
    }
    Some(match event {
        Event::StateChanged(params) => of::<SessionStateChanged>(&params),
        Event::ControlChanged(params) => of::<SessionControlChanged>(&params),
        Event::Operation(params) => of::<SessionOperation>(&params),
        Event::TargetRecovered(params) => of::<SessionTargetRecovered>(&params),
        Event::FlashProgress(params) => of::<FlashProgress>(&params),
        Event::HubStopping(params) => of::<HubStopping>(&params),
        Event::Unknown { method, params } | Event::Unreadable { method, params, .. } => {
            json!({"method": method, "params": params})
        }
        Event::Overflowed(_) | Event::ClientOverflowed { .. } => return None,
    })
}

/// Event ends its subscription
pub fn overflowed(event: &Event) -> bool {
    matches!(event, Event::Overflowed(_) | Event::ClientOverflowed { .. })
}

#[cfg(test)]
mod tests;
