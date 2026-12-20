//! Failed check acceptance flag, receipt and destructive answer board

use std::sync::Arc;

use opi_client::ClientError;
use opi_protocol::{
    EraseToken, ErrorAction, FlashRegion, Lenient, ProbeIdentity, SessionId, SessionStatus,
    UserFileAcceptance, UserFileCheck, probes_named,
};
use schemars::{Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::failure::Failure;
use crate::hub::Hub;
use crate::tools::{Poll, heard, names, probes, raced, status};

/// One --accept-failed-checks pair, a probe name and a target name
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pair {
    pub(crate) probe: String,
    pub(crate) chip: String,
}

impl Pair {
    /// Pair from the flag value, split at its last equals sign
    pub(crate) fn parse(value: &str) -> Result<Self, String> {
        match value.rsplit_once('=') {
            Some((probe, chip)) if !probe.is_empty() && !chip.is_empty() => Ok(Self {
                probe: probe.to_owned(),
                chip: chip.to_owned(),
            }),
            _ => Err(format!(
                "--accept-failed-checks {value:?} is not <probe>=<chip>"
            )),
        }
    }
}

/// The pairs the server was started with
#[derive(Debug, Clone, Default)]
pub(crate) struct Allowed(Arc<[Pair]>);

impl Allowed {
    pub(crate) fn new(pairs: Vec<Pair>) -> Self {
        Self(pairs.into())
    }

    /// Stderr line at start
    pub(crate) fn describe(&self) -> String {
        if self.0.is_empty() {
            return "opi-mcp: no --accept-failed-checks pair; a failed target check is refused"
                .to_owned();
        }
        let pairs: Vec<String> = self
            .0
            .iter()
            .map(|pair| format!("{}={}", pair.probe, pair.chip))
            .collect();
        format!(
            "opi-mcp: a failed target check may be accepted, with accept_failed_checks, only \
             for: {}",
            pairs.join(", ")
        )
    }

    /// Guard of a destructive change or None once cancelled in a read
    pub(crate) async fn guard(
        &self,
        hub: &Hub,
        session: SessionId,
        receipt: Option<&Receipt>,
        cancel: &CancellationToken,
        poll: Option<&Poll<'_>>,
    ) -> Result<Option<Guarded>, Failure> {
        let Some(status) = Box::pin(heard(cancel, poll, status(hub, session))).await? else {
            return Ok(None);
        };
        self.guard_on(hub, status, receipt, cancel, poll).await
    }

    /// Guard as above on a status already read
    pub(crate) async fn guard_on(
        &self,
        hub: &Hub,
        status: SessionStatus,
        receipt: Option<&Receipt>,
        cancel: &CancellationToken,
        poll: Option<&Poll<'_>>,
    ) -> Result<Option<Guarded>, Failure> {
        let listed = match receipt {
            Some(_) => match Box::pin(heard(cancel, poll, probes(hub))).await? {
                Some(listed) => Some(listed),
                None => return Ok(None),
            },
            None => None,
        };
        self.guard_listed(status, receipt.zip(listed.as_deref()))
            .map(Some)
    }

    /// Guard as above on a receipt and its probe list already read
    pub(crate) fn guard_listed(
        &self,
        status: SessionStatus,
        receipt: Option<(&Receipt, &[ProbeIdentity])>,
    ) -> Result<Guarded, Failure> {
        let board = board(&status);
        let Some((receipt, listed)) = receipt else {
            return Ok(Guarded {
                board,
                acceptance: None,
                status,
            });
        };
        let Allows::Counts(selector) = self.allows_listed(&status, listed) else {
            return Err(Failure::Receipt(
                "no --accept-failed-checks pair allows this session's probe and target".to_owned(),
            ));
        };
        if target_name(&status) != Some(receipt.target.as_str()) {
            return Err(Failure::Receipt(
                "target is not this session's target".to_owned(),
            ));
        }
        if receipt.probe != selector {
            return Err(Failure::Receipt(
                "probe is not this session's probe".to_owned(),
            ));
        }
        Ok(Guarded {
            board,
            acceptance: Some(UserFileAcceptance {
                target: receipt.target.clone(),
                checks: receipt.checks.clone(),
            }),
            status,
        })
    }

    /// Failed check flash refusal with board and receipt, others as is
    pub(crate) async fn refused(
        &self,
        hub: &Hub,
        guarded: &Guarded,
        failure: Failure,
        cancel: &CancellationToken,
    ) -> Failure {
        let Failure::Client(ClientError::Hub {
            data: Some(data), ..
        }) = &failure
        else {
            return failure;
        };
        if !matches!(data.action, Some(Lenient::Known(ErrorAction::Confirm))) {
            return failure;
        }
        let checks = opi_client::accept_failed_checks(Some(data));
        let (receipt, clash) = self.offer(hub, &guarded.status, checks, cancel).await;
        Failure::CheckFailed {
            failure: Box::new(failure),
            board: guarded.board.clone(),
            receipt,
            clash,
        }
    }

    /// Receipt and clash a refusal offers
    ///
    /// A failed or cancelled probe list read offers neither, text only
    async fn offer(
        &self,
        hub: &Hub,
        status: &SessionStatus,
        checks: Option<Vec<UserFileCheck>>,
        cancel: &CancellationToken,
    ) -> (Option<Value>, Option<Vec<String>>) {
        match Box::pin(raced(cancel, self.allows_on(hub, status))).await {
            Some(Ok(allows)) => offered(allows, target_name(status), checks),
            Some(Err(_)) | None => (None, None),
        }
    }

    /// How the pairs stand for the session, by one probe list read
    async fn allows_on(&self, hub: &Hub, status: &SessionStatus) -> Result<Allows, Failure> {
        let listed = probes(hub).await?;
        Ok(self.allows_listed(status, &listed))
    }

    /// How the pairs stand for the session on a probe list
    fn allows_listed(&self, status: &SessionStatus, listed: &[ProbeIdentity]) -> Allows {
        let selector = status.probe.as_ref().map(|probe| probe.selector.as_str());
        allows(&self.0, target_name(status), selector, listed)
    }
}

/// The receipt argument, copied from a refusal of this server
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipt {
    pub(crate) target: String,
    pub(crate) checks: Vec<UserFileCheck>,
    pub(crate) probe: String,
}

/// `accept_failed_checks` schema, inline (no $defs)
pub(crate) fn receipt_schema(_: &mut SchemaGenerator) -> Schema {
    let checks = names(&UserFileCheck::ALL);
    json_schema!({
        "type": "object",
        "description": "Copied from this server's refusal of a failed target check, when the \
                        person allowed this probe and chip at start",
        "properties": {
            "target": {"type": "string"},
            "checks": {"type": "array", "items": {"type": "string", "enum": checks}},
            "probe": {"type": "string"},
        },
        "required": ["target", "checks", "probe"],
        "additionalProperties": false,
    })
}

/// What the guard read and let through
pub(crate) struct Guarded {
    pub(crate) board: Value,
    pub(crate) acceptance: Option<UserFileAcceptance>,
    status: SessionStatus,
}

impl Guarded {
    /// Main flash erase token from guarded status, by opi-protocol builder
    pub(crate) fn erase_token(&self) -> Result<EraseToken, Failure> {
        let target = self
            .status
            .target
            .as_ref()
            .ok_or_else(|| Failure::argument("erase", "the session has no target to erase"))?;
        Ok(EraseToken::for_target(target, FlashRegion::Main))
    }
}

/// Board of a destructive answer
pub(crate) fn board(status: &SessionStatus) -> Value {
    let mut board = Map::new();
    if let Some(probe) = &status.probe {
        board.insert("probe".to_owned(), json!(probe.selector));
        if let Some(serial) = &probe.serial {
            board.insert("serial".to_owned(), json!(serial));
        }
    }
    if let Some(target) = &status.target {
        board.insert("target".to_owned(), json!(target.probe_rs_target));
        if let Some(warning) = &target.identity_warning {
            board.insert("identity_warning".to_owned(), json!(warning));
        }
    }
    Value::Object(board)
}

/// How the start pairs stand for a session
#[derive(Debug, PartialEq, Eq)]
enum Allows {
    /// A pair counts, for the selector of the session probe
    Counts(String),
    /// The probe name of a pair matches the session probe and others
    Clash(Vec<String>),
    None,
}

fn allows(
    pairs: &[Pair],
    target: Option<&str>,
    selector: Option<&str>,
    probes: &[ProbeIdentity],
) -> Allows {
    let (Some(target), Some(selector)) = (target, selector) else {
        return Allows::None;
    };
    let mut clash = None;
    for pair in pairs.iter().filter(|pair| pair.chip == target) {
        let matched = probes_named(&pair.probe, probes);
        if let [probe] = matched.as_slice() {
            if probe.selector == selector {
                return Allows::Counts(selector.to_owned());
            }
        } else if matched.iter().any(|probe| probe.selector == selector) {
            clash.get_or_insert_with(|| {
                matched.iter().map(|probe| probe.selector.clone()).collect()
            });
        }
    }
    clash.map_or(Allows::None, Allows::Clash)
}

fn target_name(status: &SessionStatus) -> Option<&str> {
    status
        .target
        .as_ref()
        .map(|target| target.probe_rs_target.as_str())
}

/// Receipt and clash a refusal offers
///
/// Receipt when a pair counts and every check is known
/// Clash when a pair name matched several probes
fn offered(
    allows: Allows,
    target: Option<&str>,
    checks: Option<Vec<UserFileCheck>>,
) -> (Option<Value>, Option<Vec<String>>) {
    match (allows, target, checks) {
        (Allows::Counts(probe), Some(target), Some(checks)) => {
            let receipt = Receipt {
                target: target.to_owned(),
                checks,
                probe,
            };
            (serde_json::to_value(receipt).ok(), None)
        }
        (Allows::Clash(selectors), ..) => (None, Some(selectors)),
        (Allows::Counts(_) | Allows::None, ..) => (None, None),
    }
}

#[cfg(test)]
mod tests;
