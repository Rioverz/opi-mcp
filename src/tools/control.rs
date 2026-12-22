//! Run control tools: halt, run, reset and breakpoints

use opi_protocol::BreakpointKind;
use rmcp::model::JsonObject;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::address::Address;
use super::pick::Pick;
use super::results::{Acked, BoardAcked};
use super::{BreakpointArgs, HaltArgs, ResetArgs, RunArgs, arguments, json, poll, raced, status};
use crate::accept;
use crate::failure::Failure;
use crate::hub::Hub;

#[derive(Debug, Clone, Copy)]
pub(super) enum Control {
    Halt,
    Run,
    Reset,
}

pub(super) async fn control(
    hub: &Hub,
    pick: &Pick<'_>,
    arguments_: JsonObject,
    control: Control,
    cancel: &CancellationToken,
) -> Result<Value, Failure> {
    let (session_id, timeout_ms, halt, step) = match control {
        Control::Halt => {
            let HaltArgs {
                session_id,
                timeout_ms,
            } = arguments(arguments_)?;
            (session_id, timeout_ms, false, false)
        }
        Control::Run => {
            let RunArgs { session_id, step } = arguments(arguments_)?;
            (session_id, None, false, step)
        }
        Control::Reset => {
            let ResetArgs {
                session_id,
                halt,
                timeout_ms,
            } = arguments(arguments_)?;
            // The halt's wait means nothing to a reset that runs on
            if timeout_ms.is_some() && !halt {
                return Err(Failure::argument(
                    "timeout_ms",
                    "timeout_ms needs halt true",
                ));
            }
            (session_id, timeout_ms, halt, false)
        }
    };
    let Some(session_id) = pick.session(session_id).await? else {
        return Ok(poll::cancelled());
    };
    // Only the reset destroys, so only its answer names the board
    let board = match control {
        Control::Reset => {
            let Some(status) = Box::pin(raced(cancel, status(hub, session_id)))
                .await
                .transpose()?
            else {
                return Ok(poll::cancelled());
            };
            Some(accept::board(&status))
        }
        Control::Halt | Control::Run => None,
    };
    let Some(ack) = hub
        .send_change(cancel, |client| async move {
            let session = client.session(session_id);
            match control {
                Control::Halt => session.halt(timeout_ms).await,
                Control::Run if step => session.step().await,
                Control::Run => session.run().await,
                Control::Reset if halt => session.reset_halt(timeout_ms).await,
                Control::Reset => session.reset().await,
            }
        })
        .await
        .map_err(|failure| {
            // Mark only a step (a halt timeout shares the code)
            let failure = if step { failure.halt_first() } else { failure };
            hub.refused(failure, session_id)
        })?
    else {
        return Ok(poll::cancelled());
    };
    Ok(match board {
        Some(board) => json(BoardAcked::of(&ack, board)),
        None => json(Acked::from(ack)),
    })
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Breakpoint {
    Set,
    Clear,
}

pub(super) async fn breakpoint(
    hub: &Hub,
    pick: &Pick<'_>,
    arguments_: JsonObject,
    change: Breakpoint,
    cancel: &CancellationToken,
) -> Result<Value, Failure> {
    let BreakpointArgs {
        session_id,
        address: Address(address),
    } = arguments(arguments_)?;
    let Some(session_id) = pick.session(session_id).await? else {
        return Ok(poll::cancelled());
    };
    let Some(ack) = hub
        .send_change(cancel, |client| async move {
            let session = client.session(session_id);
            match change {
                Breakpoint::Set => {
                    session
                        .set_breakpoint(address, BreakpointKind::Hardware)
                        .await
                }
                Breakpoint::Clear => session.clear_breakpoint(address).await,
            }
        })
        .await
        .map_err(|failure| hub.refused(failure, session_id))?
    else {
        return Ok(poll::cancelled());
    };
    Ok(json(Acked::from(ack)))
}
