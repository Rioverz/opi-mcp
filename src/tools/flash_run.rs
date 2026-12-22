//! Flash an image, then answer with the first RTT text of the new image

use std::sync::Arc;
use std::time::Duration;

use opi_protocol::{RttFrom, RttFromWord, RttStopped};
use rmcp::model::JsonObject;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::address::Address;
use super::pick::Pick;
use super::poll::{Poll, cancelled, millis};
use super::reader::{self, Epoch, Opened};
use super::rtt::{
    self, Call, Floor, Gathered, READ_WAIT, check_idle, check_max_bytes, default_read_bytes,
    idle_schema, max_bytes_schema,
};
use super::run_to_text::{RunToText, Search, TEXT_WAIT, check_text, text_schema};
use super::{
    FlashArgs, READ_FLOOR, WAIT_MAX_MS, arguments, json, program, read_image, schema as schema_of,
    timeout, timeout_schema,
};
use crate::accept::Allowed;
use crate::failure::Failure;
use crate::hub::Hub;
use crate::progress::Progress;
use crate::reads::ReadFolders;

/// Summary end when text was found and the core runs on
const HALT_HINT: &str = "; halt: true stops the core on the match";

// RTT arguments, parsed apart since serde flatten loses bad member path
// Schema title stays that of the tool
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FlashRunArgs {
    /// Up channel number
    #[serde(default)]
    channel: u32,
    /// `_SEGGER_RTT` address from `opi_elf_symbols`, a number or 0x hex
    #[serde(default)]
    control_block: Option<Address>,
    #[serde(default = "default_read_bytes")]
    #[schemars(schema_with = "max_bytes_schema")]
    max_bytes: usize,
    #[serde(default)]
    #[schemars(schema_with = "idle_schema")]
    idle_ms: Option<u64>,
    #[serde(default)]
    #[schemars(schema_with = "text_schema")]
    text: Option<String>,
    #[schemars(schema_with = "timeout_schema")]
    timeout_ms: u64,
    /// Halt the core on the match, only with text; false when left out
    #[serde(default)]
    halt: Option<bool>,
}

/// Tool schema, the members and required ones of the flash part first
pub(super) fn schema() -> Arc<JsonObject> {
    let flash = schema_of::<FlashArgs>();
    let mut merged = (*schema_of::<FlashRunArgs>()).clone();
    for (key, part) in [
        ("properties", &flash["properties"]),
        ("required", &flash["required"]),
    ] {
        let mut members = part.clone();
        match (&mut members, merged.get(key)) {
            (Value::Object(members), Some(Value::Object(own))) => members.extend(own.clone()),
            (Value::Array(members), Some(Value::Array(own))) => members.extend(own.clone()),
            _ => {}
        }
        merged.insert(key.into(), members);
    }
    Arc::new(merged)
}

/// Split into flash and RTT parts by the flash argument members
///
/// A member neither part declares is refused naming every member
fn split(mut arguments_: JsonObject) -> Result<(FlashArgs, FlashRunArgs), Failure> {
    let schema = schema();
    let names: Vec<&str> = schema["properties"]
        .as_object()
        .map(|properties| properties.keys().map(String::as_str).collect())
        .unwrap_or_default();
    if let Some(unknown) = arguments_.keys().find(|key| !names.contains(&key.as_str())) {
        let expected: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
        return Err(Failure::argument(
            unknown,
            format!(
                "unknown field `{unknown}`, expected one of {}",
                expected.join(", ")
            ),
        ));
    }
    let flash_schema = schema_of::<FlashArgs>();
    let flash_part = flash_schema["properties"]
        .as_object()
        .map(|properties| {
            properties
                .keys()
                .filter_map(|name| arguments_.remove_entry(name))
                .collect()
        })
        .unwrap_or_default();
    Ok((arguments(flash_part)?, arguments(arguments_)?))
}

