//! MCP tools with names, descriptions, schemas, hints and opi-hub calls

mod address;
mod args;
mod control;
mod flash;
mod flash_run;
mod memory;
mod pick;
mod poll;
pub(crate) mod reader;
mod results;
mod rtt;
mod run_to;
mod run_to_text;
mod semihosting;
mod session;
mod short;
mod stack;
mod stop;
mod symbols;

use std::sync::Arc;
use std::time::Duration;

use opi_client::Client;
use opi_protocol::{
    AccessWidth, HubStatus, ImageFormat, ProbeIdentity, ProbeList, SessionId, SessionList,
    SessionStatus, TargetSearch, TargetSearchParams, TargetTransport,
};
use rmcp::model::{CallToolResult, ContentBlock, JsonObject, Tool, ToolAnnotations};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::accept::Allowed;
use crate::failure::Failure;
use crate::hub::{Hub, sent_in};
use crate::progress::Progress;
use crate::reads::ReadFolders;
use address::hex_value;
use args::{
    AttachArgs, BreakpointArgs, DetailArgs, EventsArgs, FlashArgs, HaltArgs, ReadArgs,
    RegisterArgs, ResetArgs, RunArgs, RunUntilArgs, SessionArgs, SymbolsArgs, TargetListArgs,
    VerifyArgs, WaitArgs, WriteArgs,
};
use control::{Breakpoint, Control, breakpoint, control};
use flash::{flash_image, program, read_image};
use memory::{memory_read, memory_write, register_read};
use pick::Pick;
use session::{acquire, attach, detach};
// Guard reads raced with the poll or with cancel
pub(crate) use crate::hub::raced;
pub(crate) use poll::{Poll, heard};

// Fuzz entry drivers for the crate root
#[cfg(any(test, feature = "test-support"))]
pub(crate) use {
    rtt::gather_for_fuzzing,
    run_to_text::{FuzzSettings, search_for_fuzzing},
};
// Reply builder for the crate root tests
#[cfg(test)]
pub(crate) use rtt::reply;

/// Halt wait poll, same value as the hub status poll, not measured here
const HALT_POLL: Duration = Duration::from_millis(100);
/// Least opi-hub read time, so a 1 ms wait still hears a working hub
const READ_FLOOR: Duration = Duration::from_secs(1);
/// Least halt lead, a slower link gets one poll plus its reads
const APPROACH_LEAD: Duration = Duration::from_millis(200);
/// Longest halt wait in ms, a chosen bound
const WAIT_MAX_MS: u64 = 60_000;

/// Tool effect on target, sets hints and read-only mode
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Effect {
    /// Only reads
    Read,
    /// Only reads, its answer tells target state
    Inspect,
    /// Changes session or run state, not target contents
    Change,
    /// May destroy target contents
    Destroy,
    /// Changes who controls a session, not the target
    Control,
}

struct Spec {
    name: &'static str,
    description: &'static str,
    effect: Effect,
    /// Same call again changes nothing more, no hint on read tools
    idempotent: bool,
    schema: fn() -> Arc<JsonObject>,
    /// Schema of the success result, only for a tool with one fixed shape
    output: Option<fn() -> Arc<JsonObject>>,
}

fn schema<T: JsonSchema + 'static>() -> Arc<JsonObject> {
    rmcp::handler::server::common::schema_for_type::<T>()
}

/// Output schema of a typed tool: T on success, or the error result
fn output<T: JsonSchema + 'static>() -> Arc<JsonObject> {
    let mut success = JsonObject::clone(&rmcp::handler::server::tool::schema_for_output::<T>());
    let mut root = JsonObject::new();
    // References in the success schema point at the root
    for key in ["$schema", "$defs"] {
        if let Some(value) = success.remove(key) {
            root.insert(key.to_owned(), value);
        }
    }
    root.insert("type".to_owned(), Value::from("object"));
    let branches = vec![Value::Object(success), results::failure_schema()];
    root.insert("anyOf".to_owned(), Value::from(branches));
    Arc::new(root)
}

