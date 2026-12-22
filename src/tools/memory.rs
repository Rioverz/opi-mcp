//! Target data tools: register and memory reads, memory writes

use opi_protocol::{MAX_MEMORY_BLOCK_BYTES, MemoryBlock};
use rmcp::model::JsonObject;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::address::{Address, hex_value, hex_words, words_width};
use super::pick::Pick;
use super::results::{BoardAcked, Register};
use super::{ReadArgs, RegisterArgs, WriteArgs, arguments, json, poll, raced};
use crate::accept::Allowed;
use crate::failure::Failure;
use crate::hub::Hub;

/// Problem of a write with no bytes
const NO_BYTES: &str = "\"\" is no bytes: a write needs one or more";

pub(super) async fn register_read(
    hub: &Hub,
    pick: &Pick<'_>,
    arguments_: JsonObject,
    cancel: &CancellationToken,
) -> Result<Value, Failure> {
    let RegisterArgs { session_id, name } = arguments(arguments_)?;
    let Some(session_id) = pick.session(session_id).await? else {
        return Ok(poll::cancelled());
    };
    let read = hub.run(|client| {
        let name = name.clone();
        async move { client.session(session_id).read_register(&name).await }
    });
    let Some(register) = Box::pin(raced(cancel, read))
        .await
        .transpose()
        .map_err(|failure| hub.refused(failure.halt_first(), session_id))?
    else {
        return Ok(poll::cancelled());
    };
    Ok(json(Register::from(register)))
}

/// Memory block with hex address, bytes and words
#[derive(Debug, Serialize, JsonSchema)]
pub(super) struct HexBlock {
    address: String,
    data: String,
    words: Vec<String>,
    truncated: bool,
}

pub(super) async fn memory_read(
    hub: &Hub,
    pick: &Pick<'_>,
    arguments_: JsonObject,
    cancel: &CancellationToken,
) -> Result<Value, Failure> {
    let ReadArgs {
        session_id,
        address: Address(address),
        length,
        width,
    } = arguments(arguments_)?;
    let Some(session_id) = pick.session(session_id).await? else {
        return Ok(poll::cancelled());
    };
    let read = hub.run(|client| async move {
        client
            .session(session_id)
            .read_memory(address, length, width)
            .await
    });
    let Some(block): Option<MemoryBlock> = Box::pin(raced(cancel, read))
        .await
        .transpose()
        .map_err(|failure| hub.refused(failure, session_id))?
    else {
        return Ok(poll::cancelled());
    };
    let words = words_width(width, block.address, block.data.len());
    Ok(json(HexBlock {
        address: hex_value(block.address),
        data: hex(&block.data),
        words: hex_words(&block.data, words),
        truncated: block.truncated,
    }))
}

pub(super) async fn memory_write(
    hub: &Hub,
    pick: &Pick<'_>,
    allowed: &Allowed,
    arguments_: JsonObject,
    cancel: &CancellationToken,
) -> Result<Value, Failure> {
    let WriteArgs {
        session_id,
        address: Address(address),
        data,
        width,
    } = arguments(arguments_)?;
    let data = bytes(&data).map_err(|problem| Failure::argument("data", problem))?;
    if data.is_empty() {
        return Err(Failure::argument("data", NO_BYTES));
    }
    // opi-hub takes at most one block per write
    if data.len() > MAX_MEMORY_BLOCK_BYTES {
        let length = data.len();
        return Err(Failure::argument(
            "data",
            format!("{length} bytes, over the {MAX_MEMORY_BLOCK_BYTES}-byte limit of one write"),
        ));
    }
    let Some(session_id) = pick.session(session_id).await? else {
        return Ok(poll::cancelled());
    };
    let Some(guarded) = allowed.guard(hub, session_id, None, cancel, None).await? else {
        return Ok(poll::cancelled());
    };
    let Some(ack) = hub
        .send_change(cancel, |client| async move {
            client
                .session(session_id)
                .write_memory(address, data, width)
                .await
        })
        .await
        .map_err(|failure| hub.refused(failure, session_id))?
    else {
        return Ok(poll::cancelled());
    };
    Ok(json(BoardAcked::of(&ack, guarded.board)))
}

/// Bytes as lowercase hex digits
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut text, byte| {
        // Write to String cannot fail
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// Parse hex digits, two per byte
fn bytes(text: &str) -> Result<Vec<u8>, String> {
    if !text.len().is_multiple_of(2) {
        return Err(format!("{text:?} is not hex: an odd number of digits"));
    }
    if !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!("{text:?} is not hex"));
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).map_err(|error| error.to_string()))
        .collect()
}

#[cfg(test)]
mod tests;
