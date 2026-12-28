//! Flash tools: read the image file, then program or compare it

use std::sync::atomic::{AtomicBool, Ordering};

use opi_client::{ClientError, Event, ProgramOptions, Session, Upload, VerifyOptions};
use opi_protocol::{
    FlashOutcome, FlashRegion, FlashResult, ImageFormat, Lenient, SessionId, UserFileAcceptance,
};
use rmcp::model::JsonObject;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::address::Address;
use super::pick::Pick;
use super::results::Flashed;
use super::{FlashArgs, arguments, hex_field, json, poll};
use crate::accept::{Allowed, Guarded};
use crate::failure::{ERASED_NOTE, Failure};
use crate::hub::Hub;
use crate::progress::Progress;
use crate::reads::{FileKind, ReadFolders};

/// Program the image, or only compare it when the arguments say so
pub(super) async fn flash_image<T: DeserializeOwned + Into<FlashArgs>>(
    hub: &Hub,
    pick: &Pick<'_>,
    folders: &ReadFolders,
    allowed: &Allowed,
    arguments_: JsonObject,
    cancel: &CancellationToken,
    progress: &Progress,
) -> Result<Value, Failure> {
    let args: FlashArgs = arguments::<T>(arguments_)?.into();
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
///
/// A raw image without a base address and sections to skip in an image
/// that has none are refused before anything is sent
pub(super) async fn read_image(
    folders: &ReadFolders,
    args: &FlashArgs,
) -> Result<Vec<u8>, Failure> {
    if args.format == ImageFormat::Raw && args.base_address.is_none() {
        return Err(Failure::argument(
            "base_address",
            "a raw image needs base_address",
        ));
    }
    if args.format != ImageFormat::Elf && !args.skip_sections.is_empty() {
        return Err(Failure::argument(
            "skip_sections",
            "only an elf image has sections",
        ));
    }
    folders
        .read(&args.path, FileKind::Image(args.format))
        .await
        .map_err(|error| Failure::argument("path", error.to_string()))
}

/// What was sent: the program result, or the erase that stopped it
enum Sent {
    Programmed(FlashResult),
    EraseFailed(Failure),
    /// Cancelled once the upload was done, before any erase
    Cancelled,
}

/// Program or compare the guarded image, None if cancelled first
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
    let token = args.erase.then(|| guarded.erase_token()).transpose()?;
    let erased = AtomicBool::new(false);
    let uploaded = AtomicBool::new(false);
    let sent = hub
        .send_change(cancel, |client| {
            let acceptance = guarded.acceptance.clone();
            let erased = &erased;
            let uploaded = &uploaded;
            async move {
                let session = client.session(session_id);
                // In pieces before any erase, so a failed send changes nothing
                let upload = client.upload(image.as_slice()).await?;
                uploaded.store(true, Ordering::Relaxed);
                if cancel.is_cancelled() {
                    upload.discard().await.ok();
                    return Ok(Sent::Cancelled);
                }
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
                        upload.discard().await.ok();
                        return Ok(Sent::EraseFailed(failure));
                    }
                    erased.store(true, Ordering::Relaxed);
                }
                let result = send_image(session, &upload, args, acceptance, progress).await;
                // A failed discard is left: opi-hub drops the upload at disconnect
                upload.discard().await.ok();
                Ok(Sent::Programmed(result?))
            }
        })
        .await;
    // A compare leaves the flash and its debug info as they were
    if !args.compare && flash_sent(&sent, uploaded.load(Ordering::Relaxed)) {
        hub.flashed(session_id);
    }
    let erased = erased.load(Ordering::Relaxed);
    let flashed = match sent {
        Ok(Some(Sent::Programmed(flashed))) => flashed,
        Ok(Some(Sent::EraseFailed(failure))) => return Err(failure),
        Ok(Some(Sent::Cancelled) | None) => return Ok(None),
        Err(failure) => {
            let failure = unsent(failure, uploaded.load(Ordering::Relaxed));
            let failure = hub.refused(failure, session_id);
            let failure = allowed.refused(hub, guarded, failure, cancel).await;
            return Err(after_erase(failure, erased));
        }
    };
    let differs = Lenient::Known(FlashOutcome::VerifyFailed);
    let flashed = if args.compare && flashed.outcome == differs {
        flashed
    } else {
        flash_reply(flashed).map_err(|failure| after_erase(failure, erased))?
    };
    let board = guarded.board.clone();
    Ok(Some(json(Flashed::of(flashed, erased, board))))
}

/// Program or compare the uploaded image
async fn send_image(
    session: Session<'_>,
    upload: &Upload<'_>,
    args: &FlashArgs,
    accept_failed_checks: Option<UserFileAcceptance>,
    progress: &Progress,
) -> Result<FlashResult, ClientError> {
    let format = args.format;
    let base_address = args.base_address.map(|Address(address)| address);
    if args.compare {
        let options = VerifyOptions {
            skip_sections: args.skip_sections.clone(),
            accept_failed_checks,
        };
        let verify = async |session: Session<'_>| {
            session
                .verify_upload(format, upload, base_address, options.clone())
                .await
        };
        return watched(session, progress, verify).await;
    }
    let options = ProgramOptions {
        verify: args.verify,
        // Sent only when true, as an older hub refuses the member
        restore_unwritten: args.restore_unwritten.filter(|on| *on),
        preverify: args.preverify.then_some(true),
        disable_double_buffering: args.disable_double_buffering.then_some(true),
        skip_sections: args.skip_sections.clone(),
        reset: args.reset,
        accept_failed_checks,
        ..ProgramOptions::default()
    };
    let program = async |session: Session<'_>| {
        session
            .program_upload_with_options(format, upload, base_address, options.clone())
            .await
    };
    watched(session, progress, program).await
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

/// Whether the flash may have changed the target and its debug info
///
/// A hub refusal changed nothing, a hub error after a start is seen as
/// its Issued event, a drop or timeout after the upload may have flashed
fn flash_sent(sent: &Result<Option<Sent>, Failure>, uploaded: bool) -> bool {
    match sent {
        Ok(Some(Sent::Programmed(_) | Sent::EraseFailed(_))) => true,
        Ok(Some(Sent::Cancelled) | None) => false,
        Err(failure) => uploaded && !matches!(failure, Failure::Client(ClientError::Hub { .. })),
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

/// A drop, stop or timeout in the upload, which changed nothing
///
/// An opi-hub refusal keeps its own data
pub(super) fn unsent(failure: Failure, uploaded: bool) -> Failure {
    if uploaded || matches!(failure, Failure::Client(ClientError::Hub { .. })) {
        failure
    } else {
        Failure::Unsent(Box::new(failure))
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

/// Flash result that wrote the image, any other outcome an error
///
/// A bad readback, an unknown outcome or an erase outcome is the error
fn flash_reply(result: FlashResult) -> Result<FlashResult, Failure> {
    let unknown_outcome = match &result.outcome {
        Lenient::Known(FlashOutcome::Verified | FlashOutcome::Programmed) => return Ok(result),
        Lenient::Known(FlashOutcome::VerifyFailed) => None,
        Lenient::Known(outcome @ FlashOutcome::Erased) => json(outcome).as_str().map(str::to_owned),
        Lenient::Unknown(outcome) => Some(outcome.clone()),
    };
    let reply = json(&result);
    let reply = match result.affected_address {
        Some(address) => hex_field(reply, "affected_address", address),
        None => reply,
    };
    Err(Failure::Flash {
        unknown_outcome,
        result: reply,
    })
}

#[cfg(test)]
mod tests;