const SPECS: [Spec; 28] = [
    Spec {
        name: "opi_hub_status",
        description: "opi-hub's status: its API and opi-hub versions, its endpoint, and its logging \
                      health when it keeps a log file. Short by default; detail true gives the \
                      hub's whole result.",
        effect: Effect::Read,
        idempotent: false,
        schema: schema::<DetailArgs>,
        output: None,
    },
    Spec {
        name: "opi_probe_list",
        description: "The debug probes opi-hub sees. Short by default; detail true gives the \
                      hub's whole result.",
        effect: Effect::Read,
        idempotent: false,
        schema: schema::<DetailArgs>,
        output: None,
    },
    Spec {
        name: "opi_target_list",
        description: "The targets opi-hub knows, one page at a time, as targets, total and \
                      next_offset. Pass query to narrow the list; it is part of a target, \
                      package or family name, for example stm32f072. Pass next_offset as offset \
                      for the next page.",
        effect: Effect::Read,
        idempotent: false,
        schema: schema::<TargetListArgs>,
        output: Some(output::<TargetPage>),
    },
    Spec {
        name: "opi_session_list",
        description: "opi-hub's sessions and who controls each. Short by default; detail true \
                      gives the hub's whole result.",
        effect: Effect::Read,
        idempotent: false,
        schema: schema::<DetailArgs>,
        output: None,
    },
    Spec {
        name: "opi_session_attach",
        description: "Attaches to a probe's target and takes control of the new session. Short \
                      by default; detail true gives opi-hub's whole result.",
        effect: Effect::Control,
        idempotent: false,
        schema: schema::<AttachArgs>,
        output: None,
    },
    Spec {
        name: "opi_session_acquire",
        description: "Takes control of a session no one controls, such as one this server \
                      held before its connection to opi-hub was lost.",
        effect: Effect::Control,
        idempotent: true,
        schema: schema::<SessionArgs>,
        output: Some(output::<results::Owner>),
    },
    Spec {
        name: "opi_session_detach",
        description: "Detaches a session this server controls.",
        effect: Effect::Control,
        idempotent: true,
        schema: schema::<SessionArgs>,
        output: Some(output::<results::Detached>),
    },
    Spec {
        name: "opi_debug_halt",
        description: "Halts the target.",
        effect: Effect::Change,
        // Halt of a halted core leaves its run state as it was
        // Stop reason may turn to request, inferred, not measured
        idempotent: true,
        schema: schema::<HaltArgs>,
        output: Some(output::<results::Acked>),
    },
    Spec {
        name: "opi_debug_run",
        description: "Lets the halted target run, or with step true runs one instruction and stays halted.",
        effect: Effect::Change,
        idempotent: false,
        schema: schema::<RunArgs>,
        output: Some(output::<results::Acked>),
    },
    Spec {
        name: "opi_debug_reset",
        description: "Resets the target; it runs, or stays halted at the reset vector with halt \
                      true. On some chips the reset itself leaves it halted, and a breakpoint or \
                      a reset catch can halt it; opi_debug_stop_reason says which.",
        effect: Effect::Destroy,
        idempotent: false,
        schema: schema::<ResetArgs>,
        output: Some(output::<results::BoardAcked>),
    },
    Spec {
        name: "opi_register_read",
        description: "Reads one core register by name, for example pc or sp; value comes back \
                      as 0x hex.",
        effect: Effect::Inspect,
        idempotent: false,
        schema: schema::<RegisterArgs>,
        output: Some(output::<results::Register>),
    },
    Spec {
        name: "opi_memory_read",
        description: "Reads target memory. address is a number or a 0x hex string. The reply \
                      gives address as 0x hex, data as hex bytes in memory order, and words as \
                      the little-endian values of the access width in 0x hex.",
        effect: Effect::Inspect,
        idempotent: false,
        schema: schema::<ReadArgs>,
        output: Some(output::<memory::HexBlock>),
    },
    Spec {
        name: "opi_memory_write",
        description: "Writes target memory from a hex string of bytes in memory order, at \
                      most 16384 bytes; address is a number or a 0x hex string.",
        effect: Effect::Destroy,
        idempotent: false,
        schema: schema::<WriteArgs>,
        output: Some(output::<results::BoardAcked>),
    },
    Spec {
        name: "opi_flash_program",
        description: "Programs the target's flash from a local image file. The file must be \
                      inside the folders the server was started with (--allow-read) and \
                      fit its format: an elf image starts with \
                      the ELF magic, a hex image with ':' after any white space, and a raw \
                      image must be a file named .bin. Format raw needs base_address, a number or a 0x hex string; \
                      affected_address comes back as 0x hex. The result's outcome is verified \
                      (read back and equal) or programmed (written, not checked; only with \
                      verify false); a readback that differs is an error result holding the \
                      opi-hub's result. warnings lists image bytes written outside boot flash, one \
                      line per region. A program erases every sector the image touches, whole; \
                      restore_unwritten true keeps the bytes the image does not write, but not \
                      after erase true. warnings also names each skipped section.",
        effect: Effect::Destroy,
        idempotent: false,
        schema: schema::<FlashArgs>,
        output: Some(output::<results::Flashed>),
    },
    Spec {
        name: "opi_flash_verify",
        description: "Compares the target's flash with a local image file and writes nothing. \
                      The file rules, format and base_address are those of opi_flash_program. \
                      The result's outcome is verified (equal) or verify_failed (they differ), \
                      and both are normal results. Bytes outside the image are not \
                      compared, except on chips that flash with their own sequence (such as \
                      GD32H7): there other data in the same flash page also gives verify_failed. \
                      On some chips the compare resets the core, leaves it halted or overwrites target \
                      RAM. warnings then says so: use opi_debug_reset before running. A \
                      verify that only reads flash leaves the core as it was.",
        effect: Effect::Destroy,
        idempotent: false,
        schema: schema::<VerifyArgs>,
        output: Some(output::<results::Flashed>),
    },
    Spec {
        name: "opi_events_read",
        description: "The session events since the last read, oldest first, and lost, how many \
                      were lost. lost_unknown is true when more may have been lost: a reconnect \
                      reached another opi-hub, a restarted one or one that did not say, so the events \
                      missed while the connection was down could not be counted. The newest 1,000 \
                      are kept.",
        effect: Effect::Read,
        idempotent: false,
        schema: schema::<EventsArgs>,
        output: Some(output::<crate::feed::Batch>),
    },
    Spec {
        name: "opi_breakpoint_set",
        description: "Sets a hardware breakpoint at an instruction address, a number or a 0x \
                      hex string; the running target halts there.",
        effect: Effect::Change,
        idempotent: true,
        schema: schema::<BreakpointArgs>,
        output: Some(output::<results::Acked>),
    },
    Spec {
        name: "opi_breakpoint_clear",
        description: "Clears the breakpoint at an address, a number or a 0x hex string.",
        effect: Effect::Change,
        idempotent: true,
        schema: schema::<BreakpointArgs>,
        output: Some(output::<results::Acked>),
    },
    Spec {
        name: "opi_debug_wait_halt",
        description: "Waits until the target halts, for at most timeout_ms. Call it after \
                      opi_debug_run with a breakpoint set. Returns halted and the session status \
                      with run_state and stop_reason. A timeout, a locked-up core or a detached \
                      session returns halted false; halted is null when the core's state is not known. \
                      opi-hub reads get at least 1 s; one still unanswered then is dropped: the answer has \
                      the last status, or a timeout error before any status. The status is short by default; detail true gives \
                      the hub's whole status.",
        effect: Effect::Read,
        idempotent: false,
        schema: schema::<WaitArgs>,
        output: None,
    },
    Spec {
        name: "opi_debug_run_until",
        description: "Runs the target until the word at until.address is at least until.at_least, \
                      for at most timeout_ms. The word is unsigned and little-endian, width 8, 16 \
                      or 32 bits; a counter that wraps is not handled. It polls the word while the \
                      target runs, halts just short of the value, then sets a hardware breakpoint \
                      at address and runs hit by hit. A halt at any breakpoint counts as a hit. \
                      The breakpoint is cleared at the end, also one set there before the call; \
                      after an opi-hub failure while the connection is up, one clear is tried; it is \
                      left when the call is cancelled or the hub connection is lost. \
                      opi_breakpoint_clear removes it. Returns met, overshot, hits, the last word, \
                      halted and the session status; overshot means the word was already past the \
                      value when first read at a halt; halted is null when the core's state \
                      is not known; the status is null when the last status read failed. A fault or another stop that is not a breakpoint, found \
                      by the call's own halt, ends the call; summary says so, also when a \
                      breakpoint was found there and run past. summary tells what that halt found and \
                      what the call did; halted and the status are the last read. met true says nothing \
                      about the state of the core; met is false when overshot. \
                      An error may add a status read of up to 1 s. \
                      When the breakpoint is refused, a target that was running is run again, \
                      unless that halt found it at a breakpoint. opi-hub reads end by timeout_ms (at least 1 s); \
                      after a cut read the status is read once more, for at most 1 s; a run, \
                      halt or breakpoint change is never cut, so the call can take up to two \
                      opi-hub call bounds longer. The status is short by default; detail true \
                      gives the hub's whole status.",
        effect: Effect::Change,
        idempotent: false,
        schema: schema::<RunUntilArgs>,
        output: None,
    },
    Spec {
        name: "opi_elf_symbols",
        description: "Looks up symbols in a local ELF file's symbol table with no opi-hub and no \
                      probe: by name, the 0x hex address, size and kind; by address, the symbols \
                      that hold it and the offset into each. Pass the ELF you flash. The \
                      file must be inside the folders the server was started with \
                      (--allow-read), at most 256 MiB.",
        effect: Effect::Read,
        idempotent: false,
        schema: schema::<SymbolsArgs>,
        output: None,
    },
    Spec {
        name: "opi_rtt_read",
        description: "Reads text a target printed on an RTT up channel, as an observer that never \
                      takes control. Returns at the first of max_bytes taken, idle_ms with no new \
                      byte after at least one, an epoch change or a gap, or timeout_ms; an epoch \
                      change means the target's RTT attached again, and text never spans two \
                      epochs. from \
                      defaults to next, which continues after this server's last opi_rtt_read of the \
                      session and channel and is oldest on the first call; on the channel of opi_flash_and_run, \
                      next leaves out text from before the flash; from oldest gives it; \
                      oldest is the oldest text opi-hub kept; latest reads only what comes \
                      next; a number is a byte \
                      offset. Returns text, next, lost, epoch, stopped and attached, and busy when \
                      set: next is the offset after the text, lost the bytes the hub no longer \
                      had, and attached is false while the hub waits for the target's RTT control \
                      block; busy is true when another call held the session and channel until \
                      timeout_ms ended, so nothing was read. \
                      control_block is the address opi_elf_symbols gives for _SEGGER_RTT, needed on a \
                      chip with a large RAM where the scan of all RAM is too slow; the server \
                      keeps it for the session and channel. A wrong address leaves attached false \
                      or is refused as a corrupted block.",
        effect: Effect::Read,
        idempotent: false,
        schema: schema::<rtt::RttReadArgs>,
        output: Some(output::<rtt::Gathered>),
    },
    Spec {
        name: semihosting::TOOL,
        description: "Text the firmware printed through semihosting, as an observer that never \
                      takes control; the session must be attached with semihosting true. One \
                      stream (stdout or stderr) per answer; stopped epoch means the next text is \
                      of the other. from, max_bytes, idle_ms and timeout_ms work as in \
                      opi_rtt_read. unsupported counts calls OPI does not serve. exit is set once \
                      the firmware exited: the core stays halted, and success true is a pass. \
                      After an exit, read until text is empty.",
        effect: Effect::Read,
        idempotent: false,
        schema: schema::<semihosting::ReadArgs>,
        output: Some(output::<semihosting::Console>),
    },
    Spec {
        name: "opi_debug_stop_reason",
        description: "Where the halted target stopped, in one call: halted, stop_reason, pc as \
                      0x hex and a one-line summary. With elf, the ELF you flashed, inside the \
                      --allow-read folders, at most 256 MiB: the function holding the pc and the \
                      offset into it, null when none, and aliases for other names of its range. \
                      registers true adds every core register by name. Never halts or runs the \
                      target; when it is not halted, summary names the state and the next step.",
        effect: Effect::Inspect,
        idempotent: false,
        schema: schema::<stop::StopArgs>,
        output: None,
    },
    Spec {
        name: stack::TOOL,
        description: "Call stack of the halted core, innermost first: function, pc (hex), \
                      inlined, file and line if known. No variables. No name: <unknown \
                      function @ 0x...>. elf: the flashed ELF, under --allow-read, at most 256 \
                      MiB, loaded with no control. After any flash, a call without elf is \
                      refused until a load. A flash before this server's first connection to \
                      the hub is unseen: pass elf. ended_on_error: an engine error ended the \
                      walk; false does not prove a whole stack. truncated: also at exactly \
                      max_frames.",
        effect: Effect::Inspect,
        idempotent: false,
        schema: schema::<stack::StackArgs>,
        output: Some(output::<stack::Stack>),
    },
    Spec {
        name: "opi_debug_run_to",
        description: "Runs the target to a function (symbol, needs elf) or an instruction \
                      address, for at most timeout_ms, and says where it stopped: reached plus \
                      opi_debug_stop_reason's fields. A running target is halted briefly first; one \
                      halted at the address goes round once. A fault or another stop that is not a \
                      breakpoint, found by the call's own halt, ends the call. When the breakpoint \
                      is refused, a target that was running is run again, unless that halt found \
                      it at a breakpoint. elf: inside the --allow-read \
                      folders, at most 256 MiB. The breakpoint is cleared at the end, also one \
                      set there before; not after a cancel or a lost opi-hub. After a timeout the \
                      target can be running or halted: one that was running at the last read can have \
                      reached the breakpoint just before the clear, so read the state before you resume. \
                      halted is null when its state is not known. An error may add a \
                      status read of up to 1 s.",
        effect: Effect::Change,
        idempotent: false,
        schema: schema::<run_to::RunToArgs>,
        output: None,
    },
    Spec {
        name: "opi_debug_run_to_text",
        description: "Runs a halted target (a running one is not halted first) until RTT output \
                      holds text (plain, 1 to 256 bytes), at most timeout_ms; counts output the \
                      opi-hub gets after the start, on a halted one also earlier text. Returns found, \
                      text (newest max_bytes to the matching line end; skipped: bytes left out), \
                      next, lost, epoch, attached, summary, and ended_by when a read failed after \
                      some text. Found: halts the core, adds \
                      opi_debug_stop_reason's fields and halt_ms (halt false: runs on). Stops first: \
                      found false plus opi_debug_stop_reason's fields; a halt waits up to 1.5 s for \
                      the last lines, and the answer says when some may be missing; opi_rtt_read \
                      gets them once opi-hub has read them. With halt false, on a timeout or a busy channel \
                      the state is read once more, which can take up to 1 s more; on the last two \
                      halted is null when that read fails or the \
                      state is not known. Text found by the first read of a halted \
                      start sends no halt and has that state read too.",
        effect: Effect::Change,
        idempotent: false,
        schema: schema::<run_to_text::RunToTextArgs>,
        output: None,
    },
    Spec {
        name: "opi_flash_and_run",
        description: "Flashes as opi_flash_program (its arguments; its reset runs the image), then \
                      reads RTT text of the epochs after it only: as opi_rtt_read (max_bytes, \
                      idle_ms), or with text until it shows (halt true: halts on it). timeout_ms \
                      counts from the flash's answer; a last state read adds up to 1 s. Returns \
                      flash (its result), RTT fields, skipped (bytes left out), summary, \
                      ended_by if a read failed after text. \
                      After a raw or hex image or an ELF without _SEGGER_RTT, the first epoch can \
                      hold old image text.",
        effect: Effect::Destroy,
        idempotent: false,
        schema: flash_run::schema,
        output: None,
    },
];

