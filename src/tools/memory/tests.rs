use super::*;
use crate::tools::Effect;
use crate::tools::pick::tests::unconnected;

#[test]
fn hex_reads_both_cases_and_writes_lowercase() {
    assert_eq!(bytes("A1b2"), Ok(vec![0xa1, 0xb2]));
    assert_eq!(hex(&[0xa1, 0xb2, 0x00]), "a1b200");
    assert_eq!(bytes(""), Ok(vec![]));
}

#[tokio::test]
async fn an_empty_write_is_refused_on_data_before_any_pick() {
    // A pick would fail on the connect instead
    let hub = unconnected();
    let cancel = CancellationToken::new();
    let pick = Pick::new(&hub, Effect::Change, "opi_memory_write", &cancel);
    let allowed = Allowed::new(Vec::new());
    let arguments = serde_json::json!({"address": "0x20000000", "data": ""});
    let arguments = arguments.as_object().unwrap().clone();
    let refused = memory_write(&hub, &pick, &allowed, arguments, &cancel)
        .await
        .unwrap_err()
        .to_json();
    assert_eq!(refused["argument"], "data", "{refused}");
    assert_eq!(refused["action"], "fix_request", "{refused}");
    assert_eq!(
        refused["message"],
        format!("argument `data`: {NO_BYTES}; nothing was sent to opi-hub"),
        "{refused}"
    );
}

#[test]
fn bad_hex_is_refused() {
    assert!(bytes("zz").is_err());
    assert!(bytes("abc").is_err());
    assert!(bytes("+1").is_err());
    assert!(bytes("é1").is_err());
}
