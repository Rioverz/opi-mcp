//! A failed target check needs the start flag of a person and the
//! receipt, every destructive answer names the board

mod common;

use std::path::{Path, PathBuf};
use std::time::Instant;

use common::{
    FLASH, Frames, HOLD_CHANGE, Mcp, OTHER_TARGET, PROBE, QUIET, RAM, READ_WAIT_MS, TARGET,
    TWO_PROBES, ToolResult, assert_receipt_refused, attached, client, commands, count, dead_url,
    exit_of, flash_on, hub, logged_hub, merged, pair, raw_image, receipt, relay_bench,
    send_into_the_hold, session_status_of, until_logged, url, user_file_hub, without, write_on,
};
use opi_protocol::{ImageFormat, ProbeList};
use serde_json::{Value, json};
use tempfile::TempDir;

/// Serial of the single scripted probe
const SERIAL: &str = "SCRIPTED";
const FLASH_TOOLS: [&str; 3] = ["opi_flash_program", "opi_flash_verify", "opi_flash_and_run"];

/// Server on a user target file for the F072 that fails `regions_overlap`
struct FailingFile {
    _log_dir: TempDir,
    log: PathBuf,
    _hub: opi_hub::HubServerTask,
    frames: Frames,
    _images: TempDir,
    image: PathBuf,
    mcp: Mcp,
    session: String,
}

impl FailingFile {
    async fn start(pairs: &[&str]) -> Self {
        let (log_dir, log, hub) = user_file_hub(&["success"], true).await;
        let images = tempfile::tempdir().unwrap();
        let image = raw_image(images.path());
        let (hub, frames, mut mcp) =
            relay_bench(hub, |url| Mcp::accepting(url, &[images.path()], pairs)).await;
        let session = attached(&mut mcp, json!({"target": TARGET})).await;
        Self {
            _log_dir: log_dir,
            log,
            _hub: hub,
            frames,
            _images: images,
            image,
            mcp,
            session,
        }
    }

    fn flash(&self, tool: &str, receipt: Option<Value>) -> Value {
        let mut arguments = flash_on(json!(self.session), &self.image, receipt);
        if tool == "opi_flash_and_run" {
            arguments["timeout_ms"] = json!(READ_WAIT_MS);
        }
        arguments
    }

    fn write(&self, receipt: Option<Value>) -> Value {
        write_on(json!(self.session), receipt)
    }

    async fn close(self) {
        assert!(self.mcp.close().await.success());
    }
}

/// The board of the failing user file session
fn failing_board() -> Value {
    json!({"probe": PROBE, "serial": SERIAL, "target": TARGET,
        "identity_warning": "identity_unverified"})
}

/// A refusal of a failed check that names the board and a person
fn assert_refused_for_a_person(result: &ToolResult) {
    assert!(result.is_error(), "{}", result.0);
    let refusal = result.json();
    assert_eq!(refusal["action"], "confirm", "{refusal}");
    assert_eq!(refusal["board"], failing_board(), "{refusal}");
    let step = refusal["next_step"].as_str().unwrap();
    assert!(step.starts_with("a person"), "{step}");
    assert!(step.contains("--accept-failed-checks"), "{step}");
    assert!(refusal.get("accept_failed_checks").is_none(), "{refusal}");
}