/// Tool names before the prefix, only to answer a call that uses one
const OLD_NAMES: [&str; 25] = [
    "hub_status",
    "probe_list",
    "target_list",
    "session_list",
    "session_attach",
    "session_acquire",
    "session_detach",
    "debug_halt",
    "debug_run",
    "debug_reset",
    "register_read",
    "memory_read",
    "memory_write",
    "flash_program",
    "events_read",
    "breakpoint_set",
    "breakpoint_clear",
    "debug_wait_halt",
    "debug_run_until",
    "elf_symbols",
    "rtt_read",
    "debug_stop_reason",
    "debug_run_to",
    "debug_run_to_text",
    "flash_and_run",
];

/// Text of the unknown-tool error, an old name gets its new name
pub fn no_tool(name: &str) -> String {
    if OLD_NAMES.contains(&name) {
        format!("no tool named {name}; it is now opi_{name}")
    } else {
        format!("no tool named {name}")
    }
}

/// Tools for tools/list
pub fn list() -> Vec<Tool> {
    SPECS.iter().map(tool).collect()
}

/// Tools for tools/list in read-only mode, Read tools only
pub fn read_only_list() -> Vec<Tool> {
    SPECS
        .iter()
        .filter(|spec| !hidden(spec))
        .map(tool)
        .collect()
}

