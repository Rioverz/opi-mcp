use opi_client::ClientError;
use opi_protocol::ErrorCode;

use super::*;
use crate::failure::tests::refusal;
use crate::failure::{NO_TARGET_NAMED, PICK_AGAIN};
use crate::tools::tests::{assert_heard, cancelled_wait, session_status, stalled_hub};

const FIRST: &str = "sess-00000000000000000000000000000001";
const SECOND: &str = "sess-00000000000000000000000000000002";

fn id(text: &str) -> SessionId {
    serde_json::from_value(json!(text)).unwrap()
}

/// Listed session, not detached
fn session(text: &str, run_state: &str, controller: Option<&str>) -> SessionStatus {
    session_status(text, run_state, controller, &Value::Null)
}

/// Listed probe this user may open, held by a session or not
fn probe(selector: &str, session: Option<&str>) -> ProbeIdentity {
    serde_json::from_value(json!({
        "selector": selector,
        "serial": "S1",
        "firmware_version": null,
        "kind": "other",
        "session_id": session,
        "attaching": false,
        "access": "allowed",
    }))
    .unwrap()
}

fn several(step: Step) -> Choice {
    match step {
        Step::Several(choice) => choice,
        other => panic!("not a choice: {other:?}"),
    }
}

/// opi-hub at a port nothing serves, so a call fails on the connect
pub(crate) fn unconnected() -> Hub {
    Hub::new(crate::tests::unconnected_at("wss://127.0.0.1:9"))
}

/// opi-hub refusal with the code and, when given, the data code
fn coded(code: ErrorCode, reason: Option<&str>) -> Failure {
    refusal(code, reason.map(|reason| json!({"code": reason})))
}

#[test]
fn a_change_picks_with_control_and_a_read_without() {
    let hub = unconnected();
    let cancel = CancellationToken::new();
    assert!(!Pick::new(&hub, Effect::Read, "opi_memory_read", &cancel).change);
    assert!(Pick::new(&hub, Effect::Change, "opi_memory_write", &cancel).change);
    assert!(Pick::new(&hub, Effect::Destroy, "opi_flash_program", &cancel).change);
}

#[tokio::test]
async fn a_cancel_ends_a_plain_pick_waiting_on_the_pick_lock() {
    let hub = unconnected();
    let cancel = CancellationToken::new();
    let _held = hub.pick_lock().await;
    let pick = Pick::new(&hub, Effect::Change, "opi_memory_write", &cancel);
    let (picked, heard) = cancelled_wait(&cancel, pick.session(None)).await;
    assert!(matches!(picked, Ok(None)), "{picked:?}");
    assert_heard(heard);
}

#[tokio::test]
async fn a_cancel_in_the_connect_stops_the_acquire_of_a_pick() {
    let (hub, _listener) = stalled_hub();
    let cancel = CancellationToken::new();
    let pick = Pick::new(&hub, Effect::Change, "opi_memory_write", &cancel);
    let (taken, heard) = cancelled_wait(&cancel, pick.take(id(FIRST))).await;
    assert!(matches!(taken, Ok(None)), "{taken:?}");
    assert_heard(heard);
}

#[tokio::test]
async fn a_cancel_in_the_connect_stops_the_attach_of_a_pick() {
    let (hub, _listener) = stalled_hub();
    let cancel = CancellationToken::new();
    let pick = Pick::new(&hub, Effect::Change, "opi_memory_write", &cancel);
    let (attached, heard) = cancelled_wait(&cancel, pick.attach("probe-a".to_owned())).await;
    assert!(matches!(attached, Ok(None)), "{attached:?}");
    assert_heard(heard);
}

#[test]
fn one_held_session_is_used_and_several_are_a_choice() {
    assert_eq!(from_held(&[]), Step::None);
    assert_eq!(from_held(&[id(FIRST)]), Step::One(id(FIRST)));
    let choice = several(from_held(&[id(FIRST), id(SECOND)]));
    assert_eq!(choice.found, "this server holds 2 sessions");
    assert_eq!(
        choice.candidates,
        vec![json!({"session_id": FIRST}), json!({"session_id": SECOND})]
    );
}

