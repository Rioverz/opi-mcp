//! Progress notifications: only with a token, rising, rate-limited, none
//! after the answer

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::{
    FLASH, Frames, HOLD_LONG, Mcp, NEVER, Note, PROGRESS_INTERVAL, Progressed, RAM, SCHEDULING,
    WORD, attach, attached, attached_id, count, flash_on, held_bench_with, hub, merged, raw_image,
    rtt_rig_reading, scenario_chip, url,
};
use serde_json::{Value, json};

/// Flash scenario with rising verify reports over about 1 s
const VERIFY_RISING: &str = "verify-progress-past-idle";
/// Wait timeout of eight intervals
const WAIT_MS: u64 = 2000;
/// Latest first question of a wait to opi-hub: room for a slow host, but a
/// long delay in opi-mcp before its clock starts is seen
const SETUP_BOUND: Duration = Duration::from_secs(1);
/// Text wait of `opi_flash_and_run`, four intervals
const RUN_WAIT_MS: u64 = 1000;
/// `opi_flash_and_run` rounds of the finals check
const ROUNDS: usize = 3;
/// Flash stage messages
const STAGES: [&str; 3] = ["flash: erase", "flash: program", "flash: verify"];
/// End value of one flash on `VERIFY_RISING`: program 1 of 1, verify up to
/// 19 of 20 on top (20), then the result's erase, program and verify
/// reports, each one more on top
const VERIFY_RISING_END: u64 = 23;
/// Hub call a watched flash operation adds
const STATUS: &str = "session.status";
/// Status calls each watched operation adds: the pinned client's
/// `call_with_events` flushes with one before and drains with one after
const STATUS_PER_WATCH: usize = 2;

/// Milliseconds of a duration
fn ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap()
}

/// Rising progress, each at most its total
fn assert_rising(notes: &[Note]) {
    for pair in notes.windows(2) {
        assert!(pair[1].progress > pair[0].progress, "{notes:#?}");
    }
    for note in notes {
        let total = note.total.unwrap_or_else(|| panic!("no total: {note:?}"));
        assert!(note.progress <= total, "{note:?}");
    }
}

/// Notes of a wait of `timeout_ms`: elapsed ms against the timeout, one per
/// interval at most, the first after one interval, none after the answer
///
/// The server's clock runs when it first asks opi-hub, `setup` after the call
fn assert_wait(call: &Progressed, setup: Duration, message: &str, timeout_ms: u64) {
    assert!(!call.result.is_error(), "{}", call.result.0);
    assert!(call.late.is_empty(), "after the answer: {:?}", call.late);
    assert!(setup < SETUP_BOUND, "first asked at {setup:?}");
    let notes = &call.notes;
    let ticks = timeout_ms / ms(PROGRESS_INTERVAL);
    assert!(notes.len() as u64 >= ticks / 2, "too few: {notes:#?}");
    assert!(notes.len() as u64 <= ticks + 1, "too many: {notes:#?}");
    assert!(notes[0].at >= PROGRESS_INTERVAL, "{notes:#?}");
    assert_rising(notes);
    for note in notes {
        assert_eq!(note.message, message, "{note:?}");
        assert_eq!(note.total, Some(timeout_ms), "{note:?}");
        // Server time waited, seen later by the client
        let seen = ms(note.at);
        assert!(note.progress <= seen, "{note:?}");
        assert!(
            note.progress + ms(setup + SCHEDULING) >= seen,
            "{note:?}, asked at {setup:?}"
        );
    }
    // Arrivals, not sends: less the scheduling allowance
    for pair in notes.windows(2) {
        let gap = pair[1].at.saturating_sub(pair[0].at);
        assert!(
            gap >= PROGRESS_INTERVAL.saturating_sub(SCHEDULING),
            "{notes:#?}"
        );
    }
}

/// Flash notes: stage messages, rising, ending at their total
fn assert_flash(notes: &[Note]) -> u64 {
    assert!(!notes.is_empty());
    assert_rising(notes);
    for note in notes {
        assert!(STAGES.contains(&note.message.as_str()), "{note:?}");
    }
    let last = notes.last().unwrap();
    assert_eq!(last.total, Some(last.progress), "{notes:#?}");
    last.progress
}