/// Why read-only mode refuses an `elf` on the stack tool
const READ_ONLY_LOAD: &str = "this server runs read-only (--read-only) and loading debug info \
     is a session write; leave elf out";

/// Refusal of a known tool read-only mode hides
///
/// None for a Read tool or a name that is no tool
pub fn read_only_refusal(name: &str) -> Option<CallToolResult> {
    let spec = spec(name)?;
    hidden(spec).then(|| Failure::ReadOnly(spec.name).result())
}

/// Refusal of an ELF load, a session write read-only mode refuses
///
/// None for any other call
pub fn load_refusal(name: &str, arguments: Option<&JsonObject>) -> Option<CallToolResult> {
    let elf = arguments?.get(stack::ELF)?;
    (name == stack::TOOL && !elf.is_null())
        .then(|| Failure::argument(stack::ELF, READ_ONLY_LOAD).result())
}

/// Tool read-only mode hides, every tool that is not a read
fn hidden(spec: &Spec) -> bool {
    !matches!(spec.effect, Effect::Read | Effect::Inspect)
}

/// Spec of named tool, None for a name that is no tool
fn spec(name: &str) -> Option<&'static Spec> {
    SPECS.iter().find(|spec| spec.name == name)
}

fn tool(spec: &Spec) -> Tool {
    let hints = match spec.effect {
        Effect::Read | Effect::Inspect => ToolAnnotations::new().read_only(true),
        Effect::Change | Effect::Control => ToolAnnotations::new()
            .read_only(false)
            .destructive(false)
            .idempotent(spec.idempotent),
        Effect::Destroy => ToolAnnotations::new()
            .read_only(false)
            .destructive(true)
            .idempotent(spec.idempotent),
    };
    // Every tool reaches one opi-hub and its probes, never an open world
    let hints = hints.open_world(false);
    let tool = Tool::new(spec.name, spec.description, (spec.schema)()).annotate(hints);
    match spec.output {
        Some(output) => tool.with_raw_output_schema(output()),
        None => tool,
    }
}

