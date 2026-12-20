use opi_protocol::test_support::listed_probe;
use opi_protocol::{ErrorCode, ProbeListResult, RPC_API_VERSION};
use serde_json::json;

use super::*;
use crate::failure::tests::{confirm_data, confirm_refusal, refusal};
use crate::tests::{negotiated, serve, stub_listener};
use crate::tools::tests::{assert_heard, cancelled_wait, session_on, stalled_hub};

const CHIP: &str = "STM32F072RB";
/// Two serial-less probes of one model share this selector
const NO_SERIAL: &str = "0483:3748:-:0";
const CLONE_SERIAL: &str = "CLONE01";
const CLONE: &str = "0483:3748:CLONE01:0";

fn pair(probe: &str, chip: &str) -> Pair {
    Pair {
        probe: probe.to_owned(),
        chip: chip.to_owned(),
    }
}

/// Status of a session on probe `selector` attached as CHIP
fn status(selector: &str, serial: Option<&str>, warning: Option<&str>) -> SessionStatus {
    let mut target = json!({"probe_rs_target": CHIP, "transport": "swd",
        "provenance": "builtin"});
    if let Some(warning) = warning {
        target["identity_warning"] = json!(warning);
    }
    session_on(selector, serial, target)
}

#[test]
fn a_name_matching_two_probes_counts_for_none_and_names_the_clash() {
    let serial_less = [listed_probe(NO_SERIAL, None), listed_probe(NO_SERIAL, None)];
    assert_eq!(
        allows(
            &[pair(NO_SERIAL, CHIP)],
            Some(CHIP),
            Some(NO_SERIAL),
            &serial_less
        ),
        Allows::Clash(vec![NO_SERIAL.to_owned(), NO_SERIAL.to_owned()])
    );
    let clones = [
        listed_probe(CLONE, Some(CLONE_SERIAL)),
        listed_probe(CLONE, Some(CLONE_SERIAL)),
    ];
    for name in [CLONE_SERIAL, CLONE] {
        assert_eq!(
            allows(&[pair(name, CHIP)], Some(CHIP), Some(CLONE), &clones),
            Allows::Clash(vec![CLONE.to_owned(), CLONE.to_owned()]),
            "{name}"
        );
    }
    let (receipt, clash) = offered(
        Allows::Clash(vec![CLONE.to_owned(), CLONE.to_owned()]),
        Some(CHIP),
        Some(vec![UserFileCheck::RegionsOverlap]),
    );
    assert_eq!(receipt, None);
    assert_eq!(clash, Some(vec![CLONE.to_owned(), CLONE.to_owned()]));
}

#[test]
fn the_same_pair_with_one_match_counts() {
    let serial_less = [listed_probe(NO_SERIAL, None)];
    assert_eq!(
        allows(
            &[pair(NO_SERIAL, CHIP)],
            Some(CHIP),
            Some(NO_SERIAL),
            &serial_less
        ),
        Allows::Counts(NO_SERIAL.to_owned())
    );
    let clones = [listed_probe(CLONE, Some(CLONE_SERIAL))];
    for name in [CLONE_SERIAL, CLONE] {
        assert_eq!(
            allows(&[pair(name, CHIP)], Some(CHIP), Some(CLONE), &clones),
            Allows::Counts(CLONE.to_owned()),
            "{name}"
        );
    }
    assert_eq!(
        allows(
            &[pair(CLONE, "STM32H743VI")],
            Some(CHIP),
            Some(CLONE),
            &clones
        ),
        Allows::None
    );
}

#[test]
fn a_pair_that_counts_wins_over_one_that_clashes() {
    let probes = [
        listed_probe(CLONE, Some(CLONE_SERIAL)),
        listed_probe("0483:3748:CLONE01:1", Some(CLONE_SERIAL)),
    ];
    // The serial names both probes, the selector only the session probe
    for pairs in [
        [pair(CLONE_SERIAL, CHIP), pair(CLONE, CHIP)],
        [pair(CLONE, CHIP), pair(CLONE_SERIAL, CHIP)],
    ] {
        assert_eq!(
            allows(&pairs, Some(CHIP), Some(CLONE), &probes),
            Allows::Counts(CLONE.to_owned())
        );
    }
}

/// Checks a refusal with this data offers to accept
fn acceptance(data: Value) -> Option<Vec<UserFileCheck>> {
    opi_client::accept_failed_checks(Some(&serde_json::from_value(data).unwrap()))
}