/// Flash the image, then read the RTT text of the epochs after it
pub(super) async fn flash_and_run(
    hub: &Hub,
    pick: &Pick<'_>,
    folders: &ReadFolders,
    allowed: &Allowed,
    arguments_: JsonObject,
    cancel: &CancellationToken,
    progress: &Progress,
) -> Result<Value, Failure> {
    let (flash, args) = split(arguments_)?;
    let wait = timeout(args.timeout_ms)?;
    check_max_bytes(args.max_bytes)?;
    if args.text.is_some() && args.idle_ms.is_some() {
        return Err(Failure::argument("idle_ms", "not with text"));
    }
    if args.text.is_none() && args.halt.is_some() {
        return Err(Failure::argument("halt", "only with text"));
    }
    check_idle(args.idle_ms, args.timeout_ms)?;
    if let Some(text) = &args.text {
        check_text(text)?;
    }
    let image = read_image(folders, &flash).await?;
    // Bound pick and guard status read by read end and cancel
    let Some(poll) = Poll::connected(hub, wait, cancel).await? else {
        return Ok(cancelled());
    };
    let Some(session_id) = pick.session_in(flash.session_id, &poll).await? else {
        return Ok(cancelled());
    };
    // Before the reader opens, so a refused receipt opens nothing
    let receipt = flash.accept_failed_checks.as_ref();
    let Some(guarded) = allowed
        .guard(hub, session_id, receipt, cancel, Some(&poll))
        .await?
    else {
        return Ok(cancelled());
    };
    let control_block = args.control_block.map(|Address(address)| address);
    let reader = hub.rtt_reader(session_id, args.channel);
    // Another call holds the reader at most its own timeout
    let lock_end = Instant::now() + Duration::from_millis(WAIT_MAX_MS);
    // Block named after the flash, a new one now would unsubscribe
    let mut reading = match reader::open(&reader, lock_end, lock_end, None, cancel).await {
        Opened::Held(reading) => reading,
        Opened::Busy => return Ok(busy(args.channel)),
        Opened::Cut => unreachable!("no block is named here, so there is no change to cut"),
        Opened::Cancelled => return Ok(cancelled()),
    };
    // With no epoch now the first read after the flash subscribes anew,
    // and the epoch it answers is the first one taken
    let epoch_end = Instant::now() + READ_FLOOR;
    let floor = match reading.epoch_until(control_block, epoch_end, cancel).await {
        Epoch::Now(epoch) => Floor::Epoch(epoch.saturating_add(1)),
        Epoch::Unknown => Floor::Subscribed,
        Epoch::Cancelled => {
            reading.end(hub).await;
            return Ok(cancelled());
        }
    };
    let flashed = match program(
        hub, allowed, session_id, &flash, image, &guarded, cancel, progress,
    )
    .await
    {
        Ok(Some(flashed)) => flashed,
        Ok(None) => {
            reading.end(hub).await;
            return Ok(cancelled());
        }
        Err(failure) => {
            reading.end(hub).await;
            return Err(failure);
        }
    };
    reading.name_block(control_block).await;
    let halt = args.halt.unwrap_or(false);
    let Some(text) = args.text else {
        progress.waiting(READ_WAIT, millis(wait));
        let call = Call::after_flash(session_id, args.channel, args.max_bytes, args.idle_ms, wait);
        let gathered =
            rtt::gather_from(hub, &mut reading, &call, reader.last(), floor, cancel).await;
        reading.end(hub).await;
        return match gathered {
            Ok(Some(gathered)) => Ok(read_reply(flashed, gathered)),
            Ok(None) => Ok(cancelled()),
            Err(failure) => Err(failure.after_flash(flashed)),
        };
    };
    progress.waiting(TEXT_WAIT, millis(wait));
    // Text window starts after the flash, not at the pick
    let call = RunToText::new(
        hub,
        Poll::new(wait, cancel),
        session_id,
        args.channel,
        control_block,
        args.timeout_ms,
        cancel,
    )
    .with_halt(halt);
    let mut search = Search::new(text, args.max_bytes);
    let first = match reader.last() {
        Some(last) => RttFrom::Offset(last.next),
        None => RttFrom::Word(RttFromWord::Oldest),
    };
    let end = call
        .wait_running(&mut reading, &mut search, first, floor)
        .await;
    match call.finish(&reader, reading, &search, end, false).await {
        Ok(answer) => Ok(text_reply(flashed, answer, halt)),
        Err(failure) => Err(failure.after_flash(flashed)),
    }
}

/// Answer when another call held the reader, nothing flashed
fn busy(channel: u32) -> Value {
    serde_json::json!({
        "summary": format!(
            "channel {channel} was read by another call for {WAIT_MAX_MS} ms; nothing was flashed"
        ),
    })
}

/// Answer of a read with no text, with flash, read and skipped bytes
fn read_reply(flashed: Value, mut gathered: Gathered) -> Value {
    gathered.stopped.get_or_insert(RttStopped::Timeout.into());
    let skipped = gathered.skipped;
    let Value::Object(mut reply) = json(gathered) else {
        return Value::Null;
    };
    reply.insert("skipped".into(), Value::from(skipped));
    let summary = format!(
        "{}; target running: opi_rtt_read from next for more",
        flashed_summary(&flashed)
    );
    with_flash(reply, flashed, summary)
}

/// Answer of a text wait with the flash
///
/// Halt named when the text was seen and the core runs on
fn text_reply(flashed: Value, answer: Value, halt: bool) -> Value {
    let Value::Object(reply) = answer else {
        // A cancel answers alone
        return answer;
    };
    let Some(waited) = reply.get("summary").and_then(Value::as_str) else {
        return Value::Object(reply);
    };
    let running =
        reply.get("found") == Some(&Value::Bool(true)) && !reply.contains_key("stop_reason");
    let mut summary = format!("{}; {waited}", flashed_summary(&flashed));
    if running && !halt {
        summary.push_str(HALT_HINT);
    }
    with_flash(reply, flashed, summary)
}

fn with_flash(mut reply: Map<String, Value>, flashed: Value, summary: String) -> Value {
    reply.insert("flash".into(), flashed);
    reply.insert("summary".into(), Value::from(summary));
    Value::Object(reply)
}

/// Bytes written and outcome of the flash, in a few words
fn flashed_summary(flashed: &Value) -> String {
    let outcome = flashed
        .get("outcome")
        .and_then(Value::as_str)
        .unwrap_or("done");
    let warnings = match flashed
        .get("warnings")
        .and_then(Value::as_array)
        .map(Vec::len)
    {
        None | Some(0) => String::new(),
        Some(1) => ", 1 warning in flash.warnings".to_owned(),
        Some(count) => format!(", {count} warnings in flash.warnings"),
    };
    match flashed.get("bytes_written").and_then(Value::as_u64) {
        Some(bytes) => format!("flashed {bytes} bytes, {outcome}{warnings}"),
        None => format!("flashed, {outcome}{warnings}"),
    }
}

#[cfg(test)]
mod tests;
