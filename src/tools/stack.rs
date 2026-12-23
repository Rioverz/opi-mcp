//! Call stack of a halted core, debug info loaded from a local ELF

use std::sync::atomic::{AtomicBool, Ordering};

use opi_protocol::{
    DebugStackTraceResult, FrameLocation, MAX_STACK_FRAMES, SessionId, StackFrameInfo,
};
use rmcp::model::JsonObject;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::address::hex_value;
use super::flash::unsent;
use super::pick::{Pick, session_schema};
use super::{arguments, json, poll, raced, symbols};
use crate::failure::Failure;
use crate::hub::Hub;
use crate::reads::{FileKind, ReadFolders};

pub(super) const TOOL: &str = "opi_debug_stack_trace";

/// Argument that names the ELF to load
pub(super) const ELF: &str = "elf";

const MAX_FRAMES: &str = "max_frames";

/// Texts the debug engine puts in a function name when a walk fails
const ERROR_MARKS: [&str; 3] = [
    " : ERROR : ",
    " : ERROR: ",
    " (unwinding stopped due to an error)",
];

/// Start of the name of a frame the debug engine adds on an error
const ERROR_FRAME: &str = "UNWIND: ";

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct StackArgs {
    #[serde(default)]
    #[schemars(schema_with = "session_schema")]
    session_id: Option<SessionId>,
    /// ELF file path on this machine, inside the --allow-read folders
    #[serde(default)]
    elf: Option<String>,
    /// Most frames to walk (opi-hub walks 64 when left out)
    #[serde(default)]
    #[schemars(schema_with = "frames_schema")]
    max_frames: Option<u32>,
}

/// Frames innermost first, as opi-hub walked them
#[derive(Debug, Serialize, JsonSchema)]
pub(super) struct Stack {
    frames: Vec<Frame>,
    /// The walk reached the frame limit or the reply had no room for more
    truncated: bool,
    /// A function name carries an error text of the debug engine
    ended_on_error: bool,
    /// This call loaded the debug info of the ELF
    loaded: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
struct Frame {
    /// Function name, or <unknown function @ 0x...> when it has none
    function: String,
    /// Program counter as 0x hex
    pc: String,
    /// Inlined into the frame after it
    inlined: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Place")]
    location: Option<Place>,
}

#[derive(Debug, Serialize, JsonSchema)]
struct Place {
    file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    column: Option<u64>,
}

impl Stack {
    fn of(trace: DebugStackTraceResult, loaded: bool) -> Self {
        let frames: Vec<Frame> = trace.frames.into_iter().map(Frame::from).collect();
        Self {
            ended_on_error: frames.iter().any(Frame::ends_walk),
            frames,
            truncated: trace.truncated,
            loaded,
        }
    }
}

impl Frame {
    /// The function name carries an error text of the engine
    fn ends_walk(&self) -> bool {
        let name = self.function.as_str();
        name.starts_with(ERROR_FRAME) || ERROR_MARKS.iter().any(|mark| name.contains(mark))
    }
}

impl From<StackFrameInfo> for Frame {
    fn from(frame: StackFrameInfo) -> Self {
        Self {
            function: frame.function,
            pc: hex_value(frame.pc),
            inlined: frame.inlined,
            location: frame.location.map(Place::from),
        }
    }
}

impl From<FrameLocation> for Place {
    fn from(location: FrameLocation) -> Self {
        Self {
            file: location.file,
            line: location.line,
            column: location.column,
        }
    }
}

/// `max_frames` schema, the range opi-hub takes
pub(super) fn frames_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "integer",
        "minimum": 1,
        "maximum": MAX_STACK_FRAMES,
    })
}

