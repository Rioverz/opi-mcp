//! Accepting negotiate answer for lib and integration test stub Hubs

use opi_protocol::{HubNegotiateResult, RPC_API_VERSION};
use serde_json::Value;

/// Accepting negotiate answer of an opi-hub without budgets
pub fn negotiated() -> Value {
    serde_json::to_value(HubNegotiateResult::for_client(RPC_API_VERSION)).unwrap()
}