#[test]
fn held_candidates_take_their_details_from_the_list() {
    let listed = [session(FIRST, "halted", Some("opi-mcp"))];
    let candidates = held_candidates(&[id(FIRST), id(SECOND)], &listed);
    assert_eq!(
        candidates,
        vec![
            json!({"session_id": FIRST, "probe": format!("probe-{FIRST}"), "target": null,
                   "controller": "opi-mcp"}),
            json!({"session_id": SECOND}),
        ]
    );
}

#[test]
fn a_read_uses_the_one_open_session_whoever_controls_it() {
    let sessions = [
        session(FIRST, "detached", None),
        session(SECOND, "running", Some("gdb")),
    ];
    assert_eq!(from_sessions(&sessions), Step::One(id(SECOND)));
}

#[test]
fn a_change_leaves_out_detached_and_controlled_sessions() {
    let sessions = [
        session(FIRST, "detached", None),
        session(SECOND, "running", Some("gdb")),
    ];
    assert_eq!(from_listed(true, &sessions), Err(vec![sessions[1].clone()]));
    assert_eq!(from_sessions(&[]), Step::None);
    let free = [
        session(FIRST, "halted", None),
        session(SECOND, "detached", None),
    ];
    assert_eq!(from_sessions(&free), Step::One(id(FIRST)));
}

#[test]
fn several_open_sessions_are_a_choice() {
    let sessions = [
        session(FIRST, "halted", None),
        session(SECOND, "running", None),
    ];
    let choice = several(from_sessions(&sessions));
    assert_eq!(choice.found, "2 sessions are open");
    assert_eq!(choice.candidates.len(), 2);
    assert_eq!(choice.candidates[1]["session_id"], SECOND);
    assert_eq!(choice.candidates[1]["controller"], Value::Null);
}

#[test]
fn the_one_available_probe_is_attached() {
    let probes = [probe("a", Some(FIRST)), probe("b", None)];
    assert_eq!(from_probes(&probes), Ok("b".to_owned()));
}

#[test]
fn no_probe_listed_is_a_choice_saying_so() {
    let choice = from_probes(&[]).unwrap_err();
    assert_eq!(choice.found, "no probe is listed");
    assert!(choice.candidates.is_empty());
}

#[test]
fn a_probe_not_available_is_not_taken() {
    let choice = from_probes(&[probe("a", Some(FIRST))]).unwrap_err();
    assert_eq!(choice.found, "1 probe listed, none free");
    assert_eq!(
        choice.candidates,
        vec![json!({"selector": "a", "serial": "S1", "session_id": FIRST,
            "attaching": false, "access": "allowed"})]
    );
}

#[test]
fn a_probe_with_an_attach_under_way_or_no_access_is_not_taken() {
    let mut attaching = probe("a", None);
    attaching.attaching = true;
    let mut denied = probe("b", None);
    denied.access = serde_json::from_value(json!("denied")).unwrap();
    let choice = from_probes(&[attaching, denied]).unwrap_err();
    assert_eq!(choice.found, "2 probes listed, none free");
    assert_eq!(choice.candidates[0]["attaching"], true);
    assert_eq!(choice.candidates[1]["access"], "denied");
}

#[test]
fn a_probe_that_cannot_be_opened_is_never_the_one_probe_taken() {
    let mut attaching = probe("a", None);
    attaching.attaching = true;
    let mut denied = probe("b", None);
    denied.access = serde_json::from_value(json!("denied")).unwrap();
    for closed in [attaching, denied] {
        let alone = from_probes(std::slice::from_ref(&closed)).unwrap_err();
        assert_eq!(alone.found, "1 probe listed, none free");
        let beside = from_probes(&[closed, probe("c", None)]);
        assert_eq!(beside, Ok("c".to_owned()));
    }
}

