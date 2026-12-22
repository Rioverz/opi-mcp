//! Typed success results of the tools with one fixed shape
//!
//! Each is built from the opi-hub value and names its members for the
//! output schema, a contract word is a string there, never a closed list

use opi_protocol::{
    Ack, ControlOwner, ControlRole, DetachOutcome, DetachResultReason, DetachState, FlashOutcome,
    FlashRegion, FlashResult, Lenient, OwnerKind, RegisterValue, SessionDetachResult,
    TargetCatalogEntry, TargetProvenance,
};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::Serialize;
use serde_json::Value;

use super::address::hex_value;

/// Answer of a change that names no board
#[derive(Debug, Serialize, JsonSchema)]
pub(super) struct Acked {
    ok: bool,
    operation_id: u64,
}

impl From<Ack> for Acked {
    fn from(ack: Ack) -> Self {
        Self {
            ok: ack.ok,
            operation_id: ack.operation_id,
        }
    }
}

/// Answer of a destructive change, with the board it changed
#[derive(Debug, Serialize, JsonSchema)]
pub(super) struct BoardAcked {
    ok: bool,
    operation_id: u64,
    #[schemars(schema_with = "board_schema")]
    board: Value,
}

impl BoardAcked {
    pub(super) fn of(ack: &Ack, board: Value) -> Self {
        Self {
            ok: ack.ok,
            operation_id: ack.operation_id,
            board,
        }
    }
}

/// Board members, each written only when known
pub(super) fn board_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "object",
        "properties": {
            "probe": {"type": "string"},
            "serial": {"type": "string"},
            "target": {"type": "string"},
            "identity_warning": {"type": "string"},
        },
    })
}

/// Error result in a typed tool schema, other members stay open
pub(super) fn failure_schema() -> Value {
    serde_json::json!({
        "type": "object",
        "properties": {"message": {"type": "string"}},
        "required": ["message"],
    })
}

/// Who controls the session after an acquire
#[derive(Debug, Serialize, JsonSchema)]
pub(super) struct Owner {
    #[schemars(with = "String")]
    role: ControlRole,
    connection_id: u64,
    client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    kind: Option<Lenient<OwnerKind>>,
}

impl From<ControlOwner> for Owner {
    fn from(owner: ControlOwner) -> Self {
        Self {
            role: owner.role,
            connection_id: owner.connection_id,
            client_id: owner.client_id,
            kind: owner.kind,
        }
    }
}

/// How a detach left the target
#[derive(Debug, Serialize, JsonSchema)]
pub(super) struct Detached {
    ok: bool,
    operation_id: u64,
    #[schemars(with = "String")]
    initial_state: Lenient<DetachState>,
    #[schemars(with = "String")]
    resulting_state: Lenient<DetachState>,
    #[schemars(with = "String")]
    outcome: DetachOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    reason: Option<Lenient<DetachResultReason>>,
    target_state_uncertain: bool,
}

impl From<SessionDetachResult> for Detached {
    fn from(detached: SessionDetachResult) -> Self {
        Self {
            ok: detached.ok,
            operation_id: detached.operation_id,
            initial_state: detached.initial_state,
            resulting_state: detached.resulting_state,
            outcome: detached.outcome,
            reason: detached.reason,
            target_state_uncertain: detached.target_state_uncertain,
        }
    }
}

/// One register, its value as 0x hex
#[derive(Debug, Serialize, JsonSchema)]
pub(super) struct Register {
    name: String,
    value: String,
    available: bool,
}

impl From<RegisterValue> for Register {
    fn from(register: RegisterValue) -> Self {
        Self {
            name: register.name,
            value: hex_value(register.value),
            available: register.available,
        }
    }
}

/// One catalog target of a page
#[derive(Debug, Serialize, JsonSchema)]
pub(super) struct CatalogTarget {
    target: String,
    family: String,
    #[schemars(with = "String")]
    provenance: TargetProvenance,
}

impl From<TargetCatalogEntry> for CatalogTarget {
    fn from(entry: TargetCatalogEntry) -> Self {
        Self {
            target: entry.target,
            family: entry.family,
            provenance: entry.provenance,
        }
    }
}

/// A flash that wrote the image, with the board it changed
#[derive(Debug, Serialize, JsonSchema)]
pub(super) struct Flashed {
    operation_id: u64,
    #[schemars(with = "String")]
    outcome: Lenient<FlashOutcome>,
    affected_address: Option<String>,
    #[schemars(with = "Option<String>")]
    affected_region: Option<Lenient<FlashRegion>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    bytes_written: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<String>,
    /// Written only after an erase of the main flash
    #[schemars(description = "True when the main flash was erased first")]
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    erased: bool,
    #[schemars(schema_with = "board_schema")]
    board: Value,
}

impl Flashed {
    pub(super) fn of(result: FlashResult, erased: bool, board: Value) -> Self {
        Self {
            operation_id: result.operation_id,
            outcome: result.outcome,
            affected_address: result.affected_address.map(hex_value),
            affected_region: result.affected_region,
            bytes_written: result.bytes_written,
            warnings: result.warnings,
            erased,
            board,
        }
    }
}
