//! Where the target stopped: stop reason, pc, function and registers

use opi_protocol::{RegisterValue, RunState, SessionId, SessionStatus};
use opi_symbols::{Kind as SymbolKind, Symbols};
use rmcp::model::JsonObject;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::address::hex_value;
use super::pick::{Pick, session_schema};
use super::{arguments, json, poll, raced, status, symbols};
use crate::failure::Failure;
use crate::hub::Hub;
use crate::reads::ReadFolders;

/// Role name of the program counter, every core answers to it
const PC: &str = "pc";

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct StopArgs {
    #[serde(default)]
    #[schemars(schema_with = "session_schema")]
    session_id: Option<SessionId>,
    /// ELF file path on this machine, inside the --allow-read folders
    #[serde(default)]
    elf: Option<String>,
    /// Also every core register by name
    #[serde(default)]
    registers: bool,
}

/// Function holding an address with offset and other names in range
#[derive(Debug, PartialEq, Eq)]
struct Held {
    name: String,
    offset: u64,
    aliases: Vec<String>,
}

/// Stop state in one reply, never halts or runs the target
pub(super) async fn stop_info(
    hub: &Hub,
    pick: &Pick<'_>,
    folders: &ReadFolders,
    arguments_: JsonObject,
    cancel: &CancellationToken,
) -> Result<Value, Failure> {
    let StopArgs {
        session_id,
        elf,
        registers,
    } = arguments(arguments_)?;
    // A bad path fails before any opi-hub call
    let symbols = match elf {
        Some(path) => Some(symbols::load(folders, path, "elf").await?),
        None => None,
    };
    let Some(session_id) = pick.session(session_id).await? else {
        return Ok(poll::cancelled());
    };
    // Reads only, raced with cancel as one wait
    let reads = stop_reads(hub, session_id, symbols.as_ref(), registers, cancel);
    let Some(Some(reply)) = Box::pin(raced(cancel, reads)).await.transpose()? else {
        return Ok(poll::cancelled());
    };
    Ok(Value::Object(reply))
}

/// Status, stop info and registers on request, None once cancelled
async fn stop_reads(
    hub: &Hub,
    session_id: SessionId,
    symbols: Option<&Symbols>,
    registers: bool,
    cancel: &CancellationToken,
) -> Result<Option<Map<String, Value>>, Failure> {
    let status = status(hub, session_id).await?;
    let Some((mut reply, _)) = status_info(hub, session_id, &status, symbols, cancel).await? else {
        return Ok(None);
    };
    if registers && status.run_state == RunState::Halted {
        let listed = hub
            .run(|client| async move { client.session(session_id).list_registers().await })
            .await
            .map_err(|failure| hub.refused(failure, session_id))?;
        reply.insert(
            "registers".into(),
            Value::Object(register_map(&listed.registers)),
        );
    }
    Ok(Some(reply))
}

/// Stop info of a status, pc read when halted and given when readable
///
/// None once cancelled in pc read
pub(super) async fn status_info(
    hub: &Hub,
    session_id: SessionId,
    status: &SessionStatus,
    symbols: Option<&Symbols>,
    cancel: &CancellationToken,
) -> Result<Option<(Map<String, Value>, Option<u64>)>, Failure> {
    let mut reply = Map::new();
    reply.insert("stop_reason".into(), json(&status.stop_reason));
    if let Some(summary) = not_halted(status) {
        reply.insert("halted".into(), Value::Bool(false));
        reply.insert("summary".into(), Value::from(summary));
        return Ok(Some((reply, None)));
    }
    reply.insert("halted".into(), Value::Bool(true));
    let read = hub.run(|client| async move { client.session(session_id).read_register(PC).await });
    let Some(pc) = Box::pin(raced(cancel, read))
        .await
        .transpose()
        .map_err(|failure| hub.refused(failure, session_id))?
    else {
        return Ok(None);
    };
    let reason = reason(status);
    let summary = if pc.available {
        reply.insert("pc".into(), Value::from(hex_value(pc.value)));
        let at = halted_at(reason.as_deref(), pc.value);
        if let Some(symbols) = symbols {
            if let Some(held) = function_at(symbols, pc.value) {
                let summary = format!("{at} in {}+{:#x}", held.name, held.offset);
                reply.insert("function".into(), Value::from(held.name));
                reply.insert("offset".into(), Value::from(hex_value(held.offset)));
                if !held.aliases.is_empty() {
                    reply.insert("aliases".into(), json(held.aliases));
                }
                summary
            } else {
                reply.insert("function".into(), Value::Null);
                format!("{at} in no function")
            }
        } else {
            at
        }
    } else {
        pc_unreadable(reason.as_deref())
    };
    reply.insert("summary".into(), Value::from(summary));
    Ok(Some((reply, pc.available.then_some(pc.value))))
}

/// Stop reason as the status writes it, None when absent
fn reason(status: &SessionStatus) -> Option<String> {
    match json(&status.stop_reason) {
        Value::String(reason) => Some(reason),
        _ => None,
    }
}

fn halted_at(reason: Option<&str>, pc: u64) -> String {
    match reason {
        Some(reason) => format!("halted ({reason}) at {}", hex_value(pc)),
        None => format!("halted at {}", hex_value(pc)),
    }
}

fn pc_unreadable(reason: Option<&str>) -> String {
    match reason {
        Some(reason) => format!("halted ({reason}), pc not readable"),
        None => "halted, pc not readable".to_owned(),
    }
}

/// Summary of a target not halted naming the next step, None if halted
fn not_halted(status: &SessionStatus) -> Option<String> {
    Some(match &status.run_state {
        RunState::Running => {
            "running: call opi_debug_halt, or opi_debug_wait_halt after a breakpoint".into()
        }
        RunState::Detached => match json(&status.detached_reason) {
            Value::String(reason) => {
                format!("detached ({reason}): attach again with opi_session_attach")
            }
            _ => "detached: attach again with opi_session_attach".into(),
        },
        RunState::LockedUp => "locked up: opi_debug_reset restarts it".into(),
        RunState::Recovering => "recovering: call again shortly".into(),
        RunState::Unknown(name) => format!("state {name}: no stop info"),
        RunState::Halted => return None,
    })
}

/// Function symbols holding the address, first name wins, others aliases
fn function_at(symbols: &Symbols, address: u64) -> Option<Held> {
    let mut held: Vec<_> = symbols
        .at(address)
        .into_iter()
        .filter(|(symbol, _)| symbol.kind == SymbolKind::Function)
        .collect();
    held.sort_by(|(left, _), (right, _)| left.name.cmp(&right.name));
    let mut names = held.into_iter();
    let (first, offset) = names.next()?;
    Some(Held {
        name: first.name.clone(),
        offset,
        aliases: names.map(|(symbol, _)| symbol.name.clone()).collect(),
    })
}

/// Available registers, name to 0x hex value
fn register_map(registers: &[RegisterValue]) -> Map<String, Value> {
    registers
        .iter()
        .filter(|register| register.available)
        .map(|register| {
            (
                register.name.clone(),
                Value::from(hex_value(register.value)),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests;