/// Stack of the picked session, the ELF loaded first when given
pub(super) async fn stack_trace(
    hub: &Hub,
    pick: &Pick<'_>,
    folders: &ReadFolders,
    arguments_: JsonObject,
    cancel: &CancellationToken,
) -> Result<Value, Failure> {
    let StackArgs {
        session_id,
        elf,
        max_frames,
    } = arguments(arguments_)?;
    if let Some(max) = max_frames
        && !(1..=MAX_STACK_FRAMES).contains(&max)
    {
        return Err(Failure::argument(
            MAX_FRAMES,
            format!("{max} is not from 1 to {MAX_STACK_FRAMES}"),
        ));
    }
    // A bad path fails before any opi-hub call
    let elf = match elf {
        Some(path) => Some(read_elf(folders, path).await?),
        None => None,
    };
    let Some(session_id) = pick.session(session_id).await? else {
        return Ok(poll::cancelled());
    };
    let loaded = if let Some(elf) = elf {
        if load(hub, session_id, &elf, cancel).await?.is_none() {
            return Ok(poll::cancelled());
        }
        true
    } else {
        // Connect first, so a drop counts as a gap before the check
        hub.connected().await?;
        // The debug info may be of the image before a flash or a gap
        if hub.reflashed(session_id) {
            return Err(Failure::Reflashed.needs_load(hub.is_read_only()));
        }
        false
    };
    let walked = walk(hub, session_id, max_frames, cancel).await;
    // A stack walked across a drop or flash may be of the old image
    if matches!(walked, Ok(Some(_))) && hub.reflashed(session_id) {
        return Err(Failure::Reflashed.needs_load(hub.is_read_only()));
    }
    answer(hub, session_id, walked, loaded)
}

/// ELF bytes from the read folders
async fn read_elf(folders: &ReadFolders, path: String) -> Result<Vec<u8>, Failure> {
    folders
        .read(&path, FileKind::SymbolElf)
        .await
        .map_err(|error| symbols::named(ELF, &error, error.name()))
}

/// Load debug info of the ELF in pieces, None if cancelled first
///
/// No control is taken, opi-hub runs it as a one-shot when free
async fn load(
    hub: &Hub,
    session_id: SessionId,
    elf: &[u8],
    cancel: &CancellationToken,
) -> Result<Option<()>, Failure> {
    // One changing call of this server per session
    let _guard = hub.guard(session_id, TOOL, false)?;
    let uploaded = AtomicBool::new(false);
    let sent = hub
        .send_change(cancel, |client| {
            let uploaded = &uploaded;
            async move {
                let upload = client.upload(elf).await?;
                uploaded.store(true, Ordering::Relaxed);
                if cancel.is_cancelled() {
                    upload.discard().await.ok();
                    return Ok(None);
                }
                client
                    .session(session_id)
                    .load_debug_info_upload(upload)
                    .await
                    .map(Some)
            }
        })
        .await;
    match sent {
        Ok(Some(Some(_))) => {
            hub.debug_info_loaded(session_id);
            Ok(Some(()))
        }
        Ok(Some(None) | None) => Ok(None),
        Err(failure) => {
            let failure = unsent(failure, uploaded.load(Ordering::Relaxed));
            Err(hub.refused(failure, session_id))
        }
    }
}

/// One stack walk raced with cancel, None once cancelled
async fn walk(
    hub: &Hub,
    session_id: SessionId,
    max_frames: Option<u32>,
    cancel: &CancellationToken,
) -> Result<Option<DebugStackTraceResult>, Failure> {
    let read =
        hub.run(|client| async move { client.session(session_id).stack_trace(max_frames).await });
    Box::pin(raced(cancel, read)).await.transpose()
}

/// Reply of a walk, its failure with the halt step first
fn answer(
    hub: &Hub,
    session_id: SessionId,
    walked: Result<Option<DebugStackTraceResult>, Failure>,
    loaded: bool,
) -> Result<Value, Failure> {
    match walked {
        Ok(Some(trace)) => Ok(json(Stack::of(trace, loaded))),
        Ok(None) => Ok(poll::cancelled()),
        Err(failure) => {
            let failure = failure.halt_first().needs_load(hub.is_read_only());
            Err(hub.refused(failure, session_id))
        }
    }
}