/// Flagged user file refusal, it with another code, it unflagged
fn refusals() -> (Value, Value, Value) {
    let full = confirm_data(&["regions_overlap"]);
    let mut other_reason = full.clone();
    other_reason["code"] = json!("erase_token_mismatch");
    let mut no_flag = full.clone();
    no_flag
        .as_object_mut()
        .unwrap()
        .remove("target_state_uncertain");
    (full, other_reason, no_flag)
}

#[test]
fn a_check_word_this_server_does_not_know_offers_no_receipt() {
    let checks = acceptance(confirm_data(&["regions_overlap", "newer_check"]));
    assert_eq!(checks, None);
    let (receipt, clash) = offered(Allows::Counts(CLONE.to_owned()), Some(CHIP), checks);
    assert_eq!((receipt, clash), (None, None));

    let checks = acceptance(confirm_data(&["regions_overlap", "sectors_do_not_tile"]));
    let (receipt, clash) = offered(Allows::Counts(CLONE.to_owned()), Some(CHIP), checks);
    assert_eq!(
        receipt,
        Some(
            json!({"target": CHIP, "checks": ["regions_overlap", "sectors_do_not_tile"],
            "probe": CLONE})
        )
    );
    assert_eq!(clash, None);
}

#[test]
fn only_a_flagged_user_file_check_refusal_offers_a_receipt() {
    let (full, other_reason, no_flag) = refusals();
    for (case, data) in [
        ("an empty check list", confirm_data(&[])),
        ("another reason", other_reason),
        ("no flag", no_flag),
    ] {
        let offer = offered(
            Allows::Counts(CLONE.to_owned()),
            Some(CHIP),
            acceptance(data),
        );
        assert_eq!(offer, (None, None), "{case}");
    }
    let (receipt, _) = offered(
        Allows::Counts(CLONE.to_owned()),
        Some(CHIP),
        acceptance(full),
    );
    assert_eq!(
        receipt,
        Some(json!({"target": CHIP, "checks": ["regions_overlap"], "probe": CLONE}))
    );
}

#[test]
fn a_probe_with_no_serial_leaves_serial_out_of_the_board() {
    assert_eq!(
        board(&status(NO_SERIAL, None, None)),
        json!({"probe": NO_SERIAL, "target": CHIP})
    );
    assert_eq!(
        board(&status(
            CLONE,
            Some(CLONE_SERIAL),
            Some("identity_unverified")
        )),
        json!({"probe": CLONE, "serial": CLONE_SERIAL, "target": CHIP,
            "identity_warning": "identity_unverified"})
    );
}

#[test]
fn a_pair_splits_at_its_last_equals_and_needs_both_sides() {
    assert_eq!(Pair::parse("x=y=STM32F072RB"), Ok(pair("x=y", CHIP)));
    for value in ["ab", "=b", "a=", ""] {
        assert!(Pair::parse(value).is_err(), "{value}");
    }
}

#[tokio::test]
async fn a_cancel_ends_the_probe_list_read_of_an_offer() {
    let (hub, _listener) = stalled_hub();
    let allowed = Allowed::new(vec![pair(CLONE, CHIP)]);
    let cancel = CancellationToken::new();
    let status = status(CLONE, Some(CLONE_SERIAL), None);
    let offer = allowed.offer(&hub, &status, None, &cancel);
    let (offered, heard) = cancelled_wait(&cancel, offer).await;
    assert_eq!(offered, (None, None));
    assert_heard(heard);
}

/// Guarded status with no acceptance
fn unguarded(status: SessionStatus) -> Guarded {
    Allowed::new(vec![]).guard_listed(status, None).unwrap()
}

/// A check refusal that offers no receipt and names no clash
fn assert_offers_nothing(failure: &Failure) {
    assert!(
        matches!(
            failure,
            Failure::CheckFailed {
                receipt: None,
                clash: None,
                ..
            }
        ),
        "{failure:?}"
    );
}

#[tokio::test]
async fn a_cancel_reaches_the_offer_of_a_flash_refusal() {
    let (hub, _listener) = stalled_hub();
    let allowed = Allowed::new(vec![pair(CLONE, CHIP)]);
    let cancel = CancellationToken::new();
    let status = status(CLONE, Some(CLONE_SERIAL), None);
    let guarded = unguarded(status);
    let refused = allowed.refused(&hub, &guarded, confirm_refusal(), &cancel);
    let (failure, heard) = cancelled_wait(&cancel, refused).await;
    assert_offers_nothing(&failure);
    assert_heard(heard);
}