/// Run named tool, None for unknown name
pub async fn call(
    hub: &Hub,
    folders: &ReadFolders,
    allowed: &Allowed,
    name: &str,
    arguments: JsonObject,
    cancel: &CancellationToken,
    progress: &Progress,
) -> Option<CallToolResult> {
    let spec = spec(name)?;
    let pick = Pick::new(hub, spec.effect, spec.name, cancel);
    // An attach this read made could never serve it
    let pick = &if spec.name == semihosting::TOOL {
        pick.open_only()
    } else {
        pick
    };
    let (outcome, sent) = sent_in(Box::pin(progress.during(run(
        hub, pick, folders, allowed, name, arguments, cancel, progress,
    ))))
    .await;
    let outcome = outcome?;
    pick.ended(&outcome, sent);
    Some(match outcome {
        // Text of a structured result is the same JSON as before
        Ok(value) if spec.output.is_some() => CallToolResult::structured(value),
        Ok(value) => CallToolResult::success(vec![ContentBlock::text(value.to_string())]),
        Err(failure) => failure.result(),
    })
}

/// Run named tool to its end, None for unknown name
#[expect(
    clippy::too_many_arguments,
    reason = "the call's progress handle rides beside its cancel token"
)]
async fn run(
    hub: &Hub,
    pick: &Pick<'_>,
    folders: &ReadFolders,
    allowed: &Allowed,
    name: &str,
    arguments: JsonObject,
    cancel: &CancellationToken,
    progress: &Progress,
) -> Option<Result<Value, Failure>> {
    let outcome = match name {
        "opi_hub_status" => {
            read(
                hub,
                arguments,
                |client| async move { client.call::<HubStatus>(()).await },
                short::hub_status,
                cancel,
            )
            .await
        }
        "opi_probe_list" => {
            read(
                hub,
                arguments,
                |client| async move { client.call::<ProbeList>(()).await },
                short::probes,
                cancel,
            )
            .await
        }
        "opi_target_list" => target_list(hub, arguments, cancel).await,
        "opi_session_list" => {
            read(
                hub,
                arguments,
                |client| async move { client.call::<SessionList>(()).await },
                short::sessions,
                cancel,
            )
            .await
        }
        "opi_session_attach" => attach(hub, pick, arguments, cancel).await,
        "opi_session_acquire" => acquire(hub, pick, arguments, cancel).await,
        "opi_session_detach" => detach(hub, pick, arguments, cancel).await,
        "opi_debug_halt" => control(hub, pick, arguments, Control::Halt, cancel).await,
        "opi_debug_run" => control(hub, pick, arguments, Control::Run, cancel).await,
        "opi_debug_reset" => control(hub, pick, arguments, Control::Reset, cancel).await,
        "opi_register_read" => register_read(hub, pick, arguments, cancel).await,
        "opi_memory_read" => memory_read(hub, pick, arguments, cancel).await,
        "opi_memory_write" => memory_write(hub, pick, allowed, arguments, cancel).await,
        "opi_flash_program" => {
            Box::pin(flash_image::<FlashArgs>(
                hub, pick, folders, allowed, arguments, cancel, progress,
            ))
            .await
        }
        "opi_flash_verify" => {
            Box::pin(flash_image::<VerifyArgs>(
                hub, pick, folders, allowed, arguments, cancel, progress,
            ))
            .await
        }
        "opi_events_read" => events_read(hub, arguments, cancel).await,
        "opi_breakpoint_set" => breakpoint(hub, pick, arguments, Breakpoint::Set, cancel).await,
        "opi_breakpoint_clear" => breakpoint(hub, pick, arguments, Breakpoint::Clear, cancel).await,
        // Polled tools boxed, their bounded reads make large futures
        "opi_debug_wait_halt" => {
            Box::pin(poll::wait_halt(hub, pick, arguments, cancel, progress)).await
        }
        "opi_debug_run_until" => {
            Box::pin(poll::run_until(hub, pick, arguments, cancel, progress)).await
        }
        "opi_elf_symbols" => symbols::elf_symbols(folders, arguments).await,
        "opi_rtt_read" => rtt::read(hub, pick, arguments, cancel, progress).await,
        semihosting::TOOL => semihosting::read(hub, pick, arguments, cancel, progress).await,
        "opi_debug_stop_reason" => stop::stop_info(hub, pick, folders, arguments, cancel).await,
        stack::TOOL => Box::pin(stack::stack_trace(hub, pick, folders, arguments, cancel)).await,
        "opi_debug_run_to" => {
            Box::pin(run_to::run_to(
                hub, pick, folders, arguments, cancel, progress,
            ))
            .await
        }
        "opi_debug_run_to_text" => {
            Box::pin(run_to_text::run_to_text(
                hub, pick, arguments, cancel, progress,
            ))
            .await
        }
        "opi_flash_and_run" => {
            Box::pin(flash_run::flash_and_run(
                hub, pick, folders, allowed, arguments, cancel, progress,
            ))
            .await
        }
        _ => return None,
    };
    Some(outcome)
}

