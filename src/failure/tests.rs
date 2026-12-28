use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use opi_client::{AccessError, ClientError};
use opi_crash::private::{EntryReason, Place, Refusal};
use opi_protocol::{ErrorCode, HubStopCause, RpcErrorData, StopAuthority, StopCaller};
use serde_json::{Value, json};

use super::*;
use crate::endpoint::Endpoint;
use crate::tests::{serve, stub_listener};

#[path = "../../tests/common/golden.rs"]
mod golden;

use golden::{golden, type_name};

/// The most characters of any next step, the flash tail included
const NEXT_STEP_MAX: usize = 160;

/// Most characters of a next step after a finished flash
const STEP_AFTER_FLASH_MAX: usize = 200;

/// Step after a finished flash of a refusal that asks for a changed call
const CHANGED_AFTER_FLASH: &str = "the image was written: go on with opi_rtt_read, its arguments \
     changed as the message says";

/// Step after a finished flash on a target whose state is in doubt
const CHECK_AFTER_FLASH: &str = "the image was written; opi_debug_stop_reason reads the target's \
     state, then opi_rtt_read";

/// Step after a finished flash of a failure only a person can judge
const STOP_AFTER_FLASH: &str =
    "the image was written; a person reads the message before more calls";

/// Samples of refusals made before a call sends anything, never after its flash
const REFUSED_BEFORE_A_FLASH: [&str; 5] = [
    "choice",
    "receipt",
    "read_only",
    "busy",
    "outcome_uncertain",
];

/// Step after a finished flash that keeps the step of its action
fn written(step: &str) -> String {
    format!("the image was written: {step}, then opi_rtt_read")
}

/// opi-hub error with the code and, when given, typed data read from JSON
pub(crate) fn refusal(code: ErrorCode, data: Option<Value>) -> Failure {
    Failure::Client(ClientError::Hub {
        code,
        message: "refused".to_owned(),
        data: data.map(|data| Box::new(serde_json::from_value::<RpcErrorData>(data).unwrap())),
        raw_data: None,
    })
}

/// File mode other accounts can write with
const WRITABLE: u32 = 0o666;

/// Refusal of a file by the check of the opi-hub key
fn refused_entry(path: &Path, reason: EntryReason) -> Refusal {
    Refusal {
        place: Place::Entry,
        kind: None,
        path: path.to_owned(),
        reason,
    }
}

/// One hub key refusal of each kind, with the action its view takes
fn access_refusals() -> [(AccessError, &'static str); 12] {
    let path = PathBuf::from("/run/opi/hub.key");
    let url = "wss://127.0.0.1:1".to_owned();
    let presented = "11".repeat(32);
    let saved = "22".repeat(32);
    [
        (
            AccessError::Unreadable {
                path: path.clone(),
                source: Arc::new(std::io::Error::other("denied")),
            },
            "fix_setup",
        ),
        (
            AccessError::Unsafe(refused_entry(&path, EntryReason::Rights(WRITABLE))),
            "fix_setup",
        ),
        (
            AccessError::Refused {
                url: url.clone(),
                path: path.clone(),
            },
            "retry_later",
        ),
        (
            AccessError::NotTheHub {
                url: url.clone(),
                path: path.clone(),
            },
            "fix_setup",
        ),
        (
            AccessError::NoSecureConnection {
                url: url.clone(),
                source: Arc::new(std::io::Error::other("no TLS")),
            },
            "fix_setup",
        ),
        (
            AccessError::NamedUnsafe(refused_entry(&path, EntryReason::Rights(WRITABLE))),
            "fix_setup",
        ),
        (
            AccessError::OtherOwner {
                path: path.clone(),
                owner: "builder".to_owned(),
            },
            "fix_setup",
        ),
        (
            AccessError::NamedRefused {
                url: url.clone(),
                path: path.clone(),
            },
            "fix_setup",
        ),
        (
            AccessError::SavedPinMismatch {
                url: url.clone(),
                path: path.clone(),
                presented: presented.parse().unwrap(),
                saved: saved.parse().unwrap(),
            },
            "fix_setup",
        ),
        (
            AccessError::TrustMismatch {
                url,
                given: saved.parse().unwrap(),
                presented: presented.parse().unwrap(),
            },
            "fix_setup",
        ),
        (
            AccessError::PinStore {
                path: path.clone(),
                source: Arc::new(std::io::Error::other("denied")),
            },
            "fix_setup",
        ),
        (
            AccessError::CertUnusable {
                path,
                source: Arc::new(std::io::Error::other("no key")),
            },
            "fix_setup",
        ),
    ]
}

/// The four view members of a failure, in order
fn view_of(failure: &Failure) -> Value {
    let json = failure.to_json();
    json!([
        json["reason"],
        json["action"],
        json["target_state_uncertain"],
        json["origin"],
    ])
}

#[test]
fn a_hub_refusal_keeps_its_code_message_and_data_as_fields() {
    let failure = Failure::Client(ClientError::Hub {
        code: ErrorCode::InvalidParams,
        message: "no such session".to_owned(),
        data: None,
        raw_data: Some(json!({"session_id": "sess-1"})),
    });
    assert_eq!(
        failure.to_json(),
        json!({
            "code": ErrorCode::InvalidParams.code(),
            "message": "no such session",
            "data": {"session_id": "sess-1"},
            "reason": null,
            "action": "stop",
            "target_state_uncertain": true,
            "origin": null,
            "next_step": "a person reads the message before more calls",
        })
    );
    let after = failure.after_a_drop().to_json();
    assert_eq!(after["code"], ErrorCode::InvalidParams.code());
    assert_eq!(after["note"], HELD_BEFORE_A_DROP);
}

#[test]
fn an_argument_failure_names_the_argument_and_is_an_error_result() {
    let failure = Failure::argument("data", "not hex");
    let result = failure.result();
    assert_eq!(result.is_error, Some(true));
    assert_eq!(failure.to_json()["argument"], "data");
}

#[test]
fn a_hub_refusal_lifts_the_four_and_keeps_its_data_whole_and_its_detail_only_there() {
    let data = json!({"code": "program_reset_failed", "action": "check_target",
        "target_state_uncertain": false, "origin": "target", "detail": "reset failed",
        "outcome": "verified", "bytes_written": 64});
    let failure = refusal(ErrorCode::InvalidState, Some(data.clone()));
    let json = failure.to_json();
    assert_eq!(json["data"], data);
    assert_eq!(
        view_of(&failure),
        json!(["program_reset_failed", "check_target", false, "target"])
    );
    assert!(json.get("detail").is_none(), "{json}");
    let result = serde_json::to_value(failure.result()).unwrap();
    assert_eq!(result["structuredContent"], json);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(text).unwrap(), json);
    assert_eq!(result["isError"], true);
}

#[test]
fn hub_data_with_a_member_the_typed_data_leaves_out_is_shown_as_sent() {
    let read = json!({"code": "target_lost", "action": "check_target",
        "target_state_uncertain": false, "origin": "target"});
    let mut sent = read.clone();
    sent["warnings"] = json!(["a", 7]);
    sent["later_member"] = json!({"n": 1});
    let failure = Failure::Client(ClientError::Hub {
        code: ErrorCode::TransportLoss,
        message: "refused".to_owned(),
        data: Some(Box::new(
            serde_json::from_value::<RpcErrorData>(read).unwrap(),
        )),
        raw_data: Some(sent.clone()),
    });
    assert_eq!(failure.to_json()["data"], sent);
    assert_eq!(
        view_of(&failure),
        json!(["target_lost", "check_target", false, "target"])
    );
}

