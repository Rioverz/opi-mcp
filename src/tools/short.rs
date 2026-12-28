//! Short answers of the session and listing tools, null members left out

use opi_protocol::{
    HubStatusResult, ProbeIdentity, ProbeListResult, SessionAttachResult, SessionListResult,
    SessionStatus,
};
use schemars::{Schema, SchemaGenerator, json_schema};
use serde_json::{Value, json};

/// Schema of the detail argument
pub(super) fn detail_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "boolean",
        "default": false,
        "description": "true answers opi-hub's whole result; left out or false, a short answer \
                        with null members left out",
    })
}

/// Short session, null members left out
pub(super) fn session(status: &SessionStatus) -> Value {
    present(json!({
        "session_id": status.session_id,
        "run_state": status.run_state,
        "stop_reason": status.stop_reason,
        "detached_reason": status.detached_reason,
        "controller": status.controller.as_ref().map(|owner| present(json!({
            "role": owner.role,
            "client_id": owner.client_id,
        }))),
        "target": status.target.as_ref().map(|target| present(json!({
            "probe_rs_target": target.probe_rs_target,
            "identity_warning": target.identity_warning,
        }))),
        "probe": status.probe.as_ref().map(|probe| json!({"selector": probe.selector})),
        "speed_khz": status.speed_khz,
        "gdb_address": status.gdb_address,
        "flash_uncertain_since_ms": status.flash_uncertain_since_ms,
    }))
}

/// Short attach answer, the session short
pub(super) fn attached(attached: &SessionAttachResult) -> Value {
    json!({"status": session(&attached.status)})
}

/// Short opi-hub status
pub(super) fn hub_status(status: &HubStatusResult) -> Value {
    present(json!({
        "api_version": status.api_version,
        "hub_version": status.hub_version,
        "endpoint": status.endpoint,
        "logging": status.logging,
    }))
}

/// Short probe list, the list kept
pub(super) fn probes(list: &ProbeListResult) -> Value {
    json!({"probes": list.probes.iter().map(probe).collect::<Vec<_>>()})
}

/// Short session list, the list kept
pub(super) fn sessions(list: &SessionListResult) -> Value {
    json!({"sessions": list.sessions.iter().map(session).collect::<Vec<_>>()})
}

fn probe(probe: &ProbeIdentity) -> Value {
    present(json!({
        "selector": probe.selector,
        "serial": probe.serial,
        "kind": probe.kind,
        "session_id": probe.session_id,
        "attaching": probe.attaching,
        "access": probe.access,
    }))
}

/// Object of the given members, null ones left out
fn present(mut members: Value) -> Value {
    if let Some(members) = members.as_object_mut() {
        members.retain(|_, value| !value.is_null());
    }
    members
}

#[cfg(test)]
mod tests;
