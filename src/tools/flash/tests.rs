use super::*;
use serde_json::json;

#[test]
fn an_unknown_flash_outcome_is_an_error_naming_it_with_the_hubs_result() {
    let result: FlashResult = serde_json::from_value(json!({
        "operation_id": 7,
        "outcome": "bogus",
        "affected_address": 0x0800_0000_u64,
        "affected_region": null,
    }))
    .unwrap();
    let failure = flash_reply(result).unwrap_err();
    assert!(
        matches!(&failure, Failure::Flash { unknown_outcome: Some(outcome), .. } if outcome == "bogus"),
        "{failure:?}"
    );
    let error = failure.to_json();
    assert!(
        error["message"].as_str().unwrap().contains("bogus"),
        "{error}"
    );
    assert_eq!(error["result"]["outcome"], "bogus", "{error}");
    assert_eq!(error["result"]["operation_id"], 7, "{error}");
    assert_eq!(error["result"]["affected_address"], "0x08000000", "{error}");
}

#[test]
fn an_erase_with_an_unknown_outcome_stops_before_the_program() {
    let result: FlashResult = serde_json::from_value(json!({
        "operation_id": 8,
        "outcome": "bogus",
        "affected_address": null,
        "affected_region": "main",
    }))
    .unwrap();
    let failure = erase_stop(result).expect("an unknown erase outcome stops the flash");
    assert!(
        matches!(&failure, Failure::Flash { unknown_outcome: Some(outcome), .. } if outcome == "bogus"),
        "{failure:?}"
    );
    let erased: FlashResult = serde_json::from_value(json!({
        "operation_id": 9,
        "outcome": "erased",
        "affected_address": null,
        "affected_region": "main",
    }))
    .unwrap();
    assert!(erase_stop(erased).is_none());
    let programmed: FlashResult = serde_json::from_value(json!({
        "operation_id": 10,
        "outcome": "programmed",
        "affected_address": null,
        "affected_region": "main",
    }))
    .unwrap();
    assert!(erase_stop(programmed).is_none());
}

#[test]
fn a_program_result_that_says_erased_is_an_error_naming_it() {
    let result: FlashResult = serde_json::from_value(json!({
        "operation_id": 10,
        "outcome": "erased",
        "affected_address": null,
        "affected_region": null,
    }))
    .unwrap();
    let failure = flash_reply(result).unwrap_err();
    assert!(
        matches!(&failure, Failure::Flash { unknown_outcome: Some(outcome), .. } if outcome == "erased"),
        "{failure:?}"
    );
    let error = failure.to_json();
    assert!(
        error["message"].as_str().unwrap().contains("erased"),
        "{error}"
    );
}