#[test]
fn a_malformed_hub_error_reads_stop_and_uncertain_with_its_data_as_sent() {
    let hub = |data, raw_data| {
        Failure::Client(ClientError::Hub {
            code: ErrorCode::InvalidState,
            message: "refused".to_owned(),
            data,
            raw_data,
        })
    };
    let no_action = json!({"code": "invalid_state", "target_state_uncertain": false});
    let no_flag = json!({"code": "invalid_state", "action": "retry"});
    let cases = [
        (hub(None, None), Value::Null),
        (hub(None, Some(json!("not data"))), json!("not data")),
        (
            refusal(ErrorCode::InvalidState, Some(no_action.clone())),
            no_action,
        ),
        (
            refusal(ErrorCode::InvalidState, Some(no_flag.clone())),
            no_flag,
        ),
    ];
    for (failure, data) in cases {
        let json = failure.to_json();
        assert_eq!(json["action"], "stop", "{json}");
        assert_eq!(json["target_state_uncertain"], true, "{json}");
        assert_eq!(json["data"], data, "{json}");
    }
}

#[test]
fn an_unknown_action_word_reads_stop_and_is_kept_in_data() {
    let failure = refusal(
        ErrorCode::InvalidState,
        Some(json!({"code": "invalid_state", "action": "dance",
            "target_state_uncertain": false})),
    );
    let json = failure.to_json();
    assert_eq!(json["action"], "stop", "{json}");
    assert_eq!(json["target_state_uncertain"], false, "{json}");
    assert_eq!(json["data"]["action"], "dance", "{json}");
}

#[test]
fn own_failures_set_action_and_flag_and_no_reason_origin_or_detail() {
    let flash = |unknown_outcome: Option<&str>| Failure::Flash {
        unknown_outcome: unknown_outcome.map(str::to_owned),
        result: json!({"outcome": "verify_failed"}),
    };
    let mut cases = vec![
        (Failure::argument("data", "not hex"), "fix_request", false),
        (
            Failure::Connect {
                endpoint: "wss://127.0.0.1:1".to_owned(),
                error: "refused".to_owned(),
            },
            "fix_setup",
            false,
        ),
        (
            Failure::TimedOut {
                timeout_ms: 10,
                floor_ms: 10,
            },
            "retry_later",
            false,
        ),
        (Failure::Lost, "check_target", true),
        (Failure::ReadLost, "retry_later", false),
        (Failure::Stopped(ClientError::Closed), "check_target", true),
        (flash(Some("bogus")), "check_target", true),
        (flash(None), "check_target", false),
        (Failure::Client(ClientError::Timeout), "stop", true),
    ];
    for (refusal, action) in access_refusals() {
        let failure = Failure::Client(ClientError::Access(refusal.clone()));
        assert_eq!(
            failure.to_json()["message"],
            json!(refusal.to_string()),
            "{failure:?}"
        );
        cases.push((failure, action, false));
    }
    for (failure, action, uncertain) in cases {
        assert_eq!(
            view_of(&failure),
            json!([null, action, uncertain, null]),
            "{failure:?}"
        );
        let json = failure.to_json();
        assert!(json.get("detail").is_none(), "{json}");
        let hub = refusal(
            ErrorCode::InvalidState,
            Some(json!({"action": action, "target_state_uncertain": uncertain})),
        );
        assert_eq!(
            failure.to_json()["next_step"],
            hub.to_json()["next_step"],
            "{failure:?}"
        );
    }
}

#[test]
fn a_key_refusal_at_connect_is_the_clients_error_and_any_other_a_connect_failure() {
    let endpoint = "opi-hub named in /run/opi/endpoint.json";
    for (refusal, action) in access_refusals() {
        let failure = Failure::connect(endpoint.to_owned(), ClientError::Access(refusal.clone()));
        if matches!(refusal, AccessError::NoSecureConnection { .. }) {
            // Failed TLS handshake is no key refusal, hub not reached
            assert!(matches!(failure, Failure::Connect { .. }), "{failure:?}");
            assert_eq!(failure.to_json()["action"], action);
            continue;
        }
        assert!(
            matches!(failure, Failure::Client(ClientError::Access(_))),
            "{failure:?}"
        );
        let json = failure.to_json();
        assert_eq!(json["action"], action, "{json}");
        assert_eq!(json["message"], json!(refusal.to_string()), "{json}");
    }
    let Failure::Connect {
        endpoint: named,
        error,
    } = Failure::connect(endpoint.to_owned(), ClientError::Timeout)
    else {
        panic!("a timeout at connect is not a connect failure");
    };
    assert_eq!(named, endpoint);
    assert_eq!(error, ClientError::Timeout.to_string());
}

/// Transport failure with this io error kind, as a connect reports it
fn transport(kind: std::io::ErrorKind) -> ClientError {
    ClientError::Transport(Arc::new(std::io::Error::from(kind)))
}

#[test]
fn a_refused_connect_says_no_hub_runs_and_names_opi_hub_start() {
    let endpoint = "the address in /run/opi/endpoint.json";
    let refused = transport(std::io::ErrorKind::ConnectionRefused);
    let failure = Failure::connect(endpoint.to_owned(), refused.clone());
    assert!(matches!(failure, Failure::NoHub { .. }), "{failure:?}");
    let json = failure.to_json();
    assert_eq!(
        json["message"],
        format!("cannot connect to opi-hub: none is running at {endpoint} ({refused})"),
        "{json}"
    );
    assert!(
        !json["message"]
            .as_str()
            .unwrap()
            .contains("opi-hub at opi-hub"),
        "{json}"
    );
    assert_eq!(view_of(&failure), json!([null, "fix_setup", false, null]));
    assert_eq!(json["next_step"], START_HUB, "{json}");
    assert!(START_HUB.contains("`opi hub start`"), "{START_HUB}");
    assert!(json.get("detail").is_none(), "{json}");
}

#[test]
fn a_connect_failure_with_a_listener_keeps_the_connect_view_and_setup_step() {
    let endpoint = "wss://127.0.0.1:1";
    for error in [
        ClientError::Timeout,
        transport(std::io::ErrorKind::TimedOut),
        transport(std::io::ErrorKind::ConnectionReset),
        ClientError::Access(AccessError::NoSecureConnection {
            url: endpoint.to_owned(),
            source: Arc::new(std::io::Error::other("no TLS")),
        }),
    ] {
        let failure = Failure::connect(endpoint.to_owned(), error.clone());
        assert!(
            matches!(failure, Failure::Connect { .. }),
            "{error}: {failure:?}"
        );
        let json = failure.to_json();
        assert_eq!(
            json["message"],
            format!("cannot connect to opi-hub at {endpoint}: {error}"),
            "{json}"
        );
        assert_eq!(json["action"], "fix_setup", "{json}");
        assert_eq!(json["next_step"], FIX_SETUP, "{json}");
    }
}