/// Running session on a hub of args: frames, MCP and session
async fn running(args: &[&str]) -> (opi_hub::HubServerTask, Frames, Mcp, String) {
    let (hub, frames, mut mcp) = held_bench_with(args, Mcp::at).await;
    let session = attached(&mut mcp, json!({})).await;
    mcp.ok("opi_debug_run", json!({"session_id": session}))
        .await;
    (hub, frames, mcp, session)
}

fn wait_halt(session: &str, timeout_ms: u64) -> Value {
    json!({"session_id": session, "timeout_ms": timeout_ms})
}

/// Run until a word that stays zero reaches 1000
fn run_until(session: &str, timeout_ms: u64) -> Value {
    json!({
        "session_id": session,
        "address": format!("0x{:08x}", FLASH + 0x100),
        "until": {"address": WORD, "at_least": 1000},
        "timeout_ms": timeout_ms,
    })
}

fn memory_read(session: &str) -> Value {
    json!({"session_id": session, "address": RAM, "length": 4, "width": 32})
}

/// Flash bench on a scenario: frames, MCP reading the folder, session
async fn flash_bench(
    args: &[&str],
    folder: &Path,
) -> (opi_hub::HubServerTask, Frames, Mcp, String) {
    let (hub, frames, mut mcp) = held_bench_with(args, |url| Mcp::reading(url, &[folder])).await;
    let session = attached(&mut mcp, scenario_chip()).await;
    (hub, frames, mcp, session)
}

fn flash(session: &str, folder: &Path, extra: &Value) -> Value {
    let mut arguments = flash_on(json!(session), &raw_image(folder), None);
    arguments["base_address"] = json!(format!("{FLASH:#010x}"));
    merged(arguments, extra)
}

/// Flash with no token, the status calls it made
async fn plain_flash(frames: &Frames, mcp: &mut Mcp, arguments: Value) -> usize {
    let mark = frames.mark();
    let (calls, _) = mcp
        .progressed(&[("opi_flash_program", arguments, Value::Null)])
        .await;
    assert!(!calls[0].result.is_error(), "{}", calls[0].result.0);
    count(&frames.since(mark), STATUS)
}

