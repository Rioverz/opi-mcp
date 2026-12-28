//! Run to a function or address: set, run, wait, clear, stop info

use std::ops::ControlFlow;

use opi_protocol::{RunState, SessionId, SessionStatus};
use opi_symbols::{Kind as SymbolKind, Symbols};
use rmcp::model::JsonObject;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::address::{Address, hex_value};
use super::pick::{Pick, session_schema};
use super::poll::{
    Change, Poll, Stop, StopWait, cancelled, change, clears_after, halt, millis, read_status,
    running, set, status_now, wait_stop,
};
use super::stop::status_info;
use super::{arguments, json, symbols, timeout, timeout_schema};
use crate::failure::{Failure, nothing_run};
use crate::hub::Hub;
use crate::progress::Progress;
use crate::reads::ReadFolders;
use crate::state::{self, state_step};

/// Progress message of the run to a location
const RUN_TO_WAIT: &str = "running to the location";

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RunToArgs {
    #[serde(default)]
    #[schemars(schema_with = "session_schema")]
    session_id: Option<SessionId>,
    /// Function name; needs elf
    #[serde(default)]
    symbol: Option<String>,
    /// Instruction address, a number or 0x hex string, when no symbol is given
    ///
    /// Odd is reached at the even pc below
    #[serde(default)]
    address: Option<Address>,
    /// ELF file path on this machine, inside the --allow-read folders
    #[serde(default)]
    elf: Option<String>,
    #[schemars(schema_with = "timeout_schema")]
    timeout_ms: u64,
}

/// What to run to, before the ELF is read
enum Target {
    Symbol(String),
    Address(u64),
}

/// How the call ended once the breakpoint was set
enum End {
    /// Deadline passed before the run
    NoRun,
    /// The core stopped moving
    Stopped(SessionStatus),
    /// Still moving at the deadline
    TimedOut(SessionStatus),
    /// A status read was cut
    Cut,
}

/// One run to call
struct RunTo<'a> {
    hub: &'a Hub,
    poll: Poll<'a>,
    session_id: SessionId,
    address: u64,
    timeout_ms: u64,
    symbols: Option<Symbols>,
}

/// Run to a function or address, clear, say where it stopped
pub(super) async fn run_to(
    hub: &Hub,
    pick: &Pick<'_>,
    folders: &ReadFolders,
    arguments_: JsonObject,
    cancel: &CancellationToken,
    progress: &Progress,
) -> Result<Value, Failure> {
    let RunToArgs {
        session_id,
        symbol,
        address,
        elf,
        timeout_ms,
    } = arguments(arguments_)?;
    let timeout = timeout(timeout_ms)?;
    let target = match (symbol, address) {
        (Some(name), None) => Target::Symbol(name),
        (None, Some(Address(address))) => Target::Address(address),
        (Some(_), Some(_)) => {
            return Err(Failure::argument(
                "symbol",
                "give symbol or address, not both",
            ));
        }
        (None, None) => return Err(Failure::argument("symbol", "give symbol or address")),
    };
    // A bad path or name fails before any opi-hub call
    let symbols = match elf {
        Some(path) => Some(symbols::load(folders, path, "elf").await?),
        None => None,
    };
    let address = match (target, &symbols) {
        (Target::Address(address), _) => address,
        (Target::Symbol(name), Some(symbols)) => function_address(symbols, &name)?,
        (Target::Symbol(_), None) => return Err(Failure::argument("elf", "symbol needs elf")),
    };
    let Some(poll) = Poll::connected(hub, timeout, cancel).await? else {
        return Ok(cancelled());
    };
    progress.waiting(RUN_TO_WAIT, millis(timeout));
    let Some(session_id) = pick.session_in(session_id, &poll).await? else {
        return Ok(cancelled());
    };
    let call = RunTo {
        hub,
        poll,
        session_id,
        address,
        timeout_ms,
        symbols,
    };
    match Box::pin(call.run()).await {
        Ok(reply) => Ok(Value::Object(reply)),
        Err(Stop::Cancelled) => Ok(cancelled()),
        Err(Stop::Failed(failure)) => Err(call.poll.left(hub, session_id, failure).await),
    }
}

/// The one address of the function with the name
fn function_address(symbols: &Symbols, name: &str) -> Result<u64, Failure> {
    let mut addresses: Vec<u64> = symbols
        .by_name(name)
        .into_iter()
        .filter(|symbol| symbol.kind == SymbolKind::Function)
        .map(|symbol| symbol.address)
        .collect();
    addresses.sort_unstable();
    addresses.dedup();
    match addresses[..] {
        [address] => Ok(address),
        [] => Err(Failure::argument(
            "symbol",
            format!("no function {name} in the ELF; give the exact name of a function"),
        )),
        _ => {
            let listed: Vec<String> = addresses.into_iter().map(hex_value).collect();
            Err(Failure::argument(
                "symbol",
                format!("{name} is at {}: pass address", listed.join(", ")),
            ))
        }
    }
}