#[test]
fn a_refusal_after_a_drop_keeps_the_inner_view() {
    let inner = refusal(
        ErrorCode::InvalidState,
        Some(json!({"code": "no_controller", "action": "acquire_control",
            "target_state_uncertain": false, "origin": "hub"})),
    );
    let expected = view_of(&inner);
    let after = inner.after_a_drop();
    assert_eq!(view_of(&after), expected);
    assert_eq!(after.to_json()["note"], HELD_BEFORE_A_DROP);
}

/// Next step of a hub refusal with this action word and data members
fn step_of(action: &str, more: Value) -> String {
    let mut data = json!({"action": action, "target_state_uncertain": false});
    if let Value::Object(more) = more {
        data.as_object_mut().unwrap().extend(more);
    }
    let json = refusal(ErrorCode::InvalidState, Some(data)).to_json();
    json["next_step"].as_str().unwrap().to_owned()
}

#[test]
fn each_action_names_its_next_step_and_a_flash_left_uncertain_adds_flash_program() {
    let golden: Value =
        serde_json::from_str(include_str!("../../tests/golden/tools.json")).unwrap();
    let served: Vec<&str> = golden
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    // Each word with the tools its step names and the words it must hold
    let cases: [(&str, &[&str], &[&str]); 10] = [
        ("retry", &[], &["same tool"]),
        ("retry_later", &[], &["same tool", "in a moment"]),
        ("check_target", &["opi_debug_stop_reason"], &[]),
        (
            "acquire_control",
            &["opi_session_acquire", "opi_session_list"],
            &[],
        ),
        ("reattach", &["opi_session_attach"], &[]),
        (
            "replug_probe",
            &["opi_probe_list", "opi_session_attach"],
            &["a person"],
        ),
        ("fix_request", &[], &["tool list"]),
        ("fix_setup", &[], &["a person"]),
        ("confirm", &[], &["a person"]),
        ("stop", &[], &["a person"]),
    ];
    for (action, tools, words) in cases {
        let step = step_of(action, json!({}));
        for tool in tools {
            assert!(step.contains(tool), "{action}: {step}");
            assert!(served.contains(tool), "{tool} is not served");
        }
        for word in words {
            assert!(step.contains(word), "{action}: {step}");
        }
        if words.contains(&"a person") {
            assert!(step.starts_with("a person"), "{action}: {step}");
        }
        let tailed = step_of(action, json!({"next_step": "flash.program"}));
        assert_eq!(tailed, format!("{step}{FLASH_AGAIN}"), "{action}");
        assert!(
            tailed.chars().count() <= NEXT_STEP_MAX,
            "{action}: {tailed}"
        );
    }
    assert!(served.contains(&"opi_flash_program"));
    assert!(FLASH_AGAIN.contains("opi_flash_program again"));
    for action in ["check_target", "replug_probe"] {
        let tailed = step_of(action, json!({"next_step": "flash.program"}));
        assert!(tailed.ends_with(FLASH_AGAIN), "{action}: {tailed}");
        for other in [json!({}), json!({"next_step": "flash.erase"})] {
            let step = step_of(action, other);
            assert!(!step.contains("opi_flash_program"), "{action}: {step}");
        }
    }
    assert!(NO_CONTROL_BLOCK.chars().count() <= NEXT_STEP_MAX);
}

#[test]
fn a_failure_with_a_note_has_no_next_step_and_one_without_has_one() {
    let inner = || {
        refusal(
            ErrorCode::InvalidState,
            Some(json!({"code": "no_controller", "action": "acquire_control",
                "target_state_uncertain": false})),
        )
    };
    for (noted, note) in [
        (inner().after_a_drop(), HELD_BEFORE_A_DROP),
        (inner().noted(PICK_AGAIN), PICK_AGAIN),
        (inner().noted(NO_TARGET_NAMED), NO_TARGET_NAMED),
    ] {
        let json = noted.to_json();
        assert_eq!(json["note"], note, "{json}");
        assert!(json.get("next_step").is_none(), "{json}");
    }
    // A read after the flash that met the drop keeps the flash too
    let json = inner()
        .after_a_drop()
        .after_flash(json!({"outcome": "verified"}))
        .to_json();
    assert_eq!(json["note"], HELD_BEFORE_A_DROP, "{json}");
    assert_eq!(json["next_step"], written(ACQUIRE_CONTROL), "{json}");
    assert_eq!(json["flash"], json!({"outcome": "verified"}), "{json}");
    let plain = inner().to_json();
    assert!(plain.get("note").is_none(), "{plain}");
    assert_eq!(plain["next_step"], step_of("acquire_control", json!({})));
    let lost = Failure::Lost.to_json();
    assert_eq!(lost["message"], LOST);
    assert_eq!(lost["next_step"], step_of("check_target", json!({})));
}

#[test]
fn a_second_note_keeps_the_first() {
    let json = Failure::Lost.noted(PICK_AGAIN).noted(ERASED_NOTE).to_json();
    assert_eq!(
        json["note"],
        format!("{PICK_AGAIN} {ERASED_NOTE}"),
        "{json}"
    );
}

#[test]
fn rtt_not_found_after_the_flash_names_the_step_of_its_action() {
    let flash = json!({"kept": true});
    let code = WorkerErrorCode::RttNotFound.as_str();
    let rtt = |action: &str| {
        refusal(
            ErrorCode::InvalidState,
            Some(json!({"code": code, "action": action, "target_state_uncertain": false})),
        )
        .after_flash(flash.clone())
    };
    for (action, step) in [
        ("check_target", CHECK_AFTER_FLASH),
        ("stop", STOP_AFTER_FLASH),
    ] {
        let json = rtt(action).to_json();
        assert_eq!(json["next_step"], step, "{json}");
        assert_eq!(json["flash"], flash, "{json}");
        assert_eq!(json["action"], action, "{json}");
    }
    let json = rtt("fix_request").to_json();
    assert_eq!(json["next_step"], NO_CONTROL_BLOCK, "{json}");
    assert!(
        NO_CONTROL_BLOCK.contains("opi_rtt_read") && NO_CONTROL_BLOCK.contains("control block")
    );
    assert_eq!(json["flash"], flash, "{json}");
    assert_eq!(json["action"], "fix_request", "{json}");
}

#[tokio::test]
async fn no_failure_after_the_flash_says_to_flash_again_or_that_nothing_changed() {
    let samples = samples().await;
    assert_eq!(samples.len(), VIEW_ARMS);
    for (arm, case, failure) in samples {
        let json = failure
            .after_flash(json!({"outcome": "verified"}))
            .to_json();
        let step = json["next_step"].as_str().unwrap_or_default();
        assert!(
            step.starts_with("the image was written"),
            "{arm}, {case}: {json}"
        );
        assert!(
            step.chars().count() <= STEP_AFTER_FLASH_MAX,
            "{case}: {step}"
        );
        let text = json.to_string();
        if REFUSED_BEFORE_A_FLASH.contains(&arm) {
            continue;
        }
        for wrong in [
            "the same tool again",
            "call again",
            "without session_id",
            "nothing was changed",
        ] {
            assert!(!text.contains(wrong), "{arm}, {case}: {wrong}: {json}");
        }
    }
}

