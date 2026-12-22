//! ELF symbol lookup from a local file with no opi-hub

mod common;

use std::path::Path;

use common::{Mcp, NOTHING_SENT, STB_GLOBAL, STB_LOCAL, STT_FUNC, STT_OBJECT, TEXT, dead_url};
use opi_symbols::test_elf::TestElf;
use serde_json::{Value, json};

/// Thumb function and object at the bench addresses
fn bench() -> TestElf {
    TestElf::new()
        .symbol("f", 0x0800_012d, 424, (STB_GLOBAL << 4) | STT_FUNC, TEXT)
        .symbol(
            "tick_count",
            0x2000_0158,
            4,
            (STB_GLOBAL << 4) | STT_OBJECT,
            TEXT,
        )
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> String {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path.to_str().unwrap().to_owned()
}

/// Server with no hub behind it, reading files only inside folder
async fn mcp(folder: &Path) -> Mcp {
    let mut mcp = Mcp::reading(&dead_url(), &[folder]);
    mcp.initialize().await;
    mcp
}

/// Argument failure of a call
async fn failure(mcp: &mut Mcp, arguments: Value) -> Value {
    let result = mcp.call("opi_elf_symbols", arguments).await;
    assert!(result.is_error(), "{}", result.0);
    result.json()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_name_gives_its_address_size_and_kind() {
    let dir = tempfile::tempdir().unwrap();
    let elf = write(dir.path(), "bench.elf", &bench().bytes());
    let mut mcp = mcp(dir.path()).await;

    let found = mcp
        .ok("opi_elf_symbols", json!({"elf": elf, "name": "tick_count"}))
        .await;
    let expected = json!({"symbols": [
        {"name": "tick_count", "address": "0x20000158", "size": 4, "kind": "object"}
    ]});
    assert_eq!(found, expected);

    let found = mcp
        .ok("opi_elf_symbols", json!({"elf": elf, "name": "f"}))
        .await;
    let expected = json!({"symbols": [
        {"name": "f", "address": "0x0800012c", "size": 424, "kind": "function"}
    ]});
    assert_eq!(found, expected);

    for name in ["nope", "tick", "f "] {
        let found = mcp
            .ok("opi_elf_symbols", json!({"elf": elf, "name": name}))
            .await;
        assert_eq!(found, json!({"symbols": []}), "{name:?}");
    }
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_address_gives_the_symbol_that_holds_it_and_the_offset() {
    let dir = tempfile::tempdir().unwrap();
    let elf = write(dir.path(), "bench.elf", &bench().bytes());
    let mut mcp = mcp(dir.path()).await;

    for (address, offset) in [
        (json!("0x08000274"), "0x00000148"),
        (json!("0x0800012c"), "0x00000000"),
        (json!(0x0800_02d3), "0x000001a7"),
    ] {
        let found = mcp
            .ok("opi_elf_symbols", json!({"elf": elf, "address": address}))
            .await;
        let expected = json!({"symbols": [
            {"name": "f", "address": "0x0800012c", "size": 424, "kind": "function", "offset": offset}
        ]});
        assert_eq!(found, expected, "{address}");
    }

    for address in [
        json!(134_218_452),
        json!("0x0800012b"),
        json!("0x10800012e"),
    ] {
        let found = mcp
            .ok("opi_elf_symbols", json!({"elf": elf, "address": address}))
            .await;
        assert_eq!(found, json!({"symbols": []}), "{address}");
    }
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_name_at_two_addresses_is_listed_by_address() {
    let dir = tempfile::tempdir().unwrap();
    let local = (STB_LOCAL << 4) | STT_OBJECT;
    let elf = TestElf::new()
        .symbol("count", 0x2000_0200, 4, local, TEXT)
        .symbol("count", 0x2000_0100, 2, local, TEXT);
    let elf = write(dir.path(), "two.elf", &elf.bytes());
    let mut mcp = mcp(dir.path()).await;

    let found = mcp
        .ok("opi_elf_symbols", json!({"elf": elf, "name": "count"}))
        .await;
    let expected = json!({"symbols": [
        {"name": "count", "address": "0x20000100", "size": 2, "kind": "object"},
        {"name": "count", "address": "0x20000200", "size": 4, "kind": "object"}
    ]});
    assert_eq!(found, expected);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rebuilt_file_is_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let elf = write(dir.path(), "bench.elf", &bench().bytes());
    let mut mcp = mcp(dir.path()).await;

    let found = mcp
        .ok("opi_elf_symbols", json!({"elf": elf, "name": "tick_count"}))
        .await;
    assert_eq!(found["symbols"][0]["address"], "0x20000158", "{found}");

    let moved = TestElf::new().symbol(
        "tick_count",
        0x2000_0400,
        4,
        (STB_GLOBAL << 4) | STT_OBJECT,
        TEXT,
    );
    write(dir.path(), "bench.elf", &moved.bytes());
    let found = mcp
        .ok("opi_elf_symbols", json!({"elf": elf, "name": "tick_count"}))
        .await;
    assert_eq!(found["symbols"][0]["address"], "0x20000400", "{found}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn name_and_address_together_or_neither_fail_on_name() {
    let dir = tempfile::tempdir().unwrap();
    let elf = write(dir.path(), "bench.elf", &bench().bytes());
    let mut mcp = mcp(dir.path()).await;

    for arguments in [
        json!({"elf": elf, "name": "f", "address": "0x0800012c"}),
        json!({"elf": elf}),
    ] {
        let error = failure(&mut mcp, arguments.clone()).await;
        assert_eq!(error["argument"], "name", "{arguments}: {error}");
    }
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_file_failure_names_elf_with_its_script_name_first() {
    let dir = tempfile::tempdir().unwrap();
    let not_elf = write(dir.path(), "notes.txt", b"tick_count is not an ELF file\n");
    let stripped = write(
        dir.path(),
        "stripped.elf",
        &TestElf::new().without_symtab().bytes(),
    );
    let missing = dir.path().join("missing.elf");
    let missing = missing.to_str().unwrap().to_owned();
    let mut rows = vec![
        (missing, "not_allowed"),
        (not_elf, "not_elf"),
        (stripped, "no_symbol_table"),
    ];
    if let Some(locked) = locked(dir.path()) {
        rows.push((locked, "unreadable_file"));
    }
    let mut mcp = mcp(dir.path()).await;

    for (path, name) in rows {
        let error = failure(&mut mcp, json!({"elf": path, "name": "f"})).await;
        assert_eq!(error["argument"], "elf", "{name}: {error}");
        let message = error["message"].as_str().unwrap();
        let prefix = format!("argument `elf`: {name}: ");
        assert!(message.starts_with(&prefix), "{name}: {message}");
        assert!(
            message.len() > prefix.len() + "; nothing was sent to opi-hub".len(),
            "{message}"
        );
        assert!(
            message.ends_with("; nothing was sent to opi-hub"),
            "{message}"
        );
    }
    assert!(mcp.close().await.success());
}

/// ELF in dir this user cannot read, None as root or off unix
fn locked(dir: &Path) -> Option<String> {
    #[cfg(unix)]
    {
        let path = write(dir, "locked.elf", &bench().bytes());
        opi_crash::test_support::set_mode(Path::new(&path), 0o000).unwrap();
        if std::fs::File::open(&path).is_ok() {
            eprintln!("skipped the locked file row: this user reads a mode 000 file");
            return None;
        }
        Some(path)
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        None
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_outside_the_folders_and_a_missing_one_get_one_not_allowed_text() {
    let inside = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let elf = write(outside.path(), "bench.elf", &bench().bytes());
    let missing = outside.path().join("gone.elf");
    let mut mcp = mcp(inside.path()).await;

    let mut messages = Vec::new();
    for path in [elf.as_str(), missing.to_str().unwrap()] {
        let error = failure(&mut mcp, json!({"elf": path, "name": "f"})).await;
        assert_eq!(error["argument"], "elf", "{error}");
        messages.push(error["message"].as_str().unwrap().to_owned());
    }
    let folder = std::fs::canonicalize(inside.path()).unwrap();
    let expected = format!(
        "argument `elf`: not_allowed: not a file inside the folders this server may read ({}){NOTHING_SENT}",
        folder.display()
    );
    assert_eq!(messages, [expected.clone(), expected]);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_no_allow_read_folder_every_lookup_is_refused_naming_the_flag() {
    let dir = tempfile::tempdir().unwrap();
    let elf = write(dir.path(), "bench.elf", &bench().bytes());
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;

    let error = failure(&mut mcp, json!({"elf": elf, "name": "f"})).await;
    assert_eq!(
        error["message"],
        format!(
            "argument `elf`: not_allowed: not a file inside the folders this server may read \
             (none; start the server with --allow-read <folder>){NOTHING_SENT}"
        ),
        "{error}"
    );
    assert!(mcp.close().await.success());
}
