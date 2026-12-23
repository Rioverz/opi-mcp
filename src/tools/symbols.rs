//! ELF symbol lookup from a local file, never contacts opi-hub

use opi_symbols::{Symbol, Symbols};
use rmcp::model::JsonObject;
use serde_json::{Value, json};

use super::address::{Address, hex_value};
use super::{SymbolsArgs, arguments};
use crate::failure::Failure;
use crate::reads::{FileKind, ReadError, ReadFolders};

/// What to look up, exactly one of name and address
enum Query {
    Name(String),
    Address(u64),
}

/// Symbols with the name, or the symbols that hold the address
pub(super) async fn elf_symbols(
    folders: &ReadFolders,
    arguments_: JsonObject,
) -> Result<Value, Failure> {
    let SymbolsArgs { elf, name, address } = arguments(arguments_)?;
    let query = match (name, address) {
        (Some(name), None) => Query::Name(name),
        (None, Some(Address(address))) => Query::Address(address),
        (Some(_), Some(_)) => {
            return Err(Failure::argument("name", "give name or address, not both"));
        }
        (None, None) => return Err(Failure::argument("name", "give name or address")),
    };
    let symbols = load(folders, elf, "elf").await?;
    let listed: Vec<Value> = match query {
        Query::Name(name) => symbols.by_name(&name).into_iter().map(entry).collect(),
        Query::Address(address) => symbols
            .at(address)
            .into_iter()
            .map(|(symbol, offset)| {
                let mut held = entry(symbol);
                held["offset"] = json!(hex_value(offset));
                held
            })
            .collect(),
    };
    Ok(json!({"symbols": listed}))
}

/// Symbols of an ELF in the read folders, failure names the argument
pub(super) async fn load(
    folders: &ReadFolders,
    path: String,
    argument: &'static str,
) -> Result<Symbols, Failure> {
    let folders = folders.clone();
    // Read and parse stay on one blocking thread
    tokio::task::spawn_blocking(move || {
        let bytes = folders
            .read_blocking(&path, FileKind::SymbolElf)
            .map_err(|error| named(argument, &error, error.name()))?;
        Symbols::parse(&bytes).map_err(|error| named(argument, &error, error.name()))
    })
    .await
    .map_err(|error| {
        let error = ReadError::Stopped(error);
        named(argument, &error, error.name())
    })?
}

/// Path failure with its script name first
pub(super) fn named(argument: &str, error: &dyn std::fmt::Display, name: &str) -> Failure {
    Failure::argument(argument, format!("{name}: {error}"))
}

/// Symbol as JSON with address as 0x hex and size in bytes
fn entry(symbol: &Symbol) -> Value {
    json!({
        "name": symbol.name,
        "address": hex_value(symbol.address),
        "size": symbol.size,
        "kind": symbol.kind.as_str(),
    })
}