#[test]
fn a_failure_after_the_flash_goes_on_by_what_still_stands() {
    let flash = json!({"outcome": "verified"});
    let step = |failure: Failure| failure.after_flash(flash.clone()).to_json()["next_step"].clone();
    let by_action = |action: &str| step(state_refusal("made_up", action, &json!({})));
    for action in ["retry", "retry_later"] {
        assert_eq!(by_action(action), READ_ON, "{action}");
    }
    assert_eq!(by_action("fix_request"), CHANGED_AFTER_FLASH);
    for (action, words) in [
        ("acquire_control", "opi_session_acquire"),
        ("replug_probe", "a person unplugs and replugs the probe"),
        ("fix_setup", "a person changes"),
        ("confirm", "a person starts this server"),
    ] {
        let after = by_action(action);
        assert_eq!(after, written(&step_of(action, json!({}))), "{action}");
        assert!(after.as_str().unwrap().contains(words), "{after}");
    }
    assert_eq!(by_action("reattach"), ATTACH_AND_READ);
    assert_eq!(by_action("check_target"), CHECK_AFTER_FLASH);
    assert_eq!(by_action("stop"), STOP_AFTER_FLASH);
    // A session that is gone comes before the action word
    for action in ["check_target", "stop"] {
        let gone = state_refusal("session_detached", action, &json!({}));
        assert_eq!(step(gone), ATTACH_AND_READ, "{action}");
    }
    for (reason, expected) in [
        (HubStateReason::UnknownSession, ATTACH_AND_READ),
        (HubStateReason::SessionDetached, ATTACH_AND_READ),
        (HubStateReason::RttNotSubscribed, READ_ON),
        (HubStateReason::RttChannelMissing, READ_ON_CHANNEL),
    ] {
        assert_eq!(step(fix_refusal(reason.as_str(), &json!({}))), expected);
    }
    let timed_out = || Failure::TimedOut {
        timeout_ms: 10,
        floor_ms: 10,
    };
    assert_eq!(step(timed_out()), READ_ON);
    let searched = searching().after_flash(flash.clone()).to_json();
    assert!(searched.get("note").is_none(), "{searched}");
    let block = searched["next_step"].as_str().unwrap();
    for word in [
        "opi_rtt_read",
        "control_block",
        "_SEGGER_RTT",
        "opi_elf_symbols",
    ] {
        assert!(block.contains(word), "{word}: {block}");
    }
    let no_hub = step(Failure::NoHub {
        endpoint: "wss://127.0.0.1:1".to_owned(),
        error: "refused".to_owned(),
    });
    assert!(
        no_hub.as_str().unwrap().contains("opi hub start"),
        "{no_hub}"
    );
    let order = ["opi hub start", "opi_session_attach", "opi_rtt_read"]
        .map(|word| no_hub.as_str().unwrap().find(word).unwrap());
    assert!(order.is_sorted(), "{no_hub}");
}

/// opi-hub `confirm` refusal data of these failed checks
pub(crate) fn confirm_data(checks: &[&str]) -> Value {
    json!({"action": "confirm", "target_state_uncertain": false,
        "code": "user_file_check_failed", "checks": checks})
}

/// opi-hub `confirm` refusal of a failed user file check
pub(crate) fn confirm_refusal() -> Failure {
    refusal(
        ErrorCode::InvalidState,
        Some(confirm_data(&["regions_overlap"])),
    )
}

/// The failed check refusal of a hub `confirm`, its board and receipt
fn check_failed(receipt: Option<Value>, clash: Option<Vec<String>>) -> Failure {
    Failure::CheckFailed {
        failure: Box::new(confirm_refusal()),
        board: json!({"probe": "p", "target": "t"}),
        receipt,
        clash,
    }
}

#[test]
fn confirm_names_the_start_flag_and_a_receipt_replaces_it() {
    let step = step_of("confirm", json!({}));
    assert!(step.starts_with("a person"), "{step}");
    assert!(step.contains("--accept-failed-checks"), "{step}");

    let refused = check_failed(None, None).to_json();
    assert_eq!(refused["next_step"], step, "{refused}");
    assert_eq!(refused["action"], "confirm", "{refused}");
    assert_eq!(refused["board"], json!({"probe": "p", "target": "t"}));
    assert!(refused.get("accept_failed_checks").is_none(), "{refused}");
    assert!(refused.get("probe_clash").is_none(), "{refused}");

    let receipt = sample_receipt();
    let offered = check_failed(Some(receipt.clone()), None).to_json();
    assert_eq!(offered["accept_failed_checks"], receipt, "{offered}");
    assert_eq!(offered["next_step"], ACCEPT_STEP, "{offered}");
    assert!(ACCEPT_STEP.contains("accept_failed_checks"));
    assert!(ACCEPT_STEP.chars().count() <= NEXT_STEP_MAX);

    let clash = check_failed(None, Some(vec!["a".to_owned(), "b".to_owned()])).to_json();
    assert_eq!(clash["probe_clash"], json!(["a", "b"]), "{clash}");
    assert_eq!(clash["next_step"], step, "{clash}");
}

#[test]
fn own_check_refusals_set_their_action_and_name_the_argument() {
    let receipt = Failure::Receipt("probe is not this session's probe".to_owned()).to_json();
    assert_eq!(receipt["action"], "fix_request", "{receipt}");
    assert_eq!(receipt["argument"], "accept_failed_checks", "{receipt}");
    assert!(
        receipt["message"]
            .as_str()
            .unwrap()
            .ends_with("nothing was changed on the target"),
        "{receipt}"
    );
}

/// opi-hub state refusal with code, `fix_request` and extra data members
fn fix_refusal(code: &str, extra: &Value) -> Failure {
    state_refusal(code, "fix_request", extra)
}

/// opi-hub state refusal with code, action word and extra data members
fn state_refusal(code: &str, action: &str, extra: &Value) -> Failure {
    coded_refusal(ErrorCode::InvalidState, code, action, extra)
}

/// opi-hub refusal with error code, data code, action word and extras
fn coded_refusal(error: ErrorCode, code: &str, action: &str, extra: &Value) -> Failure {
    let mut data = json!({"code": code, "action": action,
        "target_state_uncertain": false});
    data.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    refusal(error, Some(data))
}

/// Next steps of the failure plain, after a match and after a flash
fn wrapped_steps(failure: impl Fn() -> Failure) -> [Value; 3] {
    [
        failure(),
        failure().after_match(found(), None),
        failure().after_flash(json!({"outcome": "verified"})),
    ]
    .map(|failure| failure.to_json()["next_step"].clone())
}

/// Text members of a match that found its text
fn found() -> Map<String, Value> {
    let mut found = Map::new();
    found.insert("found".to_owned(), json!(true));
    found
}

#[test]
fn a_gone_session_names_its_step_through_the_wrappers_unless_noted() {
    // Detached means attach again with any word, unknown means pick again
    let cases = [
        ("unknown_session", "fix_request", PICK_STEP),
        ("session_detached", "reattach", REATTACH),
        ("session_detached", "fix_request", REATTACH),
    ];
    for (code, action, step) in cases {
        let gone = || state_refusal(code, action, &json!({}));
        assert_eq!(gone().to_json()["next_step"], step, "{code} {action}");
        let wrapped = gone()
            .after_match(found(), None)
            .after_flash(json!({"outcome": "verified"}));
        let halt = format!("the image was written: {ATTACH}, then opi_debug_halt");
        assert_eq!(wrapped.to_json()["next_step"], halt, "{code} {action}");
        let noted = || gone().noted(PICK_AGAIN).after_match(found(), None);
        assert!(noted().to_json().get("next_step").is_none());
        let noted = noted()
            .after_flash(json!({"outcome": "verified"}))
            .to_json();
        assert_eq!(noted["next_step"], halt, "{noted}");
        assert_eq!(noted["note"], PICK_AGAIN, "{noted}");
        assert_eq!(noted["found"], true, "{noted}");
    }
    let other = state_refusal("flash_in_progress", "retry_later", &json!({})).to_json();
    assert_eq!(other["next_step"], step_of("retry_later", json!({})));
    assert!(PICK_STEP.chars().count() <= NEXT_STEP_MAX);
    let retry = PICK_STEP.find("call the same tool again without session_id");
    let list = PICK_STEP.find("opi_session_list");
    assert!(retry.is_some() && retry < list, "{PICK_STEP}");
    assert!(
        PICK_STEP.contains("ask first only before a write, flash or reset"),
        "{PICK_STEP}"
    );
}