#[test]
fn two_available_probes_are_a_choice() {
    let probes = [probe("a", None), probe("b", None)];
    let choice = from_probes(&probes).unwrap_err();
    assert_eq!(choice.found, "2 probes listed, 2 free");
    assert_eq!(choice.candidates.len(), 2);
}

#[test]
fn controlled_sessions_come_first_in_the_choice_with_their_holder() {
    let sessions = [
        session(FIRST, "running", Some("gdb")),
        session(SECOND, "detached", Some("tui")),
    ];
    let controlled = controlled(&sessions);
    assert_eq!(controlled.len(), 1);
    let choice = listed(&controlled, &[], &[probe("a", Some(FIRST))]);
    assert_eq!(
        choice.found,
        "1 session is held by another client and 1 probe listed, none free"
    );
    assert_eq!(choice.candidates[0]["session_id"], FIRST);
    assert_eq!(choice.candidates[0]["controller"], "gdb");
    assert_eq!(choice.candidates[1]["selector"], "a");
}

#[test]
fn a_change_stops_at_another_clients_session_beside_one_free_probe() {
    let sessions = [session(FIRST, "running", Some("gdb"))];
    let controlled = from_listed(true, &sessions).unwrap_err();
    let probes = [probe("a", Some(FIRST)), probe("b", None)];
    let choice = stopped(&controlled, &sessions, &probes);
    assert_eq!(
        choice.found,
        "1 session is held by another client and 2 probes listed, 1 free"
    );
    assert_eq!(choice.candidates.len(), 3);
    assert_eq!(choice.candidates[0]["session_id"], FIRST);
    assert_eq!(choice.candidates[0]["controller"], "gdb");
    assert_eq!(choice.candidates[1]["selector"], "a");
    assert_eq!(choice.candidates[2]["selector"], "b");
}

#[test]
fn a_change_stops_before_a_free_open_session_and_lists_both() {
    let sessions = [
        session(FIRST, "running", Some("gdb")),
        session(SECOND, "halted", None),
    ];
    let controlled = from_listed(true, &sessions).unwrap_err();
    assert_eq!(controlled, [sessions[0].clone()]);
    let choice = stopped(&controlled, &sessions, &[]);
    assert_eq!(
        choice.found,
        "1 session is held by another client and 1 session is open and no probe is listed"
    );
    assert_eq!(choice.candidates.len(), 2);
    assert_eq!(choice.candidates[0]["session_id"], FIRST);
    assert_eq!(choice.candidates[1]["session_id"], SECOND);
    assert_eq!(choice.candidates[1]["controller"], Value::Null);
}

#[test]
fn a_detached_session_does_not_stop_a_change_nor_join_its_choice() {
    let sessions = [
        session(FIRST, "detached", Some("gdb")),
        session(SECOND, "detached", None),
    ];
    assert_eq!(from_listed(true, &sessions), Ok(Step::None));
    let controlled = [session(FIRST, "running", Some("gdb"))];
    let choice = stopped(&controlled, &sessions, &[]);
    assert_eq!(choice.candidates.len(), 1);
    assert_eq!(choice.candidates[0]["session_id"], FIRST);
}

#[test]
fn with_no_controlled_session_a_change_still_takes_the_free_one() {
    let free = [
        session(FIRST, "halted", None),
        session(SECOND, "detached", None),
    ];
    assert_eq!(from_listed(true, &free), Ok(Step::One(id(FIRST))));
    assert_eq!(from_listed(true, &[]), Ok(Step::None));
}

#[test]
fn a_read_is_not_stopped_by_a_controlled_session() {
    let sessions = [session(FIRST, "running", Some("gdb"))];
    assert_eq!(from_listed(false, &sessions), Ok(Step::One(id(FIRST))));
}