/// Default target page size
const TARGET_PAGE: usize = 50;
/// Max target page size
const TARGET_PAGE_MAX: usize = 200;

/// Default word width
fn word_width() -> AccessWidth {
    AccessWidth::Bits32
}

/// Serde names of values, schema lists contract names, not a copy
pub(crate) fn names<T: Serialize>(values: &[T]) -> Vec<Value> {
    values
        .iter()
        .map(|value| serde_json::to_value(value).unwrap_or(Value::Null))
        .collect()
}

/// Session status, a hub refusal noted as for this session
pub(crate) async fn status(hub: &Hub, session_id: SessionId) -> Result<SessionStatus, Failure> {
    hub.run(|client| async move { client.session(session_id).status().await })
        .await
        .map_err(|failure| hub.refused(failure, session_id))
}

/// Connected probes, by one probe list read
pub(crate) async fn probes(hub: &Hub) -> Result<Vec<ProbeIdentity>, Failure> {
    let listed = hub
        .run(|client| async move { client.call::<ProbeList>(()).await })
        .await?;
    Ok(listed.probes)
}

fn width_schema(_: &mut SchemaGenerator) -> Schema {
    let widths = names(&[AccessWidth::Bits8, AccessWidth::Bits16, AccessWidth::Bits32]);
    json_schema!({"type": "integer", "enum": widths})
}