#[test]
fn a_reason_refusal_names_its_own_step_through_the_wrappers_unless_noted() {
    let steps = [
        (
            HubStateReason::ProbeInSession,
            IN_SESSION_STEP,
            CHANGED_AFTER_FLASH,
        ),
        (
            HubStateReason::BreakpointNotSet,
            NO_BREAKPOINT_STEP,
            CHANGED_AFTER_FLASH,
        ),
        (
            HubStateReason::RttChannelMissing,
            NO_CHANNEL_STEP,
            READ_ON_CHANNEL,
        ),
        (HubStateReason::RttNotSubscribed, RESUBSCRIBE_STEP, READ_ON),
    ];
    for (reason, step, after_flash) in steps {
        let code = reason.as_str();
        let wrapped = wrapped_steps(|| fix_refusal(code, &json!({})));
        assert_eq!(wrapped, [step, "opi_debug_halt", after_flash], "{code}");
        let noted = fix_refusal(code, &json!({})).noted(PICK_AGAIN).to_json();
        assert!(noted.get("next_step").is_none(), "{noted}");
        assert!(step.chars().count() <= NEXT_STEP_MAX, "{code}: {step}");
    }
    let worker = fix_refusal(WorkerErrorCode::RttChannelMissing.as_str(), &json!({}));
    assert_eq!(worker.to_json()["next_step"], NO_CHANNEL_STEP);
    let tailed = fix_refusal(
        HubStateReason::RttChannelMissing.as_str(),
        &json!({"next_step": "flash.program"}),
    );
    assert_eq!(tailed.to_json()["next_step"], NO_CHANNEL_STEP);
    let other = state_refusal("flash_in_progress", "retry_later", &json!({})).to_json();
    assert_eq!(other["next_step"], step_of("retry_later", json!({})));
}

#[test]
fn a_busy_or_releasing_probe_names_its_own_step_through_the_wrappers_unless_noted() {
    // Both codes a hub sends each reason with, and what its step must say
    let busy: &[&str] = &[
        "closes the other program",
        "access",
        "opi doctor",
        "same tool again",
    ];
    let releasing: &[&str] = &["still stopping", "same tool again", "in a few seconds"];
    // Neither says to call the tool again after it ran or flashed the target
    let setup = [
        format!("{FIX_SETUP}, then opi_debug_halt"),
        format!("the image was written: {FIX_SETUP}, then opi_rtt_read"),
    ];
    let read_on = ["opi_debug_halt".to_owned(), READ_ON.to_owned()];
    let cases = [
        (ErrorCode::TransportLoss, "busy_device", "fix_setup", busy),
        (ErrorCode::DetectionFailed, "busy_device", "fix_setup", busy),
        (
            ErrorCode::InvalidState,
            "probe_releasing",
            "retry_later",
            releasing,
        ),
        (
            ErrorCode::DetectionFailed,
            "probe_releasing",
            "retry_later",
            releasing,
        ),
    ];
    for (error, code, action, words) in cases {
        let wrapped = if action == "fix_setup" {
            &setup
        } else {
            &read_on
        };
        let refused = || coded_refusal(error, code, action, &json!({}));
        let [plain, after_match, after_flash] = wrapped_steps(refused);
        assert_eq!([after_match, after_flash], *wrapped, "{code}");
        let step = plain.as_str().unwrap();
        for word in words {
            assert!(step.contains(word), "{code}: {step}");
        }
        assert_eq!(refused().to_json()["action"], action, "{code}");
        let noted = refused().noted(PICK_AGAIN).to_json();
        assert!(noted.get("next_step").is_none(), "{noted}");
        assert!(step.chars().count() <= NEXT_STEP_MAX, "{code}: {step}");
    }
}

#[test]
fn a_marked_refusal_on_a_core_not_halted_names_debug_halt_unless_noted() {
    let code = WorkerErrorCode::CoreNotHalted.as_str();
    let unmarked = fix_refusal(code, &json!({}));
    let marked = fix_refusal(code, &json!({})).halt_first();
    let json = marked.to_json();
    assert_eq!(json["next_step"], HALT_FIRST_STEP, "{json}");
    assert_eq!(json["action"], "fix_request", "{json}");
    assert_eq!(marked.uncertain(), unmarked.uncertain());
    let data_code = marked.hub_data().and_then(|data| data.code.as_deref());
    assert_eq!(data_code, Some(code));
    let noted = fix_refusal(code, &json!({}))
        .halt_first()
        .noted(PICK_AGAIN)
        .to_json();
    assert!(noted.get("next_step").is_none(), "{noted}");
    assert!(HALT_FIRST_STEP.chars().count() <= NEXT_STEP_MAX);
    assert!(
        HALT_FIRST_STEP.contains("opi_debug_halt halts it"),
        "{HALT_FIRST_STEP}"
    );
    assert!(
        HALT_FIRST_STEP.contains("call this tool again"),
        "{HALT_FIRST_STEP}"
    );
}

#[test]
fn a_core_not_halted_refusal_keeps_its_step_unless_marked() {
    let code = WorkerErrorCode::CoreNotHalted.as_str();
    let fix = step_of("fix_request", json!({}));
    // A halt that timed out is not marked
    let wrapped = wrapped_steps(|| fix_refusal(code, &json!({})));
    assert_eq!(
        wrapped,
        [fix.as_str(), "opi_debug_halt", CHANGED_AFTER_FLASH]
    );
    let stop = step_of("stop", json!({}));
    let detection = || coded_refusal(ErrorCode::DetectionFailed, code, "stop", &json!({}));
    assert_eq!(detection().to_json()["next_step"], stop);
    assert_eq!(detection().halt_first().to_json()["next_step"], stop);
    let busy = step_of("retry_later", json!({}));
    let other = state_refusal("flash_in_progress", "retry_later", &json!({})).halt_first();
    assert_eq!(other.to_json()["next_step"], busy);
}

