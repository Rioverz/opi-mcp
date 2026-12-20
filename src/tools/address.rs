//! Address arguments and hex results

use std::borrow::Cow;
use std::fmt;

use opi_protocol::AccessWidth;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::Deserialize;
use serde::de::{self, Deserializer, Unexpected, Visitor};

/// Most hex digits in an address argument
const ADDRESS_DIGITS_MAX: usize = 16;

/// Address argument as integer or 0x hex string
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Address(pub(super) u64);

struct AddressVisitor;

impl Visitor<'_> for AddressVisitor {
    type Value = Address;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        write!(
            formatter,
            "an integer 0 or more, or 0x and 1 to {ADDRESS_DIGITS_MAX} hex digits"
        )
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Address, E> {
        Ok(Address(value))
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<Address, E> {
        let refused = || E::invalid_value(Unexpected::Str(text), &self);
        let digits = text
            .strip_prefix("0x")
            .or_else(|| text.strip_prefix("0X"))
            .ok_or_else(refused)?;
        if digits.is_empty()
            || digits.len() > ADDRESS_DIGITS_MAX
            || !digits.bytes().all(|digit| digit.is_ascii_hexdigit())
        {
            return Err(refused());
        }
        u64::from_str_radix(digits, 16)
            .map(Address)
            .map_err(|_| refused())
    }
}

impl<'de> Deserialize<'de> for Address {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(AddressVisitor)
    }
}

impl JsonSchema for Address {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        "Address".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        let pattern = format!("^0[xX][0-9a-fA-F]{{1,{ADDRESS_DIGITS_MAX}}}$");
        json_schema!({
            "anyOf": [
                {"type": "integer", "minimum": 0},
                {"type": "string", "pattern": pattern},
            ]
        })
    }
}

/// Address or value as 0x hex, 16 digits above 32 bits, else 8
pub(super) fn hex_value(value: u64) -> String {
    match u32::try_from(value) {
        Ok(word) => format!("{word:#010x}"),
        Err(_) => format!("{value:#018x}"),
    }
}

/// Whole little-endian words as 0x hex
pub(super) fn hex_words(data: &[u8], width: AccessWidth) -> Vec<String> {
    let size = match width {
        AccessWidth::Bits8 => 1,
        AccessWidth::Bits16 => 2,
        AccessWidth::Bits32 => 4,
    };
    data.chunks_exact(size)
        .map(|word| {
            let value = word
                .iter()
                .rev()
                .fold(0_u64, |value, byte| value << 8 | u64::from(*byte));
            format!("{value:#0digits$x}", digits = 2 + 2 * size)
        })
        .collect()
}

/// Word width as requested, else 32 when aligned, else 8
pub(super) fn words_width(
    requested: Option<AccessWidth>,
    address: u64,
    length: usize,
) -> AccessWidth {
    requested.unwrap_or(if address.is_multiple_of(4) && length.is_multiple_of(4) {
        AccessWidth::Bits32
    } else {
        AccessWidth::Bits8
    })
}

#[cfg(test)]
mod tests;
