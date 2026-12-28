//! Session pick for calls that name none, else refusal with choices

use std::sync::Mutex;
use std::time::Duration;

use opi_client::ClientError;
use opi_protocol::{
    Lenient, ProbeConnectionState, ProbeIdentity, RunState, SessionId, SessionList, SessionStatus,
};
use schemars::{Schema, SchemaGenerator, json_schema};
use serde_json::{Value, json};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::poll::{Poll, heard, locked};
use super::{Effect, probes};
use crate::failure::{Failure, NO_TARGET_NAMED, PICK_WAIT};
use crate::hub::{Hub, SessionGuard, raced};

/// Argument a session choice names
const SESSION_ID: &str = "session_id";
/// Refusal of an open-only pick with no session open
const NONE_OPEN: &str = "no session is open; attach with opi_session_attach and semihosting true";

/// Argument a probe choice names on `opi_session_attach`
const PROBE: &str = "probe";

/// `session_id` schema of every tool that picks when it is left out
pub(super) fn session_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "string",
        "description": "The session's id; left out, the server picks the session (one held, one \
                        open, or one available probe; else it refuses with the choices)",
    })
}

/// Session pick of one tool call that guards a change
pub(super) struct Pick<'a> {
    hub: &'a Hub,
    change: bool,
    // A change of the target, which an unknown outcome blocks
    target: bool,
    // Read whose answer tells target state and clears the mark
    inspect: bool,
    tool: &'static str,
    cancel: &'a CancellationToken,
    guard: Mutex<Option<SessionGuard>>,
    // Session a read resolved
    read: Mutex<Option<SessionId>>,
    // Refusal when no session is open, None for a pick that attaches
    none_open: Option<&'static str>,
    // Time an attach of this pick took, no window cuts it
    attach_took: Mutex<Duration>,
}