#[test]
fn a_failure_after_the_match_keeps_the_text_and_says_when_the_core_was_halted() {
    let mut found = Map::new();
    found.insert("found".to_owned(), json!(true));
    found.insert("text".to_owned(), json!("tick 3\n"));
    let timed_out = || Failure::TimedOut {
        timeout_ms: 500,
        floor_ms: 1000,
    };
    let halted = timed_out().after_match(found.clone(), Some(12)).to_json();
    assert_eq!(halted["found"], true, "{halted}");
    assert_eq!(halted["text"], "tick 3\n", "{halted}");
    assert_eq!(halted["timeout_ms"], 500, "{halted}");
    assert_eq!(halted["halt_ms"], 12, "{halted}");
    assert!(
        halted["message"]
            .as_str()
            .unwrap()
            .ends_with(HALTED_AFTER_MATCH),
        "{halted}"
    );
    assert_eq!(halted["next_step"], "opi_debug_stop_reason says why");
    // Halt itself failed, so the call did not halt the core
    let not_halted = timed_out().after_match(found, None).to_json();
    assert_eq!(not_halted["found"], true, "{not_halted}");
    assert!(not_halted.get("halt_ms").is_none(), "{not_halted}");
    assert_eq!(not_halted["message"], timed_out().to_json()["message"]);
}

#[test]
fn a_failure_after_the_match_goes_on_by_what_the_halt_did() {
    const HALT: &str = "opi_debug_halt";
    const HALTED: &str = "opi_debug_stop_reason says why";
    let by_action = |action: &str| state_refusal("made_up", action, &json!({}));
    let first = |action: &str, then: &str| format!("{}, then {then}", step_of(action, json!({})));
    let check = |failure: &dyn Fn() -> Failure, halt_ms: Option<u64>, step: &str| {
        let matched = failure().after_match(found(), halt_ms).to_json();
        assert_eq!(matched["next_step"], step, "{matched}");
        let flashed = failure()
            .after_match(found(), halt_ms)
            .after_flash(json!({"outcome": "verified"}))
            .to_json();
        let written = format!("the image was written: {step}");
        assert_eq!(flashed["next_step"], written, "{flashed}");
    };
    for action in ["retry", "retry_later", "fix_request"] {
        check(&|| by_action(action), None, HALT);
        check(&|| by_action(action), Some(12), HALTED);
    }
    for action in ["acquire_control", "replug_probe", "fix_setup"] {
        check(&|| by_action(action), None, &first(action, HALT));
        check(&|| by_action(action), Some(12), &first(action, HALTED));
    }
    // Without a session_id the tool would flash or run again
    check(
        &|| by_action("reattach"),
        None,
        "opi_session_attach, then opi_debug_halt",
    );
    // The halt may have reached the core
    check(&|| by_action("check_target"), None, "opi_debug_stop_reason");
    let no_hub = || Failure::NoHub {
        endpoint: "wss://127.0.0.1:1".to_owned(),
        error: "refused".to_owned(),
    };
    let start = "a person starts opi-hub with `opi hub start` on the hub's machine, then \
                 opi_session_attach, then opi_debug_halt";
    check(&no_hub, None, start);
}

#[test]
fn a_block_search_cut_names_control_block_within_the_step_bound() {
    let summary = block_search_cut(10_000);
    assert!(
        summary
            .starts_with("10000 ms passed before the run: nothing was run, the target is halted;"),
        "{summary}"
    );
    assert!(
        summary.contains("search of RAM for the RTT block"),
        "{summary}"
    );
    assert!(!summary.contains("opi_debug_run"), "{summary}");
    assert!(BLOCK_SEARCH.contains("control_block"));
    assert!(BLOCK_SEARCH.contains("_SEGGER_RTT"));
    assert!(
        BLOCK_SEARCH.len() <= NEXT_STEP_MAX,
        "{}",
        BLOCK_SEARCH.len()
    );
}

#[test]
fn the_core_state_follows_a_message_without_its_full_stop() {
    for message in ["no free breakpoint", "no free breakpoint."] {
        let refused = Failure::Client(ClientError::Hub {
            code: ErrorCode::InvalidState,
            message: message.to_owned(),
            data: None,
            raw_data: None,
        });
        let json = refused.with_core("target halted".to_owned()).to_json();
        assert_eq!(json["message"], "no free breakpoint; target halted");
    }
}

#[test]
fn a_refusal_with_a_lost_change_after_it_asks_for_a_read_first() {
    for (action, expected) in [
        ("retry", "check_target"),
        ("retry_later", "check_target"),
        ("fix_request", "check_target"),
        ("acquire_control", "acquire_control"),
    ] {
        let refused = || state_refusal("made_up", action, &json!({}));
        assert!(!refused().uncertain(), "{action}");
        let failure = refused().effect_unknown();
        assert!(failure.uncertain(), "{action}");
        let json = failure.to_json();
        assert_eq!(json["action"], expected, "{json}");
        assert_eq!(json["target_state_uncertain"], true, "{json}");
        assert_eq!(json["message"], refused().to_json()["message"], "{json}");
        assert_eq!(json["next_step"], step_of(expected, json!({})), "{json}");
    }
}

#[test]
fn a_gone_session_with_a_lost_change_keeps_its_own_step() {
    for (code, step) in [
        ("unknown_session", PICK_STEP),
        ("session_detached", REATTACH),
    ] {
        let json = state_refusal(code, "fix_request", &json!({}))
            .effect_unknown()
            .to_json();
        assert_eq!(json["action"], "fix_request", "{json}");
        assert_eq!(json["next_step"], step, "{json}");
        assert_eq!(json["target_state_uncertain"], true, "{json}");
    }
}

#[test]
fn a_failure_after_the_call_ran_the_target_never_says_to_call_again() {
    for (reason, action, expected) in [
        ("made_up", "retry", "check_target"),
        ("made_up", "retry_later", "check_target"),
        ("rtt_channel_missing", "fix_request", "check_target"),
        ("rtt_not_subscribed", "retry", "check_target"),
        ("made_up", "acquire_control", "acquire_control"),
    ] {
        let refused = || state_refusal(reason, action, &json!({}));
        let json = refused().after_run().to_json();
        assert_eq!(json["action"], expected, "{json}");
        assert_eq!(json["target_state_uncertain"], false, "{json}");
        assert_eq!(json["message"], refused().to_json()["message"], "{json}");
        assert_eq!(json["next_step"], step_of(expected, json!({})), "{json}");
    }
    assert!(Failure::Lost.after_run().uncertain());
}

/// Next step of a failure once the call ran the target, never the call
/// again
fn step_after_run(failure: Failure) -> String {
    let json = failure
        .with_core("this call ran the target".to_owned())
        .after_run()
        .to_json();
    let step = json["next_step"].as_str().unwrap_or_default().to_owned();
    for again in ["call again", "same tool again", "without session_id"] {
        assert!(!json.to_string().contains(again), "{again}: {json}");
    }
    assert!(step.contains("opi_debug_stop_reason"), "{json}");
    step
}

#[test]
fn a_lost_session_or_hub_after_the_call_ran_the_target_is_attached_first() {
    for reason in ["unknown_session", "session_detached"] {
        let json = state_refusal(reason, "fix_request", &json!({}))
            .after_run()
            .to_json();
        assert_eq!(json["action"], "fix_request", "{json}");
        let step = format!("{ATTACH}, then opi_debug_stop_reason");
        assert_eq!(json["next_step"], step, "{json}");
    }
    let no_hub = Failure::NoHub {
        endpoint: "wss://127.0.0.1:1".to_owned(),
        error: "refused".to_owned(),
    };
    for (failure, first) in [
        (state_refusal("made_up", "reattach", &json!({})), ATTACH),
        (Failure::Stopped(ClientError::Closed), ATTACH),
        (no_hub, START_AND_ATTACH),
    ] {
        let step = step_after_run(failure);
        assert_eq!(step, format!("{first}, then opi_debug_stop_reason"));
    }
}