/// A refusal of a failed check that offers the receipt
fn assert_receipt_offered(result: &ToolResult) {
    assert!(result.is_error(), "{}", result.0);
    let refusal = result.json();
    assert_eq!(refusal["action"], "confirm", "{refusal}");
    assert_eq!(refusal["board"], failing_board(), "{refusal}");
    assert_eq!(refusal["accept_failed_checks"], receipt(), "{refusal}");
    let step = refusal["next_step"].as_str().unwrap();
    assert!(step.contains("accept_failed_checks"), "{step}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_names_each_allowed_pair_on_stderr_or_says_a_failed_check_is_refused() {
    let url = dead_url();
    let pair = pair();
    let mut mcp = Mcp::launch(
        &[
            "--hub",
            &url,
            "--accept-failed-checks",
            &pair,
            "--accept-failed-checks=x=y=STM32H743VI",
        ],
        &[],
        true,
    );
    mcp.initialize().await;
    let some = format!(
        "opi-mcp: a failed target check may be accepted, with accept_failed_checks, only for: \
         {pair}, x=y=STM32H743VI"
    );
    let lines = mcp.stderr_until(|lines| lines.contains(&some)).await;
    assert_eq!(count(&lines, &some), 1, "{lines:?}");
    assert!(mcp.close().await.success());

    let mut mcp = Mcp::capturing(&url);
    mcp.initialize().await;
    let none = "opi-mcp: no --accept-failed-checks pair; a failed target check is refused";
    let lines = mcp
        .stderr_until(|lines| lines.iter().any(|line| line == none))
        .await;
    assert_eq!(count(&lines, none), 1, "{lines:?}");
    assert!(mcp.close().await.success());
}

#[test]
fn a_bad_pair_exits_2() {
    let url = dead_url();
    for value in ["ab", "=b", "a="] {
        let output = exit_of(&["--hub", &url, "--accept-failed-checks", value]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{value}: {stderr}");
        assert!(stderr.contains("--accept-failed-checks"), "{stderr}");
        assert!(stderr.contains("usage: opi-mcp"), "{stderr}");
    }
    let output = exit_of(&["--hub", &url, "--accept-failed-checks"]);
    assert_eq!(output.status.code(), Some(2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_no_flag_a_failed_check_is_refused_naming_the_board_and_a_person() {
    let mut bench = FailingFile::start(&[]).await;
    for tool in FLASH_TOOLS {
        let arguments = bench.flash(tool, None);
        let result = bench.mcp.call(tool, arguments).await;
        assert_refused_for_a_person(&result);
    }
    assert_eq!(commands(&bench.log, "flash_program"), 0);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pair_for_another_chip_is_as_no_flag() {
    let other = format!("{PROBE}={OTHER_TARGET}");
    let mut bench = FailingFile::start(&[&other]).await;
    for tool in FLASH_TOOLS {
        let arguments = bench.flash(tool, None);
        let result = bench.mcp.call(tool, arguments).await;
        assert_refused_for_a_person(&result);
    }
    assert_eq!(commands(&bench.log, "flash_program"), 0);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pair_for_this_probe_and_chip_answers_the_receipt_and_writes_nothing() {
    for pair in [pair(), format!("{SERIAL}={TARGET}")] {
        let mut bench = FailingFile::start(&[&pair]).await;
        for tool in FLASH_TOOLS {
            let arguments = bench.flash(tool, None);
            let result = bench.mcp.call(tool, arguments).await;
            assert_receipt_offered(&result);
        }
        assert_eq!(commands(&bench.log, "flash_program"), 0, "{pair}");
        bench.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_receipt_flashes_and_the_answer_names_the_failing_board() {
    let mut bench = FailingFile::start(&[&pair()]).await;
    let arguments = bench.flash("opi_flash_program", Some(receipt()));
    let flashed = bench.mcp.ok("opi_flash_program", arguments).await;
    assert_eq!(flashed["board"], failing_board(), "{flashed}");
    assert_eq!(commands(&bench.log, "flash_program"), 1);

    let arguments = bench.flash("opi_flash_verify", Some(receipt()));
    let compared = bench.mcp.ok("opi_flash_verify", arguments).await;
    assert_eq!(compared["board"], failing_board(), "{compared}");
    assert_eq!(commands(&bench.log, "flash_verify"), 1);

    // Text read after it may fail, its kept flash names the board
    let arguments = bench.flash("opi_flash_and_run", Some(receipt()));
    let result = bench.mcp.call("opi_flash_and_run", arguments).await;
    let answer = result.json();
    assert_eq!(answer["flash"]["board"], failing_board(), "{answer}");
    assert_eq!(commands(&bench.log, "flash_program"), 2);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_receipt_for_another_probe_or_target_is_refused_before_the_flash() {
    let mut bench = FailingFile::start(&[&pair()]).await;
    let mut other_probe = receipt();
    other_probe["probe"] = json!(SERIAL);
    let mut other_target = receipt();
    other_target["target"] = json!(OTHER_TARGET);
    for tool in FLASH_TOOLS {
        for wrong in [&other_probe, &other_target] {
            let mark = bench.frames.mark();
            let arguments = bench.flash(tool, Some(wrong.clone()));
            let result = bench.mcp.call(tool, arguments).await;
            assert_receipt_refused(&result);
            assert_eq!(
                bench.frames.since(mark),
                ["session.status", "probe.list"],
                "{tool} {wrong}"
            );
        }
    }
    assert_eq!(commands(&bench.log, "flash_program"), 0);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_receipt_with_no_pair_that_counts_is_refused_before_the_change() {
    let mut bench = FailingFile::start(&[]).await;
    for tool in FLASH_TOOLS {
        let mark = bench.frames.mark();
        let arguments = bench.flash(tool, Some(receipt()));
        let result = bench.mcp.call(tool, arguments).await;
        assert_receipt_refused(&result);
        assert_eq!(
            bench.frames.since(mark),
            ["session.status", "probe.list"],
            "{tool}"
        );
    }
    assert_eq!(commands(&bench.log, "flash_program"), 0);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_memory_write_receipt_is_refused_as_an_argument_and_writes_nothing() {
    let mut bench = FailingFile::start(&[&pair()]).await;
    let arguments = bench.write(Some(receipt()));
    let result = bench.mcp.call("opi_memory_write", arguments).await;
    assert!(result.is_error(), "{}", result.0);
    let refusal = result.json();
    assert_eq!(refusal["action"], "fix_request", "{refusal}");
    assert_eq!(refusal["argument"], "accept_failed_checks", "{refusal}");
    assert_eq!(commands(&bench.log, "write_memory"), 0);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_on_a_passing_or_unverified_target_needs_no_flag() {
    // No warning on a built-in, unverified on any user file
    for (file, overlapping, warning) in [
        (false, false, Value::Null),
        (true, false, json!("identity_unverified")),
        (true, true, json!("identity_unverified")),
    ] {
        let (_dir, log, hub) = if file {
            user_file_hub(&["success"], overlapping).await
        } else {
            logged_hub(&["success"], 0).await
        };
        let mut mcp = Mcp::at(&url(&hub));
        mcp.initialize().await;
        let session = attached(&mut mcp, json!({"target": TARGET})).await;
        let written = mcp
            .ok("opi_memory_write", write_on(json!(session), None))
            .await;
        let board = &written["board"];
        assert_eq!(board["target"], TARGET, "{written}");
        assert_eq!(board["identity_warning"], warning, "{written}");
        assert_eq!(commands(&log, "write_memory"), 1, "{warning}");
        assert!(mcp.close().await.success());
    }
}

/// The answer less the members a second request cannot share
fn shared(mut answer: Value) -> Value {
    without(&mut answer, &["board", "operation_id"]);
    answer
}

/// The board built from a session status
fn board_of(status: &Value) -> Value {
    let mut board = json!({"probe": status["probe"]["selector"],
        "target": status["target"]["probe_rs_target"]});
    if !status["probe"]["serial"].is_null() {
        board["serial"] = status["probe"]["serial"].clone();
    }
    if let Some(warning) = status["target"].get("identity_warning") {
        board["identity_warning"] = warning.clone();
    }
    board
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_destructive_answer_is_the_hubs_plus_the_board_and_halt_and_run_have_none() {
    let hub = hub(&TWO_PROBES).await;
    let url = url(&hub);
    let images = tempfile::tempdir().unwrap();
    let image = raw_image(images.path());
    let mut mcp = Mcp::reading(&url, &[images.path()]);
    mcp.initialize().await;
    let reference = client(&url, "reference").await;
    let probes: Vec<String> = reference
        .call::<ProbeList>(())
        .await
        .unwrap()
        .probes
        .into_iter()
        .map(|probe| probe.selector)
        .collect();
    let session = attached(&mut mcp, json!({"probe": probes[0]})).await;
    let (other, _) = reference
        .attach(&probes[1], Some(TARGET), None, false, None)
        .await
        .unwrap();
    let board = board_of(&session_status_of(&url, &session).await);
    assert_eq!(board["probe"], probes[0].as_str(), "{board}");
    let id = json!({"session_id": session});

    let reset = mcp.ok("opi_debug_reset", id.clone()).await;
    assert_eq!(reset["board"], board, "{reset}");
    let expected = serde_json::to_value(other.reset().await.unwrap()).unwrap();
    assert_eq!(shared(reset), shared(expected));

    let written = mcp
        .ok("opi_memory_write", write_on(json!(session), None))
        .await;
    assert_eq!(written["board"], board, "{written}");
    let expected = other
        .write_memory(RAM, vec![0xa1, 0xb2, 0xc3, 0xd4], None)
        .await
        .unwrap();
    assert_eq!(
        shared(written),
        shared(serde_json::to_value(expected).unwrap())
    );

    let flash = flash_on(json!(session), &image, None);
    let flashed = mcp.ok("opi_flash_program", flash.clone()).await;
    assert_eq!(flashed["board"], board, "{flashed}");
    let expected = other
        .program(
            ImageFormat::Raw,
            std::fs::read(&image).unwrap(),
            Some(FLASH),
            None,
        )
        .await
        .unwrap();
    let mut expected = serde_json::to_value(&expected).unwrap();
    if let Some(address) = expected["affected_address"].as_u64() {
        expected["affected_address"] = json!(format!("{address:#010x}"));
    }
    assert_eq!(shared(flashed), shared(expected));

    let mut run = flash;
    run["timeout_ms"] = json!(READ_WAIT_MS);
    let ran = mcp.call("opi_flash_and_run", run).await;
    assert_eq!(ran.json()["flash"]["board"], board, "{}", ran.0);

    for tool in ["opi_debug_halt", "opi_debug_run"] {
        let answer = mcp.ok(tool, id.clone()).await;
        assert!(answer.get("board").is_none(), "{tool}: {answer}");
    }
    reference.close().await;
    assert!(mcp.close().await.success());
}

/// Arguments of the change tool on the session, with the receipt
fn change_on(tool: &str, session: &str, image: &Path, receipt: Option<Value>) -> Value {
    if tool == "opi_memory_write" {
        write_on(json!(session), receipt)
    } else {
        flash_on(json!(session), image, receipt)
    }
}

/// A cancel in the guard read sends nothing and keeps reads on time,
/// with extra arguments joined to the call
async fn guard_cancel_changes_nothing(
    tool: &str,
    method: &str,
    receipt: Option<Value>,
    extra: Value,
) {
    let images = tempfile::tempdir().unwrap();
    let image = raw_image(images.path());
    let mut rig = common::rtt_rig_accepting(&["rtt"], &[images.path()], &[&pair()]).await;
    let session = rig.session.clone();
    let held = if method == "session.status" {
        session.as_str()
    } else {
        ""
    };
    rig.frames.hold_once(method, held, HOLD_CHANGE);
    let arguments = merged(change_on(tool, &session, &image, receipt), &extra);
    let waiting = common::cancel_in_the_hold(&mut rig, tool, arguments, method).await;
    common::next_read_on_time_and_no_answer(&mut rig, tool, waiting, Instant::now()).await;
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_guard_status_of_memory_write_changes_nothing() {
    guard_cancel_changes_nothing("opi_memory_write", "session.status", None, json!({})).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_guard_status_of_flash_program_changes_nothing() {
    guard_cancel_changes_nothing("opi_flash_program", "session.status", None, json!({})).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_guard_status_of_an_erase_flash_changes_nothing() {
    let erase = json!({"erase": true});
    guard_cancel_changes_nothing("opi_flash_program", "session.status", None, erase).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_while_the_erase_is_held_still_programs() {
    let images = tempfile::tempdir().unwrap();
    let image = raw_image(images.path());
    let mut rig = common::rtt_rig_accepting(&["rtt"], &[images.path()], &[&pair()]).await;
    let session = rig.session.clone();
    rig.frames.hold_once("flash.erase", &session, HOLD_CHANGE);
    let arguments = merged(
        change_on("opi_flash_program", &session, &image, None),
        &json!({"erase": true}),
    );
    let (mark, waiting) =
        send_into_the_hold(&mut rig, "opi_flash_program", arguments, "flash.erase").await;
    rig.mcp.cancel(waiting).await;
    rig.frames.until_sent(mark, "flash.program").await;
    until_logged(&rig.log, "flash_program", 1).await;
    let sent = rig.frames.since(mark);
    assert_eq!(count(&sent, "flash.erase"), 1, "{sent:?}");
    assert_eq!(count(&sent, "flash.program"), 1, "{sent:?}");
    assert_eq!(commands(&rig.log, "flash_erase"), 1);
    assert_eq!(commands(&rig.log, "flash_program"), 1);
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_while_the_image_goes_up_erases_and_programs_nothing() {
    let images = tempfile::tempdir().unwrap();
    let image = raw_image(images.path());
    let mut rig = common::rtt_rig_accepting(&["rtt"], &[images.path()], &[&pair()]).await;
    let session = rig.session.clone();
    // An upload names no session
    rig.frames.hold_once("upload.append", "", HOLD_CHANGE);
    let arguments = merged(
        change_on("opi_flash_program", &session, &image, None),
        &json!({"erase": true}),
    );
    let (mark, waiting) =
        send_into_the_hold(&mut rig, "opi_flash_program", arguments, "upload.append").await;
    let held = Instant::now();
    rig.mcp.cancel(waiting).await;

    // Past the hold, so a call that missed the cancel has erased by now
    tokio::time::sleep((HOLD_CHANGE + QUIET).saturating_sub(held.elapsed())).await;
    let sent = rig.frames.since(mark);
    assert_eq!(count(&sent, "flash.erase"), 0, "{sent:?}");
    assert_eq!(count(&sent, "flash.program"), 0, "{sent:?}");
    assert_eq!(commands(&rig.log, "flash_erase"), 0);
    assert_eq!(commands(&rig.log, "flash_program"), 0);
    common::next_read_on_time_and_no_answer(&mut rig, "opi_flash_program", waiting, Instant::now())
        .await;
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_accepted_flash_with_erase_sends_the_acceptance_on_the_erase_too() {
    let mut bench = FailingFile::start(&[&pair()]).await;
    let arguments = merged(
        bench.flash("opi_flash_program", Some(receipt())),
        &json!({"erase": true}),
    );
    let mark = bench.frames.mark();
    let flashed = bench.mcp.ok("opi_flash_program", arguments).await;
    assert_eq!(flashed["erased"], true, "{flashed}");
    let erases = bench.frames.params_since(mark, "flash.erase");
    let programs = bench.frames.params_since(mark, "flash.program");
    let acceptance = &programs[0]["accept_failed_checks"];
    assert!(acceptance.is_object(), "{programs:?}");
    assert_eq!(&erases[0]["accept_failed_checks"], acceptance, "{erases:?}");
    assert_eq!(
        erases[0]["erase_token"]["identity_unverified"], true,
        "{erases:?}"
    );
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_in_the_receipt_probe_list_of_flash_program_changes_nothing() {
    guard_cancel_changes_nothing(
        "opi_flash_program",
        "probe.list",
        Some(receipt()),
        json!({}),
    )
    .await;
}