/// Flash with a token, its call and the status calls it made
async fn watched_flash(frames: &Frames, mcp: &mut Mcp, arguments: Value) -> (Progressed, usize) {
    let mark = frames.mark();
    let call = mcp
        .progressed_one("opi_flash_program", arguments, "flash")
        .await;
    assert!(!call.result.is_error(), "{}", call.result.0);
    assert!(call.late.is_empty(), "after the answer: {:?}", call.late);
    (call, count(&frames.since(mark), STATUS))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn long_calls_without_a_token_send_no_progress() {
    let (_hub, _frames, mut mcp, session) = running(&["success"]).await;
    let (calls, notes) = mcp
        .progressed(&[
            (
                "opi_debug_wait_halt",
                wait_halt(&session, WAIT_MS),
                Value::Null,
            ),
            ("opi_memory_read", memory_read(&session), Value::Null),
        ])
        .await;
    assert!(notes.is_empty(), "{notes:#?}");
    assert!(calls[0].took >= Duration::from_millis(WAIT_MS), "{calls:?}");
    let (_, notes) = mcp
        .progressed(&[(
            "opi_debug_run_until",
            run_until(&session, WAIT_MS),
            Value::Null,
        )])
        .await;
    assert!(notes.is_empty(), "{notes:#?}");
    assert!(mcp.close().await.success());

    let dir = tempfile::tempdir().unwrap();
    let (_hub, frames, mut mcp, session) = flash_bench(&[VERIFY_RISING], dir.path()).await;
    plain_flash(&frames, &mut mcp, flash(&session, dir.path(), &json!({}))).await;
    plain_flash(
        &frames,
        &mut mcp,
        flash(&session, dir.path(), &json!({"erase": true})),
    )
    .await;
    let lines = mcp.stdout_lines();
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("notifications/progress")),
        "{lines:#?}"
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_for_halt_reports_time_waited_against_its_timeout() {
    let (_hub, frames, mut mcp, session) = running(&["success"]).await;
    let started = Instant::now();
    let call = mcp
        .progressed_one("opi_debug_wait_halt", wait_halt(&session, WAIT_MS), "halt")
        .await;
    let setup = frames.first_asked(started, STATUS);
    assert_wait(&call, setup, "waiting for halt", WAIT_MS);
    assert_eq!(call.result.json()["halted"], false, "{}", call.result.0);
    assert!(mcp.close().await.success());
}

// The session pick waits here, so no read has started
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_rtt_read_with_no_session_reports_the_time_its_pick_waits() {
    let (_hub, frames, mut mcp) = held_bench_with(&["success"], Mcp::at).await;
    frames.hold("session.list", "", HOLD_LONG);
    let call = mcp
        .progressed_one("opi_rtt_read", json!({"timeout_ms": WAIT_MS}), "read")
        .await;
    assert!(call.result.is_error(), "{}", call.result.0);
    assert_eq!(count(&frames.sent(), "rtt.read"), 0);
    let first = call.notes.first().expect("a note while the pick waits");
    assert_eq!(first.message, "reading RTT text", "{first:?}");
    assert_eq!(first.total, Some(WAIT_MS), "{first:?}");
    frames.release();
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_until_reports_time_waited_against_its_timeout() {
    let (_hub, frames, mut mcp, session) = running(&["success"]).await;
    mcp.ok("opi_debug_halt", json!({"session_id": session}))
        .await;
    let started = Instant::now();
    let call = mcp
        .progressed_one("opi_debug_run_until", run_until(&session, WAIT_MS), "until")
        .await;
    let setup = frames.first_asked(started, STATUS);
    assert_wait(&call, setup, "waiting for the condition", WAIT_MS);
    assert_eq!(call.result.json()["met"], false, "{}", call.result.0);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_quick_read_with_a_token_sends_none() {
    let (_hub, _frames, mut mcp, session) = running(&["success"]).await;
    let (calls, notes) = mcp
        .progressed(&[("opi_memory_read", memory_read(&session), json!("read"))])
        .await;
    assert!(!calls[0].result.is_error(), "{}", calls[0].result.0);
    assert!(notes.is_empty(), "{notes:#?}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flash_reports_its_stages_rising_to_the_end_and_one_status_call_per_operation() {
    let dir = tempfile::tempdir().unwrap();
    let (_hub, frames, mut mcp, session) = flash_bench(&[VERIFY_RISING], dir.path()).await;

    let plain = plain_flash(&frames, &mut mcp, flash(&session, dir.path(), &json!({}))).await;
    let (call, watched) =
        watched_flash(&frames, &mut mcp, flash(&session, dir.path(), &json!({}))).await;
    assert_eq!(watched, plain + STATUS_PER_WATCH, "status calls");
    let notes = &call.notes;
    assert_eq!(assert_flash(notes), VERIFY_RISING_END, "{notes:#?}");
    // The program report at its total comes before any timed one
    assert_eq!(notes[0].message, "flash: program", "{notes:#?}");
    // A note below its total is sent only while the flash still runs
    assert!(
        notes.iter().any(|note| Some(note.progress) < note.total),
        "{notes:#?}"
    );
    assert_eq!(
        (notes[0].progress, notes[0].total),
        (1, Some(1)),
        "{notes:#?}"
    );
    for stage in STAGES {
        assert!(
            notes.iter().any(|note| note.message == stage),
            "{stage}: {notes:#?}"
        );
    }

    let erase = json!({"erase": true});
    let plain = plain_flash(&frames, &mut mcp, flash(&session, dir.path(), &erase)).await;
    let (call, watched) =
        watched_flash(&frames, &mut mcp, flash(&session, dir.path(), &erase)).await;
    assert_eq!(watched, plain + 2 * STATUS_PER_WATCH, "status calls");
    let notes = &call.notes;
    // The erase operation and the program one add up, nothing restarts
    assert!(assert_flash(notes) > VERIFY_RISING_END, "{notes:#?}");
    assert!(
        notes.iter().any(|note| note.message == "flash: erase"),
        "{notes:#?}"
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_compare_reports_its_one_stage_to_the_end() {
    let dir = tempfile::tempdir().unwrap();
    let (_hub, _frames, mut mcp, session) = flash_bench(&["success"], dir.path()).await;
    let compare = flash(&session, dir.path(), &json!({}));
    let call = mcp
        .progressed_one("opi_flash_verify", compare, "compare")
        .await;
    assert!(!call.result.is_error(), "{}", call.result.0);
    assert!(call.late.is_empty(), "after the answer: {:?}", call.late);
    assert_flash(&call.notes);
    for note in &call.notes {
        assert_eq!(note.message, "flash: verify", "{:#?}", call.notes);
    }
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flash_and_run_sends_the_flash_finals_together_then_its_wait_on_top() {
    let dir = tempfile::tempdir().unwrap();
    let path = raw_image(dir.path());
    let mut rig = rtt_rig_reading(&["rtt"], &[dir.path()]).await;
    let mut arguments = flash_on(json!(rig.session), &path, None);
    arguments["text"] = json!(NEVER);
    arguments["timeout_ms"] = json!(RUN_WAIT_MS);
    // Whether two finals meet in one wake is a race: several rounds
    for _ in 0..ROUNDS {
        let call = rig
            .mcp
            .progressed_one("opi_flash_and_run", arguments.clone(), "run")
            .await;
        assert!(!call.result.is_error(), "{}", call.result.0);
        assert!(call.late.is_empty(), "after the answer: {:?}", call.late);
        let notes = &call.notes;
        assert_rising(notes);
        let split = notes
            .iter()
            .position(|note| !note.message.starts_with("flash: "))
            .unwrap_or_else(|| panic!("no wait notes: {notes:#?}"));
        let (flashed, waited) = notes.split_at(split);
        let end = assert_flash(flashed);
        // Every stage's last report is at its total and goes at once, so the
        // three come together even with the call still running
        assert_eq!(flashed.len(), STAGES.len(), "{notes:#?}");
        let spread = flashed.last().unwrap().at.saturating_sub(flashed[0].at);
        assert!(spread < PROGRESS_INTERVAL / 2, "{spread:?}: {notes:#?}");
        for note in waited {
            assert_eq!(note.message, "waiting for the text", "{note:?}");
            assert_eq!(note.total, Some(end + RUN_WAIT_MS), "{note:?}");
            assert!(note.progress > end, "{note:?}");
        }
        assert!(waited.len() >= 2, "{notes:#?}");
    }
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_sessions_flashing_at_once_each_see_only_their_own_flash() {
    let probes = format!("{VERIFY_RISING},{VERIFY_RISING}");
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(&["success", "--scripted-probes", &probes]).await;
    let mut mcp = Mcp::reading(&url(&hub), &[dir.path()]);
    mcp.initialize().await;
    let on = |probe: &str| merged(scenario_chip(), &json!({"probe": probe}));
    let a = attached_id(&attach(&mut mcp, on("scripted-probe-0")).await).to_owned();
    let b = attached_id(&attach(&mut mcp, on("scripted-probe-1")).await).to_owned();

    let alone = mcp
        .progressed_one(
            "opi_flash_program",
            flash(&a, dir.path(), &json!({})),
            "alone",
        )
        .await;
    let end = assert_flash(&alone.notes);
    assert_eq!(end, VERIFY_RISING_END, "{:#?}", alone.notes);

    let (calls, notes) = mcp
        .progressed(&[
            (
                "opi_flash_program",
                flash(&a, dir.path(), &json!({})),
                json!("a"),
            ),
            (
                "opi_flash_program",
                flash(&b, dir.path(), &json!({})),
                json!("b"),
            ),
        ])
        .await;
    for call in &calls {
        assert!(!call.result.is_error(), "{}", call.result.0);
        assert!(call.late.is_empty(), "{:?}", call.late);
        assert_eq!(assert_flash(&call.notes), end, "{notes:#?}");
    }
    assert_eq!(
        notes.len(),
        calls[0].notes.len() + calls[1].notes.len(),
        "{notes:#?}"
    );
    assert!(mcp.close().await.success());
}