#[test]
fn a_held_session_lost_after_the_call_ran_the_target_has_a_step_and_no_note() {
    let attach = format!("{ATTACH}, then opi_debug_stop_reason");
    let taken = || {
        coded_refusal(
            ErrorCode::NoController,
            "made_up",
            "acquire_control",
            &json!({}),
        )
    };
    for (failure, step) in [
        (
            state_refusal("unknown_session", "fix_request", &json!({})),
            attach.as_str(),
        ),
        (
            state_refusal("session_detached", "fix_request", &json!({})),
            attach.as_str(),
        ),
        (taken(), ACQUIRE_CONTROL),
    ] {
        let json = failure
            .noted(PICK_AGAIN)
            .with_core("this call ran the target".to_owned())
            .after_run()
            .to_json();
        assert!(json.get("note").is_none(), "{json}");
        assert_eq!(json["next_step"], step, "{json}");
    }
    let json = taken().after_a_drop().after_run().to_json();
    assert_eq!(json["note"], HELD_BEFORE_A_DROP, "{json}");
    assert_eq!(json["next_step"], ACQUIRE_CONTROL, "{json}");
}

#[test]
fn a_cut_block_search_after_the_call_ran_the_target_reads_on_with_the_block() {
    let step = step_after_run(searching());
    let state_read = step.find("opi_debug_stop_reason");
    assert!(state_read < step.find("opi_rtt_read"), "{step}");
    assert!(step.contains("control_block"), "{step}");
}

#[test]
fn a_tool_read_only_mode_hides_is_a_setup_step_for_a_person() {
    let failure = Failure::ReadOnly("opi_memory_write");
    let json = failure.to_json();
    assert_eq!(
        json["message"],
        "opi_memory_write is not run: this server runs read-only (--read-only)"
    );
    assert_eq!(view_of(&failure), json!([null, "fix_setup", false, null]));
    assert_eq!(json["next_step"], FIX_SETUP);
    assert!(json.get("note").is_none(), "{json}");
}

/// Error golden beside the tools golden
const ERRORS_GOLDEN: &str = "tests/golden/errors.json";

/// View arms of the error golden
const VIEW_ARMS: usize = 36;

/// Most time the one-shot stub hub may take
const STUB_BOUND: Duration = Duration::from_secs(5);

/// Members recorded by value, the rest by type
const BY_VALUE: [&str; 5] = [
    "code",
    "reason",
    "action",
    "target_state_uncertain",
    "origin",
];

/// Golden entry of the view arm the failure takes
fn entry(failure: &Failure) -> &'static str {
    match failure {
        Failure::Client(ClientError::Hub { data, .. }) => {
            let data = data.as_deref();
            let action = data.and_then(|data| data.action.as_ref());
            let flag = data.and_then(|data| data.target_state_uncertain);
            match (action, flag) {
                (Some(Lenient::Known(_)), Some(_)) => "client.hub.known",
                (Some(Lenient::Unknown(_)), Some(_)) => "client.hub.unknown_action",
                (None, _) | (_, None) => "client.hub.no_view",
            }
        }
        Failure::Client(ClientError::HubStopped(_)) => "client.hub_stopped",
        Failure::Client(error @ ClientError::Transport(_))
            if error.unreadable_result().is_some() =>
        {
            "client.transport.unreadable"
        }
        Failure::Client(ClientError::Transport(_)) => "client.transport",
        Failure::Client(ClientError::Closed) => "client.closed",
        Failure::Client(ClientError::Timeout) => "client.timeout",
        Failure::Client(ClientError::Incompatible { .. }) => "client.incompatible",
        Failure::Client(ClientError::Access(
            AccessError::Unreadable { .. }
            | AccessError::Unsafe { .. }
            | AccessError::NamedUnsafe { .. }
            | AccessError::OtherOwner { .. }
            | AccessError::NotTheHub { .. }
            | AccessError::NoSecureConnection { .. }
            | AccessError::NamedRefused { .. }
            | AccessError::SavedPinMismatch { .. }
            | AccessError::TrustMismatch { .. }
            | AccessError::PinStore { .. }
            | AccessError::CertUnusable { .. },
        )) => "client.access.fix_setup",
        Failure::Client(ClientError::Access(AccessError::Refused { .. })) => {
            "client.access.retry_later"
        }
        Failure::Lost => "lost",
        Failure::ReadLost => "read_lost",
        Failure::Stopped(_) => "stopped",
        Failure::Connect { .. } => "connect",
        Failure::NoHub { .. } => "no_hub",
        Failure::Argument { .. } => "argument",
        Failure::TimedOut { .. } => "timed_out",
        Failure::Searching { .. } => "searching",
        Failure::WithCore(..) => "with_core",
        Failure::EffectUnknown(_) => "effect_unknown",
        Failure::AfterRun(_) => "after_run",
        Failure::Flash {
            unknown_outcome: None,
            ..
        } => "flash.readback",
        Failure::Flash {
            unknown_outcome: Some(_),
            ..
        } => "flash.unknown_outcome",
        Failure::AfterADrop(_) => "after_a_drop",
        Failure::Choice { .. } => "choice",
        Failure::Noted(..) => "noted",
        Failure::HaltFirst(failure) | Failure::NeedsLoad(failure) => entry(failure),
        Failure::AfterFlash { .. } => "after_flash",
        Failure::AfterMatch { .. } => "after_match",
        Failure::CheckFailed { .. } => "check_failed",
        Failure::Receipt(_) => "receipt",
        Failure::ReadOnly(_) => "read_only",
        Failure::Busy(_) => "busy",
        Failure::OutcomeUncertain(_) => "outcome_uncertain",
        Failure::Unsent(_) => "unsent",
        Failure::Reflashed => "reflashed",
    }
}

/// Sample failure of each view arm as entry, case in words, failure
async fn samples() -> Vec<(&'static str, &'static str, Failure)> {
    let mut samples = client_samples().await;
    samples.extend(own_samples());
    samples.extend(connect_samples());
    samples
}

/// Samples of the two arms a failed connect to the Hub ends in
fn connect_samples() -> Vec<(&'static str, &'static str, Failure)> {
    let endpoint = || "wss://127.0.0.1:1".to_owned();
    let error = || "refused".to_owned();
    vec![
        (
            "connect",
            "cannot connect to the Hub",
            Failure::Connect {
                endpoint: endpoint(),
                error: error(),
            },
        ),
        (
            "no_hub",
            "no Hub running",
            Failure::NoHub {
                endpoint: endpoint(),
                error: error(),
            },
        ),
    ]
}

/// opi-hub refusal with a known action and the flag
fn known() -> Failure {
    state_refusal(
        "no_controller",
        "acquire_control",
        &json!({"origin": "hub", "detail": "held"}),
    )
}

/// Text members of a match as the text run writes them
fn matched() -> Map<String, Value> {
    let mut members = found();
    for (name, value) in [
        ("text", json!("ready")),
        ("skipped", json!(0)),
        ("next", json!(12)),
        ("lost", json!(0)),
        ("epoch", json!(1)),
        ("attached", json!(true)),
    ] {
        members.insert(name.to_owned(), value);
    }
    members
}

