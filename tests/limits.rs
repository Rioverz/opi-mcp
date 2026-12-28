//! Edges of no opi-hub, feed overflow and stdin end

mod common;

use std::time::{Duration, Instant};

use common::{
    ANSWER_BOUND, Frames, Mcp, PROBE, RAM, TARGET, TOOLS, UNKNOWN, count, dead_url, flash_events,
    hub, polled_arguments, silent_url, stalled_url, url,
};
use opi_hub::HubServerTask;
use opi_protocol::{CONNECT_BOUND, HubBounds, Method};
use serde_json::{Value, json};

/// Server feed size
const KEPT: usize = 1_000;
/// Writes for 1200 operation events, issued and result each
const WRITES: usize = 600;
/// Wait of the connect tests, under the 1 s read floor
const TIMEOUT_MS: u64 = 100;
/// Slack over the connect step for the MCP round trip and a slow start
const MARGIN: Duration = Duration::from_secs(2);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_no_hub_a_tool_names_the_url_and_the_server_keeps_serving_until_stdin_ends() {
    let url = dead_url();
    let mut mcp = Mcp::at(&url);
    mcp.initialize().await;
    let result = mcp.call("opi_probe_list", json!({})).await;
    assert!(result.is_error(), "{}", result.0);
    assert!(result.text().contains(&url), "{}", result.text());
    // Still serving
    assert_eq!(mcp.tools().await.len(), TOOLS.len());
    let again = mcp.call("opi_hub_status", json!({})).await;
    assert!(again.is_error(), "{}", again.0);
    let status = mcp.close().await;
    assert_eq!(status.code(), Some(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_stdin_with_a_session_held_ends_the_server_with_exit_0() {
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    mcp.ok(
        "opi_session_attach",
        json!({"probe": PROBE, "target": TARGET, "transport": "jtag"}),
    )
    .await;
    let status = mcp.close().await;
    assert_eq!(status.code(), Some(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_stdin_before_the_handshake_ends_the_server_with_exit_1() {
    let mcp = Mcp::at(&dead_url());
    let status = mcp.close().await;
    assert_eq!(status.code(), Some(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_feed_keeps_the_newest_thousand_events_counts_the_rest_and_still_sees_a_flash() {
    let hub = hub(&["success"]).await;
    let dir = tempfile::tempdir().unwrap();
    let mut mcp = Mcp::reading(&url(&hub), &[dir.path()]);
    mcp.initialize().await;
    let attached = mcp
        .ok(
            "opi_session_attach",
            json!({"probe": PROBE, "target": TARGET, "transport": "jtag"}),
        )
        .await;
    let session = attached["status"]["session_id"].clone();
    let mut written = Value::Null;
    for _ in 0..WRITES {
        written = mcp
            .ok(
                "opi_memory_write",
                json!({"session_id": session, "address": RAM, "data": "a1b2c3d4"}),
            )
            .await;
    }
    let last_result = |event: &Value| {
        event["params"]["phase"] == "result"
            && event["params"]["operation"]["operation_id"] == written["operation_id"]
    };

    let first = mcp.ok("opi_events_read", json!({"limit": 1})).await;
    let mut events = first["events"].as_array().unwrap().clone();
    assert_eq!(events.len(), 1, "{first}");
    let feed = mcp.ok("opi_events_read", json!({})).await;
    events.extend(feed["events"].as_array().unwrap().iter().cloned());
    // A late result event may land between the two reads
    let rest = events.len() - 1;
    assert!(
        (KEPT - 1..=KEPT).contains(&rest),
        "rest {rest}, lost {}",
        feed["lost"]
    );
    // Newest kept, attach events gone, only writes left
    for event in &events {
        assert_eq!(
            event["params"]["operation"]["kind"], "debug.write_memory",
            "{event}"
        );
    }
    // Read events landing after last reply
    let (later, later_lost) = if events.iter().any(last_result) {
        (Vec::new(), 0)
    } else {
        mcp.events_until(last_result).await
    };
    assert!(
        events.iter().chain(&later).any(last_result),
        "last write result not seen; lost {later_lost}, {later:?}"
    );
    // Last event seq counts all events sent (opi-hub starts at 1)
    let sent = events
        .iter()
        .chain(&later)
        .filter_map(|event| event["params"]["event_seq"].as_u64())
        .max()
        .unwrap();
    // Each read counts only its own losses
    let lost = first["lost"].as_u64().unwrap()
        + feed["lost"].as_u64().unwrap()
        + later.len() as u64
        + later_lost;
    assert_eq!(
        events.len() as u64 + lost,
        sent,
        "lost {lost}, later {later:?}"
    );

    flash_events(&mut mcp, session.as_str().unwrap(), dir.path()).await;
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_no_hub_events_read_names_the_url_rather_than_an_empty_feed() {
    // Feed needs a connection, read must make one
    let url = dead_url();
    let mut mcp = Mcp::at(&url);
    mcp.initialize().await;
    let result = mcp.call("opi_events_read", json!({})).await;
    assert!(result.is_error(), "{}", result.0);
    assert!(result.text().contains(&url), "{}", result.text());
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_a_hub_that_never_upgrades_each_polled_tool_answers_fix_setup() {
    // Each call connects first, so the client connect cut ends it
    let (_listener, url) = stalled_url();
    let mut mcp = Mcp::at(&url);
    mcp.initialize().await;
    let session = UNKNOWN.to_string();
    for tool in [
        "opi_debug_wait_halt",
        "opi_debug_run_until",
        "opi_debug_run_to",
        "opi_debug_run_to_text",
    ] {
        let arguments = polled_arguments(tool, &session, TIMEOUT_MS);
        let result = mcp.call(tool, arguments).await;
        assert!(result.is_error(), "{tool}: {}", result.0);
        assert_eq!(result.json()["action"], "fix_setup", "{tool}: {}", result.0);
        assert!(
            result.text().contains("cannot connect to opi-hub"),
            "{tool}: {}",
            result.text()
        );
    }
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hub_that_upgrades_and_never_answers_ends_a_halt_wait_in_the_connect_step() {
    // The hub client's own limits: TLS and upgrade, then the first answer
    let answer = HubBounds::FROZEN.call_bound(Method::HubNegotiate).unwrap();
    let connect_step = CONNECT_BOUND + answer.limit;
    let url = silent_url().await;
    let mut mcp = Mcp::at(&url);
    mcp.initialize().await;
    let arguments = polled_arguments("opi_debug_wait_halt", &UNKNOWN.to_string(), TIMEOUT_MS);
    let started = Instant::now();
    let result = mcp.call("opi_debug_wait_halt", arguments).await;
    let elapsed = started.elapsed();
    assert!(elapsed < connect_step + MARGIN, "{elapsed:?}: {}", result.0);
    assert!(result.is_error(), "{}", result.0);
    assert_eq!(result.json()["action"], "fix_setup", "{}", result.0);
    assert!(mcp.close().await.success());
}

// Pings still pass, so only a limit on the calls after the negotiate ends it
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hub_that_goes_quiet_after_the_negotiate_does_not_hold_the_server() {
    let hub = hub(&["success"]).await;
    tokio::join!(
        ends_when_quiet(&hub, &["hub.status", "session.subscribe"]),
        ends_when_quiet(&hub, &["session.subscribe"]),
    );
}

/// A halt wait on a hub that holds its replies to the quiet methods
async fn ends_when_quiet(hub: &HubServerTask, quiet: &[&str]) {
    // Past the wait of a test for its answer
    const QUIET_HUB: Duration = ANSWER_BOUND.saturating_mul(2);
    // Each held call ends by the longest limit of a short call
    let short = HubBounds::FROZEN.call_bound(Method::HubStatus).unwrap();
    let calls = u32::try_from(quiet.len()).unwrap();
    let longest = CONNECT_BOUND + short.limit * calls;
    let frames = Frames::to(hub).await;
    for method in quiet {
        frames.hold(method, "", QUIET_HUB);
    }
    let mut mcp = Mcp::at(&frames.url());
    mcp.initialize().await;
    let arguments = polled_arguments("opi_debug_wait_halt", &UNKNOWN.to_string(), TIMEOUT_MS);
    let started = Instant::now();
    let result = mcp.call("opi_debug_wait_halt", arguments).await;
    let elapsed = started.elapsed();
    for method in quiet {
        assert_eq!(count(&frames.sent(), method), 1, "{quiet:?}");
    }
    assert!(
        elapsed < longest + MARGIN,
        "{quiet:?} {elapsed:?}: {}",
        result.0
    );
    // The subscribe gets a whole short call, no shorter limit of this server
    assert!(elapsed >= short.limit, "{quiet:?} {elapsed:?}");
    assert!(result.is_error(), "{quiet:?}: {}", result.0);
    assert_eq!(result.json()["action"], "fix_setup", "{}", result.0);
    // The shared connection is free again for the next call
    frames.release();
    mcp.ok("opi_hub_status", json!({})).await;
    assert!(mcp.close().await.success());
}

/// Stderr lines of a captured server, once one starts with prefix
async fn stderr_line(mcp: &Mcp, prefix: &str) -> Vec<String> {
    mcp.stderr_until(|lines| lines.iter().any(|line| line.starts_with(prefix)))
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_names_its_read_folders_once_at_start() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let mut mcp = Mcp::capturing_reading(&dead_url(), &[a.path(), b.path()]);
    mcp.initialize().await;
    let prefix = "opi-mcp: opi_flash_program, opi_flash_verify, opi_flash_and_run, opi_elf_symbols, \
                  opi_debug_stop_reason, opi_debug_run_to and opi_debug_stack_trace read files only inside: ";
    let lines = stderr_line(&mcp, prefix).await;
    let expected = format!(
        "{prefix}{}, {}",
        std::fs::canonicalize(a.path()).unwrap().display(),
        std::fs::canonicalize(b.path()).unwrap().display()
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with(prefix))
            .collect::<Vec<_>>(),
        [&expected],
        "{lines:?}"
    );
    assert!(mcp.close().await.success());

    let mut mcp = Mcp::capturing(&dead_url());
    mcp.initialize().await;
    let none = "opi-mcp: no --allow-read folder; opi_flash_program, opi_flash_verify, opi_flash_and_run, \
                opi_elf_symbols, opi_debug_stop_reason, opi_debug_run_to and opi_debug_stack_trace read no file";
    let lines = stderr_line(&mcp, none).await;
    assert_eq!(count(&lines, none), 1, "{lines:?}");
    assert!(mcp.close().await.success());
}

#[test]
fn version_prints_name_and_version_on_stdout_only() {
    let expected = format!("opi-mcp {}\n", env!("CARGO_PKG_VERSION"));
    for flag in ["--version", "-V"] {
        let output = common::exit_of(&[flag]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(0), "{stderr}");
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected, "{flag}");
        assert_eq!(stderr, "", "{flag}");
    }
}

#[test]
fn a_missing_folder_or_a_file_given_to_allow_read_is_a_usage_error() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("gone");
    let file = root.path().join("fw.bin");
    std::fs::write(&file, b"image").unwrap();
    for (folder, problem) in [(&missing, None), (&file, Some("not a folder"))] {
        let output = common::exit_of(&[
            "--hub",
            &dead_url(),
            "--allow-read",
            folder.to_str().unwrap(),
        ]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        let named = format!("opi-mcp: --allow-read {}: ", folder.display());
        assert!(stderr.starts_with(&named), "{stderr}");
        if let Some(problem) = problem {
            assert!(
                stderr.starts_with(&format!("{named}{problem}\n")),
                "{stderr}"
            );
        }
        assert!(stderr.contains("usage: opi-mcp"), "{stderr}");
        assert!(stderr.contains("[--allow-read <folder>]"), "{stderr}");
    }
}
