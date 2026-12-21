//! Golden compare and JSON type names for lib and integration tests

use std::path::{Path, PathBuf};

use serde_json::Value;

const STALE: &str = "is stale: run with OPI_BLESS=1";

/// Golden file path and bytes, None once the bless env var wrote it
fn golden_file(path: &str, actual: &[u8]) -> Option<(PathBuf, Vec<u8>)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
    if std::env::var_os("OPI_BLESS").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).unwrap();
        return None;
    }
    let expected =
        std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    Some((path, expected))
}

/// Compare with golden file, bless env var writes it
pub fn golden(path: &str, actual: &str) {
    let Some((path, expected)) = golden_file(path, actual.as_bytes()) else {
        return;
    };
    let expected = String::from_utf8(expected)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
        .replace("\r\n", "\n");
    assert_eq!(expected, actual, "{} {STALE}", path.display());
}

/// Compare bytes with golden file, bless env var writes it
#[allow(dead_code)] // the lib tests compare text only
pub fn golden_bytes(path: &str, actual: &[u8]) {
    let Some((path, expected)) = golden_file(path, actual) else {
        return;
    };
    assert!(expected == actual, "{} {STALE}", path.display());
}

/// JSON type name of a value
pub fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}