impl RunTo<'_> {
    async fn run(&self) -> Result<Map<String, Value>, Stop> {
        if self.poll.cancelled() {
            return Err(Stop::Cancelled);
        }
        let start = read_status(self.hub, &self.poll, self.session_id).await?;
        let (start, resume) = match start.run_state {
            RunState::Halted => (start, false),
            // Halted first: a set on a running RISC-V core is not shown to work
            RunState::Running | RunState::NotRead => {
                match halt(self.hub, &self.poll, self.session_id).await? {
                    ControlFlow::Continue(halted) => (halted, true),
                    ControlFlow::Break(stopped) => {
                        let info = self.stop_info(&stopped).await;
                        let Some(did) = self.poll.did_before(&stopped) else {
                            return info;
                        };
                        return match info {
                            Ok(mut reply) => {
                                add_to_summary(&mut reply, &format!("; {did}"));
                                Ok(reply)
                            }
                            Err(Stop::Failed(failure)) => {
                                Err(Stop::Failed(failure.with_core(did.to_owned())))
                            }
                            Err(stop) => Err(stop),
                        };
                    }
                }
            }
            RunState::Recovering
            | RunState::Detached
            | RunState::LockedUp
            | RunState::Unknown(_) => return self.stop_info(&start).await,
        };
        // Nothing set or run past the deadline
        if self.poll.expired() {
            return Ok(no_run_reply(&start, self.timeout_ms));
        }
        set(self.hub, &self.poll, self.session_id, self.address, resume).await?;
        let end = match self.after_set().await {
            Ok(end) => end,
            Err(Stop::Failed(failure)) if clears_after(&failure) => {
                // Try one clear and keep the failure
                let _ = self.change(Change::Clear).await;
                return Err(Stop::Failed(failure));
            }
            Err(stop) => return Err(stop),
        };
        let remains = self.clear().await?;
        let mut reply = match end {
            End::NoRun => no_run_reply(&start, self.timeout_ms),
            End::Stopped(status) => self.stop_info(&status).await?,
            End::TimedOut(status) => timed_out_reply(Some(&status), self.timeout_ms),
            End::Cut => match status_now(self.hub, &self.poll, self.session_id).await? {
                Some(status) if !running(&status) => self.stop_info(&status).await?,
                status => timed_out_reply(status.as_ref(), self.timeout_ms),
            },
        };
        if remains {
            add_to_summary(&mut reply, &may_remain(self.address));
        }
        if let Some(ran_on) = self.poll.ran_on() {
            add_to_summary(&mut reply, &format!("; {ran_on}"));
        }
        Ok(reply)
    }

    /// Run, then wait until the core stops moving or the call ends
    async fn after_set(&self) -> Result<End, Stop> {
        // Nothing run past the deadline
        if self.poll.expired() {
            return Ok(End::NoRun);
        }
        self.change(Change::Run).await?;
        match wait_stop(self.hub, &self.poll, self.session_id).await {
            Ok(StopWait::Stopped(status)) => Ok(End::Stopped(status)),
            Ok(StopWait::TimedOut(status)) => Ok(End::TimedOut(status)),
            Ok(StopWait::Cut(_)) => Ok(End::Cut),
            Ok(StopWait::Cancelled) => Err(Stop::Cancelled),
            Err(failure) => Err(Stop::Failed(failure)),
        }
    }

    /// Clear the breakpoint, true when opi-hub refused it so it may remain
    async fn clear(&self) -> Result<bool, Stop> {
        match self.change(Change::Clear).await {
            Ok(()) => Ok(false),
            Err(Stop::Failed(failure)) if clears_after(&failure) => Ok(true),
            Err(stop) => Err(stop),
        }
    }

    async fn change(&self, change_: Change) -> Result<(), Stop> {
        change(self.hub, &self.poll, self.session_id, self.address, change_).await
    }

    /// Stop info of the status, reached at the address or its even half-word
    async fn stop_info(&self, status: &SessionStatus) -> Result<Map<String, Value>, Stop> {
        let info = status_info(
            self.hub,
            self.session_id,
            status,
            self.symbols.as_ref(),
            self.poll.cancel(),
        );
        let Some((mut reply, pc)) = info.await? else {
            return Err(Stop::Cancelled);
        };
        reply.insert("reached".into(), Value::Bool(at_address(pc, self.address)));
        Ok(reply)
    }
}

/// Words at the end of the summary of the reply
fn add_to_summary(reply: &mut Map<String, Value>, words: &str) {
    if let Some(Value::String(summary)) = reply.get_mut("summary") {
        summary.push_str(words);
    }
}

/// Pc at the address, or at it with the Arm Thumb bit cleared
fn at_address(pc: Option<u64>, address: u64) -> bool {
    pc.is_some_and(|pc| pc == address || pc == address & !1)
}

/// Reply when the deadline passed before the run, the target halted
fn no_run_reply(start: &SessionStatus, timeout_ms: u64) -> Map<String, Value> {
    let mut reply = Map::new();
    reply.insert("halted".into(), Value::Bool(true));
    reply.insert("reached".into(), Value::Bool(false));
    reply.insert("stop_reason".into(), json(&start.stop_reason));
    reply.insert("summary".into(), Value::from(no_run(timeout_ms)));
    reply
}

/// Reply when the core still moved at the deadline, or no status was read
fn timed_out_reply(last: Option<&SessionStatus>, timeout_ms: u64) -> Map<String, Value> {
    let mut reply = Map::new();
    reply.insert(
        "halted".into(),
        last.and_then(|status| state::halted(&status.run_state))
            .into(),
    );
    reply.insert("reached".into(), Value::Bool(false));
    reply.insert(
        "stop_reason".into(),
        last.map_or(Value::Null, |status| json(&status.stop_reason)),
    );
    reply.insert(
        "summary".into(),
        Value::from(timed_out(last.map(|status| &status.run_state), timeout_ms)),
    );
    reply
}

pub(super) fn no_run(timeout_ms: u64) -> String {
    format!("{}; opi_debug_run lets it run", nothing_run(timeout_ms))
}

/// Timeout summary by the last state read, None when not known
fn timed_out(last: Option<&RunState>, timeout_ms: u64) -> String {
    state_step(last, false).after(timeout_ms)
}

fn may_remain(address: u64) -> String {
    format!(
        "; breakpoint at {} may remain: opi_breakpoint_clear",
        hex_value(address)
    )
}

#[cfg(test)]
mod tests;
