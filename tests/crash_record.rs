//! A panic in opi-mcp writes one crash record, stderr only

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use opi_crash::test_support::{files_under, lines_with, user_traces};
use opi_crash::{CrashRecord, diagnostics_dir};
use opi_protocol::{HostOs, HubPaths};

/// Hidden argument that panics right after the hook is installed
const PANIC_AT_START: &str = "--panic-at-start";
/// Exit code of a panic in main
const PANIC_EXIT: i32 = 101;
const WRITTEN: &str = "opi-mcp: crash record written: ";
const NOT_WRITTEN: &str = "opi-mcp: no crash record written: ";
/// Variables the per-user opi-hub folder rule reads
const USER_FOLDER_VARIABLES: [&str; 3] = ["XDG_STATE_HOME", "HOME", "LOCALAPPDATA"];

/// Run opi-mcp panicking, opi-hub variables removed, data folder if given
fn panic_run(data_dir: Option<&Path>, remove: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_opi-mcp"));
    command
        .arg(PANIC_AT_START)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in common::REMOVED.iter().chain(remove) {
        command.env_remove(name);
    }
    if let Some(dir) = data_dir {
        command.env("OPI_HUB_DATA_DIR", dir);
    }
    let child = command.spawn().expect("opi-mcp runs");
    opi_spawn::wait_rerun(child, opi_spawn::RERUN_BOUND).expect("opi-mcp ends in bound")
}

/// Diagnostics folder of a data root, by the hub path rule
fn hub_diagnostics_dir(data: &Path) -> PathBuf {
    // Data root returns before host is read
    let paths = HubPaths::for_user(Some(data), &BTreeMap::new(), HostOs::Linux).unwrap();
    diagnostics_dir(&paths.log_dir)
}

#[test]
fn a_panic_writes_one_record_and_nothing_on_stdout() {
    let data = tempfile::tempdir().unwrap();
    let diagnostics = hub_diagnostics_dir(data.path());
    fs::create_dir_all(&diagnostics).unwrap();
    let output = panic_run(Some(data.path()), &[]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(PANIC_EXIT), "{stderr}");
    assert_eq!(
        output.stdout.len(),
        0,
        "{:?}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        stderr.contains("opi-mcp panic at start"),
        "Rust's own panic text kept:\n{stderr}"
    );

    let records = files_under(&diagnostics).unwrap();
    assert_eq!(records.len(), 1, "{records:?}");
    let record_path = &records[0];
    let name = record_path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let pid = name
        .strip_suffix(".json")
        .and_then(|stem| stem.rsplit_once("-opi-mcp-"))
        .map(|(_, pid)| pid);
    assert!(pid.is_some_and(|pid| pid.parse::<u32>().is_ok()), "{name}");

    let bytes = fs::read(record_path).unwrap();
    let record: CrashRecord = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(record.program, "opi-mcp");
    assert_eq!(record.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(record.message, "opi-mcp panic at start");
    let lib = Path::new("src").join("lib.rs");
    assert_eq!(record.site.map(|site| site.file).as_deref(), lib.to_str());
    let text = String::from_utf8_lossy(&bytes);
    assert_eq!(user_traces(&text), Vec::<String>::new(), "{text}");

    let written = lines_with(&output.stderr, WRITTEN);
    assert_eq!(written.len(), 1, "{stderr}");
    let expected = format!(
        "{WRITTEN}{}; send it with opi diagnostics create",
        record_path.display()
    );
    assert_eq!(written[0], expected);
    assert!(
        lines_with(&output.stderr, NOT_WRITTEN).is_empty(),
        "{stderr}"
    );
}

#[test]
fn no_log_folder_gives_the_no_folder_line_and_no_record() {
    let output = panic_run(None, &USER_FOLDER_VARIABLES);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(PANIC_EXIT), "{stderr}");
    assert_eq!(output.stdout.len(), 0);
    assert_eq!(
        lines_with(&output.stderr, NOT_WRITTEN),
        vec![format!("{NOT_WRITTEN}no crash folder given")],
        "{stderr}"
    );
    assert!(lines_with(&output.stderr, WRITTEN).is_empty(), "{stderr}");
}

#[test]
fn a_missing_diagnostics_folder_gives_one_no_record_line_and_no_folder() {
    let data = tempfile::tempdir().unwrap();
    let output = panic_run(Some(data.path()), &[]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(PANIC_EXIT), "{stderr}");
    assert_eq!(output.stdout.len(), 0);
    assert_eq!(lines_with(&output.stderr, NOT_WRITTEN).len(), 1, "{stderr}");
    assert!(lines_with(&output.stderr, WRITTEN).is_empty(), "{stderr}");
    assert!(!hub_diagnostics_dir(data.path()).exists());
    assert!(files_under(data.path()).unwrap().is_empty());
}
