//! Flash tools: read the image file and program it

use std::sync::atomic::{AtomicBool, Ordering};

use opi_client::{ClientError, Event, Session};
use opi_protocol::{FlashOutcome, FlashRegion, FlashResult, Lenient, SessionId};
use rmcp::model::JsonObject;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::address::Address;
use super::pick::Pick;
use super::{FlashArgs, arguments, hex_field, json, poll, with_board};
use crate::accept::{Allowed, Guarded};
use crate::failure::{ERASED_NOTE, Failure};
use crate::hub::Hub;
use crate::progress::Progress;
use crate::reads::{FileKind, ReadFolders};

pub(super) async fn flash_program(
    hub: &Hub,
    pick: &Pick<'_>,
    folders: &ReadFolders,
    allowed: &Allowed,
    arguments_: JsonObject,
    cancel: &CancellationToken,
    progress: &Progress,
) -> Result<Value, Failure> {
    let args: FlashArgs = arguments(arguments_)?;
    let image = read_image(folders, &args).await?;
    let Some(session_id) = pick.session(args.session_id).await? else {
        return Ok(poll::cancelled());
    };
    let Some(guarded) = allowed
        .guard(
            hub,
            session_id,
            args.accept_failed_checks.as_ref(),
            cancel,
            None,
        )
        .await?
    else {
        return Ok(poll::cancelled());
    };
    let reply = program(
        hub, allowed, session_id, &args, image, &guarded, cancel, progress,
    )
    .await?;
    Ok(reply.unwrap_or_else(poll::cancelled))
}

/// Image file of a flash, read inside the allowed folders
pub(super) async fn read_image(
    folders: &ReadFolders,
    args: &FlashArgs,
) -> Result<Vec<u8>, Failure> {
    folders
        .read(&args.path, FileKind::Image(args.format))
        .await
        .map_err(|error| Failure::argument("path", error.to_string()))
}

/// What was sent: the program result, or the erase that stopped it
enum Sent {
    Programmed(FlashResult),
    EraseFailed(Failure),
}

/// Program guarded image as `flash_program`, None if cancelled first
#[expect(
    clippy::too_many_arguments,
    reason = "the call's progress handle rides beside its cancel token"
)]
pub(super) async fn program(
    hub: &Hub,
    allowed: &Allowed,
    session_id: SessionId,
    args: &FlashArgs,
    image: Vec<u8>,
    guarded: &Guarded,
    cancel: &CancellationToken,
    progress: &Progress,
) -> Result<Option<Value>, Failure> {
    let format = args.format;
    let verify = args.verify;
    let base_address = args.base_address.map(|Address(address)| address);
    let token = args.erase.then(|| guarded.erase_token()).transpose()?;
    let erased = AtomicBool::new(false);
    let sent = hub
        .send_change(cancel, |client| {
            let acceptance = guarded.acceptance.clone();
            let erased = &erased;
            async move {
                let session = client.session(session_id);
                if let Some(token) = token {
                    let acceptance = acceptance.clone();
                    let erase = async |session: Session<'_>| match acceptance {
                        Some(acceptance) => {
                            session
                                .erase_accepted(FlashRegion::Main, Some(token), acceptance)
                                .await
                        }
                        None => session.erase(FlashRegion::Main, Some(token)).await,
                    };
                    let result = watched(session, progress, erase).await?;
                    if let Some(failure) = erase_stop(result) {
                        return Ok(Sent::EraseFailed(failure));
                    }
                    erased.store(true, Ordering::Relaxed);
                }
                let program = async |session: Session<'_>| match acceptance {
                    Some(acceptance) => {
                        session
                            .program_accepted(format, image, base_address, verify, acceptance)
                            .await
                    }
                    None => session.program(format, image, base_address, verify).await,
                };
                let result = watched(session, progress, program).await?;
                Ok(Sent::Programmed(result))
            }
        })
        .await;
    let erased = erased.load(Ordering::Relaxed);
    let flashed = match sent {
        Ok(Some(Sent::Programmed(flashed))) => flashed,
        Ok(Some(Sent::EraseFailed(failure))) => return Err(failure),
        Ok(None) => return Ok(None),
        Err(failure) => {
            let failure = hub.refused(failure, session_id);
            let failure = allowed.refused(hub, guarded, failure, cancel).await;
            return Err(after_erase(failure, erased));
        }
    };
    let mut reply = flash_reply(flashed).map_err(|failure| after_erase(failure, erased))?;
    if erased {
        reply["erased"] = Value::Bool(true);
    }
    Ok(Some(with_board(reply, guarded.board.clone())))
}

/// Run one mutating call, its flash progress reported when asked for
///
/// A watched call that fails before it ran the call is run plain,
/// so asking for progress never fails a flash that would work
async fn watched<T>(
    session: Session<'_>,
    progress: &Progress,
    call: impl AsyncFnOnce(Session<'_>) -> Result<T, ClientError>,
) -> Result<T, ClientError> {
    if !progress.wanted() {
        return call(session).await;
    }
    let mut call = Some(call);
    let watched = session
        .call_with_events(
            async |session| match call.take() {
                Some(call) => call(session).await,
                None => Err(ClientError::Closed),
            },
            |event| {
                if let Event::FlashProgress(report) = event {
                    progress.flashed(&report);
                }
            },
        )
        .await;
    match call {
        Some(call) => call(session).await,
        None => watched,
    }
}

/// Failure of the flash, noted when the main flash was erased before it
fn after_erase(failure: Failure, erased: bool) -> Failure {
    if erased {
        failure.noted(ERASED_NOTE)
    } else {
        failure
    }
}

/// Failure in the erase result, which stops the flash before the program
fn erase_stop(result: FlashResult) -> Option<Failure> {
    match result.outcome {
        Lenient::Known(FlashOutcome::Erased) => None,
        Lenient::Known(
            FlashOutcome::Verified | FlashOutcome::Programmed | FlashOutcome::VerifyFailed,
        )
        | Lenient::Unknown(_) => flash_reply(result).err(),
    }
}

/// Flash result JSON, a bad readback, unknown or erase outcome an error
fn flash_reply(result: FlashResult) -> Result<Value, Failure> {
    let reply = json(&result);
    let reply = match result.affected_address {
        Some(address) => hex_field(reply, "affected_address", address),
        None => reply,
    };
    match result.outcome {
        Lenient::Known(FlashOutcome::Verified | FlashOutcome::Programmed) => Ok(reply),
        Lenient::Known(FlashOutcome::VerifyFailed) => Err(Failure::Flash {
            unknown_outcome: None,
            result: reply,
        }),
        Lenient::Known(FlashOutcome::Erased) => Err(Failure::Flash {
            unknown_outcome: reply["outcome"].as_str().map(str::to_owned),
            result: reply,
        }),
        Lenient::Unknown(outcome) => Err(Failure::Flash {
            unknown_outcome: Some(outcome),
            result: reply,
        }),
    }
}

#[cfg(test)]
mod tests;