fn format_schema(_: &mut SchemaGenerator) -> Schema {
    let formats = names(&ImageFormat::ALL);
    json_schema!({"type": "string", "enum": formats})
}

fn after_program_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "description": "After the write: run starts the image, halt leaves the core halted at the\nreset vector; if that halt fails, warnings says so and the core may be running:\nopi_debug_reset with halt true. run when left out.",
        "type": "string",
        "enum": ["run", "halt"],
    })
}

fn limit_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "integer",
        "minimum": 1,
        "maximum": TARGET_PAGE_MAX,
    })
}

/// Schema default for limit, also used when limit missing
fn target_page() -> usize {
    TARGET_PAGE
}

fn timeout_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "integer",
        "minimum": 1,
        "maximum": WAIT_MAX_MS,
        "description": format!("Longest wait in ms, 1 to {WAIT_MAX_MS}"),
    })
}

/// Checked timeout from 1 to `WAIT_MAX_MS`
fn timeout(timeout_ms: u64) -> Result<Duration, Failure> {
    if (1..=WAIT_MAX_MS).contains(&timeout_ms) {
        Ok(Duration::from_millis(timeout_ms))
    } else {
        Err(Failure::argument(
            "timeout_ms",
            format!("{timeout_ms} is not from 1 to {WAIT_MAX_MS}"),
        ))
    }
}

