//! Read-only mode: hidden tools refused unsent, the reads still run

mod common;

use common::{
    Mcp, PROBE, READ_TOOLS, READ_WAIT_MS, Relay, TARGET, client, count, dead_url, drained, exit_of,
    held_bench_with, hub, id, rtt_hub, scripted_session, status, unnamed, url, write,
};
use serde_json::{Value, json};

/// Words of the read-only refusal after the tool name
const REFUSED: &str = " is not run: this server runs read-only (--read-only)";
/// Step of every own setup failure
const FIX_SETUP: &str = "a person changes opi-hub's or this server's setup as the message says";
/// Start line of read-only mode
const READ_ONLY_LINE: &str = "opi-mcp: read-only mode: only reading tools are listed and run";

/// Server on url in read-only mode, initialized
async fn read_only(url: &str) -> Mcp {
    let mut mcp = read_only_server(url);
    mcp.initialize().await;
    mcp
}

/// Server on url in read-only mode, not initialized
fn read_only_server(url: &str) -> Mcp {
    Mcp::start(&["--hub", url, "--read-only"], &[])
}

/// Call must be the read-only refusal of its tool, all members checked
async fn assert_refused(mcp: &mut Mcp, tool: &str, arguments: Value) {
    let result = mcp.call(tool, arguments).await;
    assert!(result.is_error(), "{tool}: {}", result.0);
    let failure = result.json();
    assert_eq!(failure["message"], format!("{tool}{REFUSED}"), "{failure}");
    assert_eq!(failure["action"], "fix_setup", "{failure}");
    assert_eq!(failure["target_state_uncertain"], false, "{failure}");
    for member in ["reason", "origin"] {
        assert!(failure[member].is_null(), "{member}: {failure}");
    }
    assert!(failure.get("detail").is_none(), "{failure}");
    assert_eq!(failure["next_step"], FIX_SETUP, "{failure}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_tool_the_default_list_marks_as_changing_is_refused_without_a_connect() {
    let mut default = Mcp::at(&dead_url());
    default.initialize().await;
    let listed = default.tools().await;
    assert!(default.close().await.success());
    let hidden: Vec<&str> = listed
        .iter()
        .filter(|tool| tool["annotations"]["readOnlyHint"] == false)
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(hidden.len(), 15, "{hidden:?}");
    assert_eq!(hidden.len() + READ_TOOLS.len(), listed.len());

    let hub = hub(&["success"]).await;
    let relay = Relay::to(&hub).await;
    let mut mcp = read_only(&relay.url()).await;
    for tool in &hidden {
        assert_refused(&mut mcp, tool, json!({})).await;
    }
    // A name that is no tool stays the protocol error
    let unknown = mcp.call_raw("no_such_tool", json!({})).await;
    assert_eq!(unknown["error"]["code"], -32602, "{unknown}");
    assert_eq!(
        unknown["error"]["message"], "no tool named no_such_tool",
        "{unknown}"
    );
    assert_eq!(relay.accepted(), 0, "a refusal connected to the Hub");
    assert!(mcp.close().await.success());
}

/// Instructions of the handshake and the names of the listed tools
async fn greeting(mut mcp: Mcp) -> (String, Vec<String>) {
    let info = mcp.initialize().await;
    let instructions = info["instructions"].as_str().unwrap_or_default().to_owned();
    let tools = mcp.tools().await;
    let names = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect();
    assert!(mcp.close().await.success());
    (instructions, names)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_instructions_are_short_and_name_only_tools_their_mode_lists() {
    let dead = dead_url();
    let default = greeting(Mcp::at(&dead)).await;
    let reading = greeting(read_only_server(&dead)).await;
    for (text, listed) in [&default, &reading] {
        assert!((1..=2000).contains(&text.chars().count()), "{text}");
        let named: Vec<&str> = text
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .filter(|word| word.starts_with("opi_"))
            .collect();
        assert!(!named.is_empty(), "{text}");
        for tool in named {
            assert!(listed.iter().any(|name| name == tool), "{tool}: {text}");
        }
    }
    assert_ne!(default.0, reading.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_flash_reset_halt_or_attach_is_refused_and_the_target_keeps_its_bytes() {
    let (_hub, frames, mut mcp) = held_bench_with(&["success"], read_only_server).await;
    let before = mcp
        .ok("opi_memory_read", unnamed("opi_memory_read", READ_WAIT_MS))
        .await["data"]
        .clone();
    assert_ne!(before, write()["data"], "the write would not show");

    let changes = [
        ("opi_memory_write", write()),
        ("opi_flash_program", json!({"path": "firmware.bin"})),
        ("opi_debug_reset", json!({})),
        ("opi_debug_halt", json!({})),
        (
            "opi_session_attach",
            json!({"probe": PROBE, "target": TARGET}),
        ),
    ];
    for (tool, arguments) in changes {
        let mark = frames.mark();
        assert_refused(&mut mcp, tool, arguments).await;
        assert_eq!(frames.since(mark), Vec::<String>::new(), "{tool} sent");
    }
    assert_eq!(
        mcp.ok("opi_memory_read", unnamed("opi_memory_read", READ_WAIT_MS))
            .await["data"],
        before
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_run_and_a_read_with_no_session_watches_without_control() {
    let (_hub, frames, mut mcp) = held_bench_with(&["success"], read_only_server).await;
    let probes = mcp.ok("opi_probe_list", json!({})).await;
    assert!(probes.to_string().contains(PROBE), "{probes}");
    mcp.ok("opi_memory_read", unnamed("opi_memory_read", READ_WAIT_MS))
        .await;
    assert_eq!(count(&frames.sent(), "session.attach"), 1);
    let listed = mcp.ok("opi_session_list", json!({})).await;
    let sessions = listed["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1, "{listed}");
    assert!(sessions[0]["controller"].is_null(), "{listed}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rtt_read_reads_a_session_another_client_controls() {
    let hub = rtt_hub(&["rtt"]).await;
    let url = url(&hub);
    let owner = client(&url, "gdb-user").await;
    let held = scripted_session(&owner).await;
    let mut mcp = read_only(&url).await;
    drained(&mut mcp, &id(held.id())).await;
    let held_status = status(&mut mcp, held.id()).await;
    assert_eq!(
        held_status["controller"]["client_id"], "gdb-user",
        "{held_status}"
    );
    assert!(mcp.close().await.success());
    owner.close().await;
}

#[test]
fn read_only_with_accepted_pairs_is_a_usage_error_naming_both() {
    for args in [
        ["--read-only", "--accept-failed-checks", "probe=chip"],
        ["--accept-failed-checks", "probe=chip", "--read-only"],
    ] {
        let output = exit_of(&args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.starts_with("opi-mcp: --read-only refuses --accept-failed-checks"),
            "{stderr}"
        );
        assert!(stderr.contains("usage: opi-mcp"), "{stderr}");
        assert!(output.stdout.is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_only_given_twice_with_read_folders_starts_and_logs_the_mode() {
    let folder = tempfile::tempdir().unwrap();
    let folder_arg = folder.path().to_str().unwrap();
    let dead = dead_url();
    let mut mcp = Mcp::launch(
        &[
            "--hub",
            &dead,
            "--read-only",
            "--allow-read",
            folder_arg,
            "--read-only",
        ],
        &[],
        true,
    );
    mcp.initialize().await;
    assert_eq!(mcp.tools().await.len(), READ_TOOLS.len());
    let lines = mcp
        .stderr_until(|lines| lines.iter().any(|line| line == READ_ONLY_LINE))
        .await;
    assert_eq!(count(&lines, READ_ONLY_LINE), 1, "{lines:?}");
    assert!(
        lines
            .iter()
            .any(|line| line.contains("read files only inside")),
        "{lines:?}"
    );
    assert!(mcp.close().await.success());
}

#[test]
fn without_the_flag_the_mode_line_is_not_logged() {
    // Stdin closed, so the server prints its start lines and exits
    let output = exit_of(&["--hub", &dead_url()]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no --accept-failed-checks pair"),
        "{stderr}"
    );
    assert!(
        !stderr.lines().any(|line| line == READ_ONLY_LINE),
        "{stderr}"
    );
}