#[test]
fn a_status_with_no_target_gives_no_erase_token() {
    let status = session_on(CLONE, Some(CLONE_SERIAL), Value::Null);
    let guarded = unguarded(status);
    let failure = guarded.erase_token().unwrap_err();
    assert!(
        matches!(&failure, Failure::Argument { name, .. } if name == "erase"),
        "{failure:?}"
    );
}

/// Client of a stub opi-hub listing these probes on every connection
async fn listing_hub(probes: Vec<ProbeIdentity>) -> Hub {
    answering_hub(serde_json::to_value(ProbeListResult { probes }).unwrap()).await
}

/// Client of a stub hub answering `probe.list` with this, any connection
async fn answering_hub(listed: Value) -> Hub {
    let (listener, endpoint) = stub_listener().await;
    tokio::spawn(async move {
        loop {
            let Ok(socket) = listener.accept().await else {
                continue;
            };
            let listed = listed.clone();
            tokio::spawn(async move {
                serve(socket, |request| match request["method"].as_str() {
                    Some("hub.negotiate") => Some(negotiated()),
                    Some("hub.status") => Some(json!({"api_version": RPC_API_VERSION,
                        "hub_version": "0.9.0", "pid": 1, "uptime_ms": 1,
                        "endpoint": "wss://127.0.0.1:1", "discovery_path": "endpoint.json",
                        "log_dir": "logs"})),
                    Some("session.subscribe") => Some(json!({"event_seq": 0,
                        "generated_at_ms": 0, "sessions": []})),
                    Some("probe.list") => Some(listed.clone()),
                    _ => None,
                })
                .await;
            });
        }
    });
    Hub::new(endpoint)
}

/// Receipt a flash refusal with this data offers through `refused`
async fn refused_receipt(
    allowed: &Allowed,
    hub: &Hub,
    guarded: &Guarded,
    data: Value,
) -> Option<Value> {
    let failure = refusal(ErrorCode::InvalidState, Some(data));
    match allowed
        .refused(hub, guarded, failure, &CancellationToken::new())
        .await
    {
        Failure::CheckFailed { receipt, .. } => receipt,
        other => panic!("not a check failure: {other:?}"),
    }
}

#[tokio::test]
async fn a_flash_refusal_offers_a_receipt_only_for_a_flagged_user_file_check() {
    let hub = listing_hub(vec![listed_probe(CLONE, Some(CLONE_SERIAL))]).await;
    let allowed = Allowed::new(vec![pair(CLONE, CHIP)]);
    let guarded = allowed
        .guard_listed(status(CLONE, Some(CLONE_SERIAL), None), None)
        .unwrap();
    let (full, other_reason, no_flag) = refusals();
    for (case, data) in [("another reason", other_reason), ("no flag", no_flag)] {
        let receipt = refused_receipt(&allowed, &hub, &guarded, data).await;
        assert_eq!(receipt, None, "{case}");
    }
    let receipt = refused_receipt(&allowed, &hub, &guarded, full).await;
    assert_eq!(
        receipt,
        Some(json!({"target": CHIP, "checks": ["regions_overlap"], "probe": CLONE}))
    );
}

#[tokio::test]
async fn a_failed_probe_list_read_offers_no_receipt() {
    // A probe list this client cannot read
    let hub = answering_hub(json!({"probes": 7})).await;
    let allowed = Allowed::new(vec![pair(CLONE, CHIP)]);
    let status = status(CLONE, Some(CLONE_SERIAL), None);
    let guarded = unguarded(status);
    let failure = allowed
        .refused(&hub, &guarded, confirm_refusal(), &CancellationToken::new())
        .await;
    assert_offers_nothing(&failure);
}

#[tokio::test]
async fn a_receipt_on_a_failed_probe_list_read_is_refused() {
    let hub = answering_hub(json!({"probes": 7})).await;
    let allowed = Allowed::new(vec![pair(CLONE, CHIP)]);
    let receipt = Receipt {
        target: CHIP.to_owned(),
        checks: vec![UserFileCheck::RegionsOverlap],
        probe: CLONE.to_owned(),
    };
    let guarded = allowed
        .guard_on(
            &hub,
            status(CLONE, Some(CLONE_SERIAL), None),
            Some(&receipt),
            &CancellationToken::new(),
            None,
        )
        .await;
    let Err(failure) = guarded else {
        panic!("a receipt went on with no probe list");
    };
    // Its own probe list failure, not a refusal of the receipt
    assert!(!matches!(failure, Failure::Receipt(_)), "{failure:?}");
}
