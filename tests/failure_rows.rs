//! opi-hub error rows through the tools, code to next step

mod common;

use std::path::Path;
use std::time::Duration;

use common::{
    HUB_DEADLINE, HeldFlashHub, Mcp, PROBE, RAM, TARGET, ToolResult, client, hub_with_restarts, id,
    logged_hub, lose_worker_at, pair, raw_image, receipt, tuned_hub, unnamed, unowned_session,
    until_logged, until_run_state, url,
};
use opi_hub::CommandDeadlines;
use opi_protocol::ForceApproval;
use serde_json::{Value, json};

/// Memory deadline between first two stall stop points
const STALL_DEADLINE: Duration = Duration::from_millis(600);
/// Read of 16 stalled chunks
const STALL_READ_BYTES: usize = 16_384;
/// Bytes of one stalled chunk
const CHUNK_BYTES: usize = 1024;
/// Stalled write chunks beyond what the deadline lets land
const STALL_CHUNKS: usize = 6;

/// Steps of the server, word for word
const RETRY_LATER: &str = "call the same tool again in a moment";
const CHECK_TARGET: &str =
    "opi_debug_stop_reason reads the target's state; read it before the next change";
const ACQUIRE_CONTROL: &str = "opi_session_acquire acquires control when no other client holds it; \
     opi_session_list shows who holds it";
const REATTACH: &str = "opi_session_attach, or a call without session_id";
const REPLUG_PROBE: &str = "a person unplugs and replugs the probe, opi_probe_list shows it, then \
     opi_session_attach attaches again";
const FLASH_AGAIN: &str = "; then opi_flash_program again: the flash may be partial";

/// Assert the code, view members and whole next step of a failed call
fn assert_row(
    result: &ToolResult,
    code: i64,
    reason: &str,
    action: &str,
    uncertain: bool,
    step: &str,
) -> Value {
    assert!(result.is_error(), "{}", result.0);
    let error = result.json();
    assert_eq!(error["code"], code, "{error}");
    assert_eq!(error["reason"], reason, "{error}");
    assert_eq!(error["action"], action, "{error}");
    assert_eq!(error["target_state_uncertain"], uncertain, "{error}");
    assert!(error.get("note").is_none(), "{error}");
    assert_eq!(error["next_step"], step, "{error}");
    error
}

