use super::*;

fn parsed(value: serde_json::Value) -> Result<Address, serde_json::Error> {
    serde_json::from_value(value)
}

#[test]
fn a_value_takes_eight_digits_up_to_32_bits_and_sixteen_above() {
    assert_eq!(hex_value(0), "0x00000000");
    assert_eq!(hex_value(0xffff_ffff), "0xffffffff");
    assert_eq!(hex_value(0x1_0000_0000), "0x0000000100000000");
}

#[test]
fn words_are_little_endian_and_a_partial_word_is_dropped() {
    let data = [0xa1, 0xb2, 0xc3, 0xd4, 0xe5];
    assert_eq!(hex_words(&data, AccessWidth::Bits32), ["0xd4c3b2a1"]);
    assert_eq!(hex_words(&data, AccessWidth::Bits16), ["0xb2a1", "0xd4c3"]);
    assert_eq!(
        hex_words(&data, AccessWidth::Bits8),
        ["0xa1", "0xb2", "0xc3", "0xd4", "0xe5"]
    );
    assert!(hex_words(&data[..3], AccessWidth::Bits32).is_empty());
}

#[test]
fn the_word_width_is_the_request_else_32_when_aligned_else_8() {
    assert_eq!(
        words_width(Some(AccessWidth::Bits16), 0x2000_0001, 3),
        AccessWidth::Bits16
    );
    assert_eq!(words_width(None, 0x2000_0000, 8), AccessWidth::Bits32);
    assert_eq!(words_width(None, 0x2000_0002, 8), AccessWidth::Bits8);
    assert_eq!(words_width(None, 0x2000_0000, 6), AccessWidth::Bits8);
}

#[test]
fn an_address_is_a_number_or_0x_and_up_to_sixteen_hex_digits() {
    let max = format!("0x{}", "f".repeat(ADDRESS_DIGITS_MAX));
    for (value, address) in [
        (serde_json::json!(0), 0),
        (serde_json::json!(u64::MAX), u64::MAX),
        (serde_json::json!("0x20000100"), 0x2000_0100),
        (serde_json::json!("0XaB"), 0xab),
        (serde_json::json!(max), u64::MAX),
        (serde_json::json!(format!("0x{}1", "0".repeat(15))), 1),
    ] {
        assert_eq!(parsed(value.clone()).unwrap(), Address(address), "{value}");
    }
    let too_long = format!("0x{}", "1".repeat(ADDRESS_DIGITS_MAX + 1));
    for value in [
        serde_json::json!("20000100"),
        serde_json::json!("0x"),
        serde_json::json!("0xg1"),
        serde_json::json!("0x+1"),
        serde_json::json!(too_long),
        serde_json::json!(format!("0x{}1", "0".repeat(16))),
        serde_json::json!(-1),
        serde_json::json!(1.5),
        serde_json::json!(null),
    ] {
        let error = parsed(value.clone()).unwrap_err().to_string();
        assert!(
            error.contains("expected an integer 0 or more, or 0x and 1 to 16 hex digits"),
            "{value}: {error}"
        );
    }
}