fn transport_schema(_: &mut SchemaGenerator) -> Schema {
    let transports = names(&[
        TargetTransport::Swd,
        TargetTransport::Jtag,
        TargetTransport::Cjtag,
        TargetTransport::CjtagShort,
    ]);
    json_schema!({"type": "string", "enum": transports})
}

/// Parse arguments, bad one named, nothing sent
fn arguments<T: DeserializeOwned>(arguments: JsonObject) -> Result<T, Failure> {
    serde_path_to_error::deserialize(Value::Object(arguments)).map_err(|error| {
        let path = error.path().to_string();
        let problem = error.into_inner().to_string();
        let name = if path == "." {
            // Missing field reported at object with name in error text
            problem.split('`').nth(1).unwrap_or("arguments").to_owned()
        } else {
            path
        };
        Failure::argument(&name, problem)
    })
}

/// Read tool call, answer short or as whole hub JSON
async fn read<T, F, Fut>(
    hub: &Hub,
    arguments_: JsonObject,
    call: F,
    short: fn(&T) -> Value,
    cancel: &CancellationToken,
) -> Result<Value, Failure>
where
    T: Serialize,
    F: Fn(Arc<Client>) -> Fut,
    Fut: Future<Output = Result<T, opi_client::ClientError>>,
{
    let DetailArgs { detail } = arguments(arguments_)?;
    let Some(result) = Box::pin(raced(cancel, hub.run(call))).await.transpose()? else {
        return Ok(poll::cancelled());
    };
    Ok(if detail { json(result) } else { short(&result) })
}

/// Result as JSON, contract types always serialize
fn json<T: Serialize>(value: T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// Matching target page, next offset only when more follow
#[derive(Debug, Serialize, JsonSchema)]
struct TargetPage {
    targets: Vec<results::CatalogTarget>,
    total: usize,
    offset: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "usize")]
    next_offset: Option<usize>,
}

/// List targets, opi-hub sends every match, page cut here
async fn target_list(
    hub: &Hub,
    arguments_: JsonObject,
    cancel: &CancellationToken,
) -> Result<Value, Failure> {
    let TargetListArgs {
        query,
        limit,
        offset,
    } = arguments(arguments_)?;
    let limit = limit.unwrap_or(TARGET_PAGE);
    if !(1..=TARGET_PAGE_MAX).contains(&limit) {
        return Err(Failure::argument(
            "limit",
            format!("{limit} is not from 1 to {TARGET_PAGE_MAX}"),
        ));
    }
    let query = query.unwrap_or_default();
    let search = hub.run(|client| {
        let query = query.clone();
        async move {
            client
                .call::<TargetSearch>(TargetSearchParams { query })
                .await
        }
    });
    let Some(found) = Box::pin(raced(cancel, search)).await.transpose()? else {
        return Ok(poll::cancelled());
    };
    let total = found.targets.len();
    let targets: Vec<_> = found
        .targets
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(results::CatalogTarget::from)
        .collect();
    let end = offset.saturating_add(targets.len());
    Ok(json(TargetPage {
        targets,
        total,
        offset,
        next_offset: (end < total).then_some(end),
    }))
}

async fn events_read(
    hub: &Hub,
    arguments_: JsonObject,
    cancel: &CancellationToken,
) -> Result<Value, Failure> {
    let EventsArgs { limit } = arguments(arguments_)?;
    // A new connection can take long, a cancel ends the wait
    let Some(()) = Box::pin(raced(cancel, hub.connected())).await.transpose()? else {
        return Ok(poll::cancelled());
    };
    Ok(json(hub.feed().take(limit)))
}

/// Reply with field as 0x hex
fn hex_field(mut reply: Value, field: &str, value: u64) -> Value {
    if let Some(fields) = reply.as_object_mut() {
        fields.insert(field.to_owned(), Value::from(hex_value(value)));
    }
    reply
}

#[cfg(test)]
pub(crate) mod tests;