/// Raw image flash with the receipt, no session named so the pick runs
fn picked_flash(image: &Path) -> Value {
    let mut call = unnamed("opi_flash_program", 0);
    call["path"] = json!(image);
    call["accept_failed_checks"] = receipt();
    call
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_memory_deadline_gives_retry_later_on_a_read_and_check_target_on_a_write() {
    let deadlines = CommandDeadlines {
        memory: STALL_DEADLINE,
        ..CommandDeadlines::uniform(HUB_DEADLINE)
    };
    let hub = tuned_hub(&["stall-between-chunks"], deadlines, 0).await;
    unowned_session(&url(&hub)).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    // Stopped read changes nothing
    let read = json!({"address": RAM, "length": STALL_READ_BYTES});
    let result = mcp.call("opi_memory_read", read).await;
    assert_row(
        &result,
        -32023,
        "deadline_exceeded",
        "retry_later",
        false,
        RETRY_LATER,
    );
    // Stopped write after some chunks landed
    let length = STALL_CHUNKS * CHUNK_BYTES;
    let write = json!({"address": RAM, "data": "00".repeat(length)});
    let result = mcp.call("opi_memory_write", write).await;
    let error = assert_row(
        &result,
        -32023,
        "deadline_exceeded",
        "check_target",
        true,
        CHECK_TARGET,
    );
    let landed = error["data"]["completed_bytes"]
        .as_u64()
        .unwrap_or_else(|| panic!("{error}"));
    assert!(landed > 0 && landed < length as u64, "{error}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_crash_gives_reattach_on_a_read_and_check_target_on_a_flash() {
    // Crash on read
    let hub = hub_with_restarts(&["crash-on-read"], 0).await;
    unowned_session(&url(&hub)).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let result = mcp
        .call("opi_memory_read", json!({"address": RAM, "length": 4}))
        .await;
    assert_row(
        &result,
        -32025,
        "worker_crashed",
        "reattach",
        true,
        REATTACH,
    );
    assert!(mcp.close().await.success());

    // Crash on flash, failed check of unnamed scripted silicon accepted
    let hub = hub_with_restarts(&["crash-on-flash"], 0).await;
    unowned_session(&url(&hub)).await;
    let dir = tempfile::tempdir().unwrap();
    let mut mcp = Mcp::accepting(&url(&hub), &[dir.path()], &[&pair()]);
    mcp.initialize().await;
    let image = raw_image(dir.path());
    let result = mcp.call("opi_flash_program", picked_flash(&image)).await;
    let step = format!("{CHECK_TARGET}{FLASH_AGAIN}");
    let error = assert_row(
        &result,
        -32025,
        "worker_crashed",
        "check_target",
        true,
        &step,
    );
    assert_eq!(error["data"]["next_step"], "flash.program", "{error}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rebuild_that_loses_the_probe_gives_the_replug_and_detached_rows() {
    let dir = tempfile::tempdir().unwrap();
    // Killed worker keeps hold file so no rebuild opens probe
    let hold = dir.path().join("probe.hold");
    let hub = hub_with_restarts(
        &["crash-on-read", "--probe-hold", hold.to_str().unwrap()],
        1,
    )
    .await;
    let session = unowned_session(&url(&hub)).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let result = mcp
        .call("opi_memory_read", json!({"address": RAM, "length": 4}))
        .await;
    assert_row(
        &result,
        -32025,
        "worker_crashed",
        "reattach",
        true,
        REATTACH,
    );
    let detached = until_run_state(&mut mcp, session, "detached").await;
    assert_eq!(
        detached["detached_reason"], "probe_needs_replug",
        "{detached}"
    );
    // Attach refused until replug
    let attach = json!({"probe": PROBE, "target": TARGET});
    let result = mcp.call("opi_session_attach", attach).await;
    let error = assert_row(
        &result,
        -32018,
        "probe_needs_replug",
        "replug_probe",
        true,
        REPLUG_PROBE,
    );
    assert_eq!(error["data"]["probe"], PROBE, "{error}");
    assert!(mcp.close().await.success());

    // Replacement worker known by command log acts on restart only
    let (_dir, _log, hub) = logged_hub(&["probe-swapped-on-restart"], 1).await;
    // Another client loses the worker: this server never holds the session
    let (opener, lost) = lose_worker_at(&url(&hub)).await;
    opener.close().await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    until_run_state(&mut mcp, lost, "detached").await;
    let result = mcp
        .call("opi_debug_halt", json!({"session_id": id(lost)}))
        .await;
    assert_row(
        &result,
        -32012,
        "session_detached",
        "reattach",
        false,
        REATTACH,
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_or_read_cancelled_by_its_client_leaving_shows_its_row_in_the_events() {
    // Cancelled write, then read
    for (case, action, uncertain) in [("write", "check_target", true), ("read", "stop", false)] {
        let (_dir, log, hub) = logged_hub(&["stall-between-chunks"], 0).await;
        let mut mcp = Mcp::at(&url(&hub));
        mcp.initialize().await;
        // Feed starts at the first connect
        mcp.ok("opi_events_read", json!({})).await;
        let owner = client(&url(&hub), "owner").await;
        let (session, _) = owner
            .attach(PROBE, Some(TARGET), None, true, None)
            .await
            .unwrap();
        let length = STALL_CHUNKS * CHUNK_BYTES;
        let call = async {
            if case == "write" {
                session
                    .write_memory(RAM, vec![0; length], None)
                    .await
                    .map(drop)
            } else {
                session.read_memory(RAM, length, None).await.map(drop)
            }
        };
        let tag = format!("{case}_memory");
        tokio::select! {
            ended = call => panic!("{case} ended before its client left: {ended:?}"),
            () = until_logged(&log, &tag, 1) => {}
        }
        // Leave with the call in flight
        drop(owner);
        let cancelled = |event: &Value| {
            event["method"] == "session.operation" && event["params"]["phase"] == "cancelled"
        };
        let (events, lost) = mcp.events_until(cancelled).await;
        assert_eq!(lost, 0, "{case}: {events:?}");
        let event = events.iter().find(|event| cancelled(event)).unwrap();
        let error = &event["params"]["error"];
        assert_eq!(error["code"], "cancelled", "{case}: {event}");
        assert_eq!(error["action"], action, "{case}: {event}");
        assert_eq!(
            error["target_state_uncertain"], uncertain,
            "{case}: {event}"
        );
        assert_eq!(
            error["completed_bytes"].is_u64(),
            uncertain,
            "{case}: {event}"
        );
        assert!(mcp.close().await.success());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flash_forced_away_before_its_safe_point_ends_and_next_change_names_acquire_control() {
    let held = HeldFlashHub::start().await;
    let session = unowned_session(&url(&held.hub)).await;
    let mut mcp = Mcp::accepting(&url(&held.hub), &[held.dir.path()], &[&pair()]);
    mcp.initialize().await;
    // This server takes control by its pick
    let image = raw_image(held.dir.path());
    let flashing = mcp
        .send_call("opi_flash_program", picked_flash(&image))
        .await;
    // Seize while worker holds flash
    until_logged(&held.log, "flash_program", 1).await;
    let taker = client(&url(&held.hub), "taker").await;
    taker
        .session(session)
        .force_control(ForceApproval::Interactive, "seize test")
        .await
        .unwrap();
    held.release();
    let result = mcp.call_answer(flashing, "opi_flash_program").await;
    assert!(!result.is_error(), "{}", result.0);
    // The force event makes this server forget the session first
    let forced = |event: &Value| {
        event["method"] == "session.control_changed" && event["params"]["how"] == "force"
    };
    let (events, lost) = mcp.events_until(forced).await;
    assert_eq!(lost, 0, "{events:?}");
    let result = mcp
        .call("opi_debug_halt", json!({"session_id": id(session)}))
        .await;
    assert_row(
        &result,
        -32011,
        "no_controller",
        "acquire_control",
        false,
        ACQUIRE_CONTROL,
    );
    taker.close().await;
    assert!(mcp.close().await.success());
}