impl Pick<'_> {
    pub(super) fn new<'a>(
        hub: &'a Hub,
        effect: Effect,
        tool: &'static str,
        cancel: &'a CancellationToken,
    ) -> Pick<'a> {
        let (change, target, inspect) = match effect {
            Effect::Read => (false, false, false),
            Effect::Inspect => (false, false, true),
            // Takes the guard, but changes control, not the target
            Effect::Control => (true, false, false),
            Effect::Change | Effect::Destroy => (true, true, false),
        };
        Pick {
            hub,
            change,
            target,
            inspect,
            tool,
            cancel,
            guard: Mutex::new(None),
            read: Mutex::new(None),
            none_open: None,
            attach_took: Mutex::new(Duration::ZERO),
        }
    }

    /// Pick that takes an open session only, never attaches
    pub(super) fn open_only(self) -> Self {
        Self {
            none_open: Some(NONE_OPEN),
            ..self
        }
    }

    /// Take session guard for this call, kept to its end
    pub(super) fn guard(&self, session: SessionId) -> Result<(), Failure> {
        let taken = self.hub.guard(session, self.tool, self.target)?;
        *locked(&self.guard) = Some(taken);
        Ok(())
    }

    /// Mark or clear the session uncertain mark at the end of the call
    pub(super) fn ended(&self, outcome: &Result<Value, Failure>, sent: bool) {
        if let Some(guard) = locked(&self.guard).as_ref() {
            if self.target && sent && outcome.as_ref().is_err_and(Failure::uncertain) {
                self.hub.mark_uncertain(guard.session(), self.tool);
            }
            return;
        }
        if let Some(session) = *locked(&self.read)
            && outcome.is_ok()
            && !self.cancel.is_cancelled()
        {
            self.hub.checked(session);
        }
    }

    /// Note session resolved by a read of target state
    fn resolved(&self, picked: Option<SessionId>) -> Option<SessionId> {
        if self.inspect && picked.is_some() {
            *locked(&self.read) = picked;
        }
        picked
    }

    /// Named session as is, else the pick refused with the choices
    ///
    /// None once cancelled in a wait or around an attach or acquire
    pub(super) async fn session(
        &self,
        named: Option<SessionId>,
    ) -> Result<Option<SessionId>, Failure> {
        let picked = self.pick(named, None).await?;
        // A cancel heard in an acquire or attach still stops the change
        Ok(self.resolved(picked.filter(|_| !self.cancel.is_cancelled())))
    }

    /// Pick as above, each wait also cut at the read end of the poll
    ///
    /// None once cancelled, before any attach or acquire
    pub(super) async fn session_in(
        &self,
        named: Option<SessionId>,
        poll: &Poll<'_>,
    ) -> Result<Option<SessionId>, Failure> {
        let picked = self.pick(named, Some(poll)).await?;
        Ok(self.resolved(picked))
    }

    /// Pick as above, an attach it starts moves the ends of the poll
    pub(super) async fn session_before_a_read(
        &self,
        named: Option<SessionId>,
        poll: &Poll<'_>,
    ) -> Result<Option<SessionId>, Failure> {
        let picked = self.session_in(named, poll).await?;
        poll.move_by(*locked(&self.attach_took));
        Ok(picked)
    }

    async fn pick(
        &self,
        named: Option<SessionId>,
        poll: Option<&Poll<'_>>,
    ) -> Result<Option<SessionId>, Failure> {
        if let Some(session) = named {
            if self.change {
                self.guard(session)?;
            }
            return Ok(Some(session));
        }
        // Held through attach or acquire so a second call finds it held
        let lock = async { Ok(self.hub.pick_lock().await) };
        let Some(_pick) = heard(self.cancel, poll, lock)
            .await
            .map_err(|cut| cut.noted(PICK_WAIT))?
        else {
            return Ok(None);
        };
        let held = self.hub.held();
        match from_held(&held) {
            Step::One(session) => {
                if self.change {
                    self.guard(session)?;
                }
                return Ok(Some(session));
            }
            Step::Several(choice) => {
                let Some(sessions) = Box::pin(heard(self.cancel, poll, self.sessions())).await?
                else {
                    return Ok(None);
                };
                let choice = Choice {
                    candidates: held_candidates(&held, &sessions),
                    ..choice
                };
                return Err(choice.failure(SESSION_ID, SESSION_ID));
            }
            Step::None => {}
        }
        let Some(sessions) = Box::pin(heard(self.cancel, poll, self.sessions())).await? else {
            return Ok(None);
        };
        let controlled = match from_listed(self.change, &sessions) {
            Ok(Step::One(session)) => return self.take(session).await,
            Ok(Step::Several(choice)) => return Err(choice.failure(SESSION_ID, SESSION_ID)),
            Ok(Step::None) => Vec::new(),
            Err(controlled) => controlled,
        };
        if let Some(refusal) = self.none_open {
            return Err(Failure::argument(SESSION_ID, refusal));
        }
        let Some(probes) = Box::pin(heard(self.cancel, poll, probes(self.hub))).await? else {
            return Ok(None);
        };
        let found = if controlled.is_empty() {
            from_probes(&probes)
        } else {
            Err(stopped(&controlled, &sessions, &probes))
        };
        match found {
            Ok(probe) => self.attach(probe).await,
            Err(choice) => {
                Err(choice.failure(SESSION_ID, "session_id, or opi_session_attach with probe"))
            }
        }
    }

    /// Probe for an attach with none named or None once cancelled
    pub(super) async fn probe(&self) -> Result<Option<String>, Failure> {
        let Some(probes) = Box::pin(raced(self.cancel, probes(self.hub)))
            .await
            .transpose()?
        else {
            return Ok(None);
        };
        from_probes(&probes)
            .map(Some)
            .map_err(|choice| choice.failure(PROBE, PROBE))
    }

    /// Take an open session, a change acquires it unless held before a drop
    ///
    /// opi-hub runs the change once
    async fn take(&self, session: SessionId) -> Result<Option<SessionId>, Failure> {
        if self.change {
            self.guard(session)?;
        }
        if !self.change || self.hub.held_before_a_drop(session) {
            return Ok(Some(session));
        }
        let acquired = self
            .hub
            .send_change(self.cancel, |client| async move {
                client.session(session).acquire_control().await
            })
            .await
            .map_err(|failure| self.hub.refused(failure, session))?;
        if acquired.is_none() {
            return Ok(None);
        }
        self.hub.hold(session);
        Ok(Some(session))
    }

    /// Attach to the one free probe, the hub naming the target
    ///
    /// A change holds the session, a read only watches it
    async fn attach(&self, probe: String) -> Result<Option<SessionId>, Failure> {
        let change = self.change;
        let start = Instant::now();
        let attached = self
            .hub
            .send_change(self.cancel, |client| async move {
                let (_, result) = if change {
                    client.attach(&probe, None, None, false, None).await?
                } else {
                    client.attach_to_watch(&probe, None, None, None).await?
                };
                Ok(result)
            })
            .await
            .map_err(no_target_named)?;
        *locked(&self.attach_took) = start.elapsed();
        let Some(attached) = attached else {
            return Ok(None);
        };
        let session = attached.status.session_id;
        if change {
            self.hub.hold(session);
            self.guard(session)?;
        }
        Ok(Some(session))
    }

    async fn sessions(&self) -> Result<Vec<SessionStatus>, Failure> {
        let listed = self
            .hub
            .run(|client| async move { client.call::<SessionList>(()).await })
            .await?;
        Ok(listed.sessions)
    }
}

/// A hub refusal of the attach gets the note, other failures stay as is
fn no_target_named(failure: Failure) -> Failure {
    if matches!(failure, Failure::Client(ClientError::Hub { .. })) {
        failure.noted(NO_TARGET_NAMED)
    } else {
        failure
    }
}

/// What one step found
#[derive(Debug, PartialEq)]
enum Step {
    One(SessionId),
    Several(Choice),
    None,
}

/// Real choice, what was found and the candidates
#[derive(Debug, PartialEq)]
struct Choice {
    found: String,
    candidates: Vec<Value>,
}