/// Samples of the client error arms
async fn client_samples() -> Vec<(&'static str, &'static str, Failure)> {
    let stop = HubStopCause {
        forced: false,
        caller: StopCaller::Signal,
        authority: StopAuthority::None,
    };
    vec![
        (
            "client.hub.known",
            "Hub refusal with a known action and the flag",
            known(),
        ),
        (
            "client.hub.unknown_action",
            "Hub refusal with an action word this server does not know",
            refusal(
                ErrorCode::InvalidState,
                Some(json!({"action": "made_up", "target_state_uncertain": false})),
            ),
        ),
        (
            "client.hub.no_view",
            "Hub refusal with no error data",
            refusal(ErrorCode::InvalidState, None),
        ),
        (
            "client.hub_stopped",
            "Hub stopped during a read",
            Failure::Client(ClientError::HubStopped(stop)),
        ),
        (
            "client.transport.unreadable",
            "Hub reply that does not read",
            Failure::Client(unreadable_transport().await),
        ),
        (
            "client.transport",
            "socket failure",
            Failure::Client(ClientError::Transport(Arc::new(std::io::Error::other(
                "reset",
            )))),
        ),
        (
            "client.closed",
            "connection closed",
            Failure::Client(ClientError::Closed),
        ),
        (
            "client.timeout",
            "no Hub answer in time",
            Failure::Client(ClientError::Timeout),
        ),
        (
            "client.incompatible",
            "Hub rejects this client API version",
            Failure::Client(ClientError::Incompatible {
                api_version: "9.0.0".to_owned(),
                min_client_api_version: "9.0.0".to_owned(),
            }),
        ),
        (
            "client.access.fix_setup",
            "Hub key file not safe to use",
            Failure::Client(ClientError::Access(access_refusals()[1].0.clone())),
        ),
        (
            "client.access.retry_later",
            "Hub did not accept the key",
            Failure::Client(ClientError::Access(access_refusals()[2].0.clone())),
        ),
    ]
}

/// Receipt for the sample board of probe p and target t
fn sample_receipt() -> Value {
    json!({"target": "t", "checks": ["regions_overlap"], "probe": "p"})
}

/// Read cut at its end
fn timed_out() -> Failure {
    Failure::TimedOut {
        timeout_ms: 10,
        floor_ms: 10,
    }
}

/// RTT read cut while opi-hub searched RAM for the block
fn searching() -> Failure {
    Failure::Searching {
        timeout_ms: 10,
        floor_ms: 10,
    }
}

/// More than one session to pick from
fn choice() -> Failure {
    Failure::Choice {
        argument: "session_id",
        message: "more than one session".to_owned(),
        candidates: vec![json!({"session_id": "sess-1"})],
    }
}

/// Samples of the server's own failure arms and the wrappers
fn own_samples() -> Vec<(&'static str, &'static str, Failure)> {
    let flash = |unknown_outcome: Option<&str>| Failure::Flash {
        unknown_outcome: unknown_outcome.map(str::to_owned),
        result: json!({"outcome": "verify_failed"}),
    };
    let receipt = sample_receipt();
    vec![
        ("lost", "connection lost during a change", Failure::Lost),
        (
            "read_lost",
            "connection lost during a read",
            Failure::ReadLost,
        ),
        (
            "stopped",
            "Hub stop cut a change",
            Failure::Stopped(ClientError::Closed),
        ),
        (
            "argument",
            "bad argument",
            Failure::argument("data", "not hex"),
        ),
        ("timed_out", "read timed out", timed_out()),
        ("searching", "RTT read cut in the RAM search", searching()),
        (
            "with_core",
            "refused breakpoint, core state read after it",
            known().with_core("target halted".to_owned()),
        ),
        (
            "after_run",
            "opi-hub refusal after this call ran the target",
            known().after_run(),
        ),
        (
            "effect_unknown",
            "refused breakpoint, the run after it lost",
            known().effect_unknown(),
        ),
        ("choice", "more than one session to pick from", choice()),
        (
            "receipt",
            "receipt that does not match the session",
            Failure::Receipt("probe is not this session's probe".to_owned()),
        ),
        (
            "read_only",
            "tool hidden by read-only mode",
            Failure::ReadOnly("opi_memory_write"),
        ),
        (
            "busy",
            "another changing call runs on the session",
            Failure::Busy("opi_flash_program"),
        ),
        (
            "outcome_uncertain",
            "a change on the session ended with its outcome unknown",
            Failure::OutcomeUncertain("opi_flash_program"),
        ),
        (
            "unsent",
            "the link dropped before the whole image reached opi-hub",
            Failure::Unsent(Box::new(Failure::Lost)),
        ),
        ("reflashed", "a walk after a flash", Failure::Reflashed),
        ("flash.readback", "flash readback differs", flash(None)),
        (
            "flash.unknown_outcome",
            "flash outcome word not known",
            flash(Some("bogus")),
        ),
        (
            "after_a_drop",
            "refusal on a session held before a drop",
            known().after_a_drop(),
        ),
        (
            "noted",
            "refusal with a note",
            known().noted(HELD_BEFORE_A_DROP),
        ),
        (
            "after_flash",
            "refusal after the flash of opi_flash_and_run",
            known().after_flash(json!({"outcome": "verified"})),
        ),
        (
            "after_match",
            "refusal after the text was seen, halt answered",
            known().after_match(matched(), Some(10)),
        ),
        (
            "check_failed",
            "failed target check with a receipt and a probe clash",
            check_failed(Some(receipt), Some(vec!["p".to_owned()])),
        ),
    ]
}

/// Golden entry of a failure, category by value, the rest by type
fn recorded(case: &str, failure: &Failure) -> Value {
    let mut entry = serde_json::Map::new();
    entry.insert("case".to_owned(), json!(case));
    if let Value::Object(members) = failure.to_json() {
        for (name, value) in members {
            let kept = if BY_VALUE.contains(&name.as_str()) {
                value
            } else {
                json!(type_name(&value))
            };
            entry.insert(name, kept);
        }
    }
    Value::Object(entry)
}

/// Client error of a hub whose negotiate result does not read
async fn unreadable_transport() -> ClientError {
    let (listener, endpoint) = stub_listener().await;
    let Endpoint::Url { url, run_dir } = endpoint else {
        unreachable!("a stub listener is reached at its URL");
    };
    let stub = tokio::spawn(async move {
        let socket = listener.accept().await.unwrap();
        // Each request gets an empty result
        serve(socket, |_| Some(json!({}))).await;
    });
    let connected = tokio::time::timeout(
        STUB_BOUND,
        opi_client::connect_pinned(&url, &run_dir, opi_client::Options::default()),
    )
    .await;
    stub.abort();
    let Ok(Err(error)) = connected else {
        panic!("the stub Hub did not fail the connect in {STUB_BOUND:?}");
    };
    assert!(error.unreadable_result().is_some(), "{error}");
    error
}

#[tokio::test]
async fn each_error_view_arm_has_its_golden_entry() {
    let mut entries = serde_json::Map::new();
    for (key, case, failure) in samples().await {
        assert_eq!(entry(&failure), key, "{failure:?}");
        let kept = entries.insert(key.to_owned(), recorded(case, &failure));
        assert!(kept.is_none(), "{key} sampled twice");
    }
    assert_eq!(entries.len(), VIEW_ARMS);
    let text = serde_json::to_string_pretty(&Value::Object(entries)).unwrap();
    golden(ERRORS_GOLDEN, &format!("{text}\n"));
}