#[test]
fn a_choice_names_the_argument_to_give() {
    let choice = Choice {
        found: "2 sessions are open".to_owned(),
        candidates: vec![],
    };
    let failure = choice.failure(SESSION_ID, SESSION_ID).to_json();
    assert_eq!(failure["argument"], "session_id");
    assert_eq!(failure["action"], "fix_request");
    assert_eq!(failure["target_state_uncertain"], false);
    assert!(
        failure["message"]
            .as_str()
            .unwrap()
            .starts_with("2 sessions are open; give session_id"),
        "{failure}"
    );
}

#[test]
fn a_held_session_refused_as_gone_detached_or_taken_is_forgotten_with_a_note() {
    let hub = unconnected();
    for (code, reason) in [
        (ErrorCode::NoController, None),
        (ErrorCode::InvalidState, Some("session_detached")),
        (ErrorCode::InvalidParams, Some("unknown_session")),
    ] {
        hub.hold(id(FIRST));
        let failure = hub.refused(coded(code, reason), id(FIRST)).to_json();
        assert_eq!(
            failure["note"], PICK_AGAIN,
            "{code:?} {reason:?}: {failure}"
        );
        assert_eq!(failure["code"], code.code(), "{failure}");
        assert!(hub.held().is_empty(), "{code:?} {reason:?}");
    }
}

#[test]
fn another_refusal_or_one_on_a_session_not_held_is_left_as_is() {
    let hub = unconnected();
    hub.hold(id(FIRST));
    let other = coded(ErrorCode::InvalidState, Some("flash_in_progress"));
    let failure = hub.refused(other, id(FIRST)).to_json();
    assert!(failure.get("note").is_none(), "{failure}");
    assert_eq!(hub.held(), [id(FIRST)]);
    let taken = coded(ErrorCode::NoController, None);
    let failure = hub.refused(taken, id(SECOND)).to_json();
    assert!(failure.get("note").is_none(), "{failure}");
    assert_eq!(hub.held(), [id(FIRST)]);
}

#[test]
fn only_a_hub_refusal_of_the_attach_gets_the_no_target_note() {
    let refused = no_target_named(coded(ErrorCode::InvalidState, Some("not_detected"))).to_json();
    assert_eq!(refused["note"], NO_TARGET_NAMED, "{refused}");
    // A stop with no reason, and a fix_request with no step of its own, keep their own step
    let fix_request = json!({"action": "fix_request", "target_state_uncertain": false});
    for (failure, action) in [
        (refusal(ErrorCode::InvalidState, None), "stop"),
        (
            refusal(ErrorCode::InvalidState, Some(fix_request)),
            "fix_request",
        ),
    ] {
        let own = failure.to_json();
        let refused = no_target_named(failure).to_json();
        assert!(refused.get("note").is_none(), "{refused}");
        assert_eq!(refused["action"], action, "{refused}");
        assert_eq!(refused["next_step"], own["next_step"], "{refused}");
        assert!(refused["next_step"].is_string(), "{refused}");
    }
    let reasons = ["driver", "probe_reserved", "worker_busy", "internal_error"];
    for reason in reasons
        .into_iter()
        .chain(["busy_device", "probe_releasing"])
    {
        let failure = coded(ErrorCode::InvalidState, Some(reason));
        let own = failure.to_json();
        let refused = no_target_named(failure).to_json();
        assert!(refused.get("note").is_none(), "{refused}");
        assert_eq!(refused["next_step"], own["next_step"], "{refused}");
    }
    let replug = json!({"action": "replug_probe", "target_state_uncertain": false});
    let refused = no_target_named(refusal(ErrorCode::InvalidState, Some(replug))).to_json();
    assert!(refused.get("note").is_none(), "{refused}");
    assert_eq!(refused["action"], "replug_probe", "{refused}");
    assert!(refused["next_step"].is_string(), "{refused}");
    for failure in [Failure::Lost, Failure::Client(ClientError::Timeout)] {
        let failure = no_target_named(failure).to_json();
        assert!(failure.get("note").is_none(), "{failure}");
    }
}