impl Choice {
    fn failure(self, argument: &'static str, give: &str) -> Failure {
        Failure::Choice {
            argument,
            message: format!("{}; give {give}", self.found),
            candidates: self.candidates,
        }
    }
}

/// Step a, the sessions this server holds
fn from_held(held: &[SessionId]) -> Step {
    match held {
        [] => Step::None,
        [session] => Step::One(*session),
        several => Step::Several(Choice {
            found: format!("this server holds {} sessions", several.len()),
            candidates: several
                .iter()
                .map(|session| json!({"session_id": session}))
                .collect(),
        }),
    }
}

/// Held sessions as candidates, details from the hub's list when listed
fn held_candidates(held: &[SessionId], sessions: &[SessionStatus]) -> Vec<Value> {
    held.iter()
        .map(
            |id| match sessions.iter().find(|status| status.session_id == *id) {
                Some(status) => session_candidate(status),
                None => json!({"session_id": id}),
            },
        )
        .collect()
}

/// Step b, the hub sessions not detached
fn from_sessions(sessions: &[SessionStatus]) -> Step {
    let open: Vec<&SessionStatus> = sessions.iter().filter(|status| usable(status)).collect();
    match open[..] {
        [] => Step::None,
        [status] => Step::One(status.session_id),
        _ => Step::Several(Choice {
            found: format!("{} are open", plural(open.len(), "session", "sessions")),
            candidates: open.into_iter().map(session_candidate).collect(),
        }),
    }
}

/// Step b, else for a change the sessions another client controls
///
/// The person names one of them
fn from_listed(change: bool, sessions: &[SessionStatus]) -> Result<Step, Vec<SessionStatus>> {
    let controlled = if change {
        controlled(sessions)
    } else {
        Vec::new()
    };
    if controlled.is_empty() {
        Ok(from_sessions(sessions))
    } else {
        Err(controlled)
    }
}

/// Sessions another client controls, which stop a change
fn controlled(sessions: &[SessionStatus]) -> Vec<SessionStatus> {
    sessions
        .iter()
        .filter(|status| usable(status) && status.controller.is_some())
        .cloned()
        .collect()
}

/// Step c, the one available probe, else every listed probe as choice
fn from_probes(probes: &[ProbeIdentity]) -> Result<String, Choice> {
    let free: Vec<&ProbeIdentity> = probes.iter().filter(|probe| available(probe)).collect();
    if let [probe] = free[..] {
        return Ok(probe.selector.clone());
    }
    Err(listed(&[], &[], probes))
}

/// Stop of a change with controlled, free open sessions and all probes
///
/// Nothing taken
fn stopped(
    controlled: &[SessionStatus],
    sessions: &[SessionStatus],
    probes: &[ProbeIdentity],
) -> Choice {
    let open: Vec<SessionStatus> = sessions
        .iter()
        .filter(|status| free(status))
        .cloned()
        .collect();
    listed(controlled, &open, probes)
}

/// Choice of the sessions left out and every listed probe
fn listed(
    controlled: &[SessionStatus],
    open: &[SessionStatus],
    probes: &[ProbeIdentity],
) -> Choice {
    let free = probes.iter().filter(|probe| available(probe)).count();
    let mut found = Vec::new();
    if !controlled.is_empty() {
        found.push(format!(
            "{} held by another client",
            plural(controlled.len(), "session is", "sessions are")
        ));
    }
    if !open.is_empty() {
        found.push(format!(
            "{} open",
            plural(open.len(), "session is", "sessions are")
        ));
    }
    found.push(match (probes.len(), free) {
        (0, _) => "no probe is listed".to_owned(),
        (listed, 0) => format!("{} listed, none free", plural(listed, "probe", "probes")),
        (listed, free) => format!("{} listed, {free} free", plural(listed, "probe", "probes")),
    });
    let candidates = controlled
        .iter()
        .chain(open)
        .map(session_candidate)
        .chain(probes.iter().map(probe_candidate))
        .collect();
    Choice {
        found: found.join(" and "),
        candidates,
    }
}

/// A detached session cannot be used
fn usable(status: &SessionStatus) -> bool {
    status.run_state != RunState::Detached
}

/// Usable and no client controls it
fn free(status: &SessionStatus) -> bool {
    usable(status) && status.controller.is_none()
}

fn available(probe: &ProbeIdentity) -> bool {
    probe.connection_state == Lenient::Known(ProbeConnectionState::Available)
}

fn session_candidate(status: &SessionStatus) -> Value {
    json!({
        "session_id": status.session_id,
        "probe": status.probe.as_ref().map(|probe| &probe.selector),
        "target": status.target.as_ref().map(|target| &target.probe_rs_target),
        "controller": status.controller.as_ref().and_then(|owner| owner.client_id.as_ref()),
    })
}

fn probe_candidate(probe: &ProbeIdentity) -> Value {
    json!({
        "selector": probe.selector,
        "serial": probe.serial,
        "connection_state": probe.connection_state,
    })
}

/// Count and noun, one or many
fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

#[cfg(test)]
pub(crate) mod tests;
