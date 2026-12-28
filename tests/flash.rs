//! Flash outcome, failed readback an error, others succeed

mod common;

use std::path::Path;

use common::{
    FLASH, Mcp, NOTHING_SENT, SECOND_REGION_BASE, SHORT_WAIT_MS, TARGET, ToolResult,
    assert_argument_refused, attached, commands, flash_on, hub, logging_hub, merged, raw_image,
    relay_bench, scenario_chip, url, user_file_hub, without,
};
use opi_hub::HubServerTask;
use opi_protocol::ErrorCode;
use serde_json::{Value, json};

/// Worker log line of a flash
const FLASH_COMMAND: &str = "flash_program";
/// Worker log line of a compare
const COMPARE_COMMAND: &str = "flash_verify";

/// Flash a 64-byte raw image in folder, extra arguments laid over
async fn flash(mcp: &mut Mcp, session: &str, folder: &Path, extra: Value) -> common::ToolResult {
    flash_path(mcp, session, &raw_image(folder), extra).await
}

/// Flash the image raw at the flash base, extra arguments laid over
async fn flash_path(
    mcp: &mut Mcp,
    session: &str,
    image: &Path,
    extra: Value,
) -> common::ToolResult {
    let mut arguments = flash_on(json!(session), image, None);
    arguments["base_address"] = json!(format!("{FLASH:#010x}"));
    mcp.call("opi_flash_program", merged(arguments, &extra))
        .await
}

/// Message of an argument failure on path
fn path_failure(result: &common::ToolResult) -> String {
    assert!(result.is_error(), "{}", result.0);
    let error = result.json();
    assert_eq!(error["argument"], "path", "{error}");
    error["message"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_readback_that_differs_is_an_error_result_holding_the_hubs_result() {
    let hub = hub(&["verify-failed-on-program"]).await;
    let dir = tempfile::tempdir().unwrap();
    let mut mcp = Mcp::reading(&url(&hub), &[dir.path()]);
    mcp.initialize().await;
    let session = attached(&mut mcp, scenario_chip()).await;

    let flashed = flash(&mut mcp, &session, dir.path(), json!({})).await;
    assert!(flashed.is_error(), "{}", flashed.0);
    let error = flashed.json();
    let message = error["message"].as_str().unwrap_or_default();
    assert!(message.contains("does not read back the same"), "{error}");
    assert_eq!(error["result"]["outcome"], "verify_failed", "{error}");
    assert!(error["result"]["operation_id"].is_u64(), "{error}");
    assert_eq!(
        error["result"]["affected_address"],
        format!("{FLASH:#010x}"),
        "{error}"
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_program_with_bytes_outside_boot_flash_answers_the_hub_warnings() {
    let hub = hub(&["second-flash-region"]).await;
    let dir = tempfile::tempdir().unwrap();
    let mut mcp = Mcp::reading(&url(&hub), &[dir.path()]);
    mcp.initialize().await;
    let session = attached(&mut mcp, scenario_chip()).await;

    let second = json!({"base_address": SECOND_REGION_BASE});
    let flashed = flash(&mut mcp, &session, dir.path(), second).await;
    assert!(!flashed.is_error(), "{}", flashed.0);
    let result = flashed.json();
    let warnings = result["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{result}");
    let warning = warnings[0].as_str().unwrap();
    assert!(warning.contains(SECOND_REGION_BASE), "{warning}");

    let flashed = flash(&mut mcp, &session, dir.path(), json!({})).await;
    assert!(!flashed.is_error(), "{}", flashed.0);
    let result = flashed.json();
    assert!(result.get("warnings").is_none(), "{result}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flash_whose_reset_failed_answers_what_was_written_as_structured_content() {
    let hub = hub(&["reset-fails-after-program"]).await;
    let dir = tempfile::tempdir().unwrap();
    let mut mcp = Mcp::reading(&url(&hub), &[dir.path()]);
    mcp.initialize().await;
    let session = attached(&mut mcp, scenario_chip()).await;

    let flashed = flash(&mut mcp, &session, dir.path(), json!({})).await;
    assert!(flashed.is_error(), "{}", flashed.0);
    let error = &flashed.0["structuredContent"];
    assert_eq!(*error, flashed.json(), "{}", flashed.0);
    assert_eq!(error["code"], ErrorCode::FlashResetFailed.code(), "{error}");
    assert_eq!(error["reason"], "program_reset_failed", "{error}");
    assert_eq!(error["action"], "check_target", "{error}");
    assert_eq!(error["target_state_uncertain"], false, "{error}");
    assert_eq!(error["data"]["outcome"], "verified", "{error}");
    assert_eq!(error["data"]["bytes_written"], 64, "{error}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn programmed_and_verified_flashes_succeed_with_their_outcome() {
    let hub = hub(&["success"]).await;
    let dir = tempfile::tempdir().unwrap();
    let mut mcp = Mcp::reading(&url(&hub), &[dir.path()]);
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({})).await;

    let unchecked = flash(&mut mcp, &session, dir.path(), json!({"verify": false})).await;
    assert!(!unchecked.is_error(), "{}", unchecked.0);
    assert_eq!(unchecked.json()["outcome"], "programmed", "{}", unchecked.0);

    let checked = flash(&mut mcp, &session, dir.path(), json!({})).await;
    assert!(!checked.is_error(), "{}", checked.0);
    assert_eq!(checked.json()["outcome"], "verified", "{}", checked.0);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_outside_the_folders_and_a_missing_one_get_the_same_refusal_and_nothing_is_sent() {
    let logs = tempfile::tempdir().unwrap();
    let log = logs.path().join("commands.log");
    let hub = logging_hub(&log).await;
    let inside = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("key.bin");
    std::fs::write(&secret, [0x5a_u8; 64]).unwrap();
    let missing = outside.path().join("gone.bin");
    let mut mcp = Mcp::reading(&url(&hub), &[inside.path()]);
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({})).await;

    let mut messages = Vec::new();
    for path in [&secret, &missing] {
        let result = flash_path(&mut mcp, &session, path, json!({})).await;
        messages.push(path_failure(&result));
    }
    let folder = std::fs::canonicalize(inside.path()).unwrap();
    let expected = format!(
        "argument `path`: not a file inside the folders this server may read ({}){NOTHING_SENT}",
        folder.display()
    );
    assert_eq!(messages, [expected.clone(), expected]);
    assert_eq!(
        commands(&log, FLASH_COMMAND),
        0,
        "{:?}",
        common::log_lines(&log)
    );

    // A file inside does flash, so the zero count above could move
    let flashed = flash(&mut mcp, &session, inside.path(), json!({})).await;
    assert!(!flashed.is_error(), "{}", flashed.0);
    assert_eq!(
        commands(&log, FLASH_COMMAND),
        1,
        "{:?}",
        common::log_lines(&log)
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_no_allow_read_folder_every_flash_is_refused_naming_the_flag() {
    let logs = tempfile::tempdir().unwrap();
    let log = logs.path().join("commands.log");
    let hub = logging_hub(&log).await;
    let dir = tempfile::tempdir().unwrap();
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({})).await;

    let image = raw_image(dir.path());
    for tool in ["opi_flash_program", "opi_flash_verify"] {
        let result = mcp.call(tool, flash_on(json!(session), &image, None)).await;
        assert_eq!(
            path_failure(&result),
            format!(
                "argument `path`: not a file inside the folders this server may read \
                 (none; start the server with --allow-read <folder>){NOTHING_SENT}"
            ),
            "{tool}"
        );
    }
    for command in [FLASH_COMMAND, COMPARE_COMMAND] {
        assert_eq!(commands(&log, command), 0, "{command}");
    }
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_raw_file_not_named_bin_and_an_elf_without_the_magic_are_refused_before_the_hub() {
    let logs = tempfile::tempdir().unwrap();
    let log = logs.path().join("commands.log");
    let hub = logging_hub(&log).await;
    let dir = tempfile::tempdir().unwrap();
    let raw = dir.path().join("image.img");
    std::fs::write(&raw, [0x5a_u8; 64]).unwrap();
    let elf = dir.path().join("image.elf");
    std::fs::write(&elf, [0x5a_u8; 64]).unwrap();
    let mut mcp = Mcp::reading(&url(&hub), &[dir.path()]);
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({})).await;

    for (path, format, problem) in [
        (&raw, "raw", "a raw image must be a file named .bin"),
        (
            &elf,
            "elf",
            "not an elf image: it does not start with the ELF magic",
        ),
    ] {
        let result = flash_path(&mut mcp, &session, path, json!({"format": format})).await;
        assert_eq!(
            path_failure(&result),
            format!("argument `path`: {problem}{NOTHING_SENT}"),
            "{format}"
        );
    }
    assert_eq!(
        commands(&log, FLASH_COMMAND),
        0,
        "{:?}",
        common::log_lines(&log)
    );
    assert!(mcp.close().await.success());
}

/// Note of a program failure after the erase
const ERASED_NOTE: &str = "the main flash was erased before this failure";

/// Flash with extra args on an opi-hub behind the frame relay, attached
/// with options: result, flash requests and erase params sent
async fn relayed_flash(
    hub: HubServerTask,
    options: Value,
    extra: Value,
) -> (ToolResult, Vec<String>, Vec<Value>) {
    let dir = tempfile::tempdir().unwrap();
    let (_hub, frames, mut mcp) = relay_bench(hub, |url| Mcp::reading(url, &[dir.path()])).await;
    let session = attached(&mut mcp, options).await;
    let mark = frames.mark();
    let flashed = flash(&mut mcp, &session, dir.path(), extra).await;
    let sent = frames.flashes_since(mark);
    let erases = frames.params_since(mark, "flash.erase");
    assert!(mcp.close().await.success());
    (flashed, sent, erases)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_erase_first_flash_sends_flash_erase_with_the_status_token_then_the_program() {
    let (flashed, sent, erases) =
        relayed_flash(hub(&["success"]).await, json!({}), json!({"erase": true})).await;
    assert!(!flashed.is_error(), "{}", flashed.0);
    assert_eq!(sent, ["flash.erase", "flash.program"]);
    let answer = flashed.json();
    let token = &erases[0]["erase_token"];
    assert_eq!(erases[0]["region"], "main", "{erases:?}");
    assert_eq!(token["region"], "main", "{token}");
    assert_eq!(
        token["target"], answer["board"]["target"],
        "{token} {answer}"
    );
    assert!(token.get("identity_unverified").is_none(), "{token}");
    assert_eq!(answer["erased"], true, "{answer}");
    assert_eq!(answer["outcome"], "verified", "{answer}");
}

/// The erase comes before the program, so the hub's refusal is too late
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_raw_image_without_a_base_address_is_refused_before_the_erase() {
    let dir = tempfile::tempdir().unwrap();
    let (_hub, frames, mut mcp) = relay_bench(hub(&["success"]).await, |url| {
        Mcp::reading(url, &[dir.path()])
    })
    .await;
    let session = attached(&mut mcp, json!({})).await;
    let mut arguments = flash_on(json!(session), &raw_image(dir.path()), None);
    arguments["erase"] = json!(true);
    arguments.as_object_mut().unwrap().remove("base_address");
    for tool in ["opi_flash_program", "opi_flash_and_run"] {
        if tool == "opi_flash_and_run" {
            arguments["timeout_ms"] = json!(SHORT_WAIT_MS);
        }
        let mark = frames.mark();
        let refused = mcp.call(tool, arguments.clone()).await;
        assert_argument_refused(&refused, "base_address");
        assert_eq!(
            refused.json()["message"],
            format!("argument `base_address`: a raw image needs base_address{NOTHING_SENT}")
        );
        assert_eq!(frames.since(mark), [""; 0], "{tool}");
    }
    assert!(mcp.close().await.success());
}

/// An ELF holds its own addresses, so only its content is refused here
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_elf_needs_no_base_address() {
    let dir = tempfile::tempdir().unwrap();
    let elf = dir.path().join("image.elf");
    std::fs::write(&elf, [0x5a_u8; 64]).unwrap();
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::reading(&url(&hub), &[dir.path()]);
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({})).await;
    let mut arguments = flash_on(json!(session), &elf, None);
    arguments["format"] = json!("elf");
    arguments.as_object_mut().unwrap().remove("base_address");
    let refused = mcp.call("opi_flash_program", arguments).await;
    let message = path_failure(&refused);
    assert!(message.contains("not an elf image"), "{message}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flash_without_erase_sends_no_flash_erase() {
    let (flashed, sent, _) = relayed_flash(hub(&["success"]).await, json!({}), json!({})).await;
    assert!(!flashed.is_error(), "{}", flashed.0);
    assert_eq!(sent, ["flash.program"]);
    assert!(flashed.json().get("erased").is_none(), "{}", flashed.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unverified_target_erase_token_says_so() {
    let (_dir, _log, hub) = user_file_hub(&["success"], false).await;
    let (flashed, _, erases) =
        relayed_flash(hub, json!({"target": TARGET}), json!({"erase": true})).await;
    assert!(!flashed.is_error(), "{}", flashed.0);
    assert_eq!(erases[0]["erase_token"]["target"], TARGET, "{erases:?}");
    assert_eq!(
        erases[0]["erase_token"]["identity_unverified"], true,
        "{erases:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_erase_that_fails_is_an_error_and_no_program_is_sent() {
    let (flashed, sent, _) = relayed_flash(
        hub(&["uncertain-on-flash"]).await,
        scenario_chip(),
        json!({"erase": true}),
    )
    .await;
    assert!(flashed.is_error(), "{}", flashed.0);
    assert_eq!(sent, ["flash.erase"]);
    let error = flashed.json();
    assert_eq!(error["data"]["code"], "flash_erase_failed", "{error}");
    assert!(error.get("note").is_none(), "{error}");
    assert!(error.get("erased").is_none(), "{error}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_program_refused_after_the_erase_says_the_flash_was_erased() {
    let (flashed, sent, _) = relayed_flash(
        hub(&["wrong-image-on-program"]).await,
        scenario_chip(),
        json!({"erase": true}),
    )
    .await;
    assert!(flashed.is_error(), "{}", flashed.0);
    assert_eq!(sent, ["flash.erase", "flash.program"]);
    assert_eq!(flashed.json()["note"], ERASED_NOTE, "{}", flashed.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_program_that_fails_verify_after_the_erase_says_the_flash_was_erased() {
    let (flashed, sent, _) = relayed_flash(
        hub(&["verify-failed-on-program"]).await,
        scenario_chip(),
        json!({"erase": true}),
    )
    .await;
    assert!(flashed.is_error(), "{}", flashed.0);
    assert_eq!(sent, ["flash.erase", "flash.program"]);
    let error = flashed.json();
    assert_eq!(error["result"]["outcome"], "verify_failed", "{error}");
    assert_eq!(error["note"], ERASED_NOTE, "{error}");
}

/// flash.program params of one relayed flash with extra arguments
async fn program_params(extra: Value) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(&["success"]).await;
    let (_hub, frames, mut mcp) = relay_bench(hub, |url| Mcp::reading(url, &[dir.path()])).await;
    let session = attached(&mut mcp, json!({})).await;
    let mark = frames.mark();
    let flashed = flash(&mut mcp, &session, dir.path(), extra).await;
    assert!(!flashed.is_error(), "{}", flashed.0);
    let mut programs = frames.params_since(mark, "flash.program");
    assert!(mcp.close().await.success());
    assert_eq!(programs.len(), 1, "{programs:?}");
    programs.remove(0)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restore_unwritten_is_sent_only_when_true() {
    let asked = program_params(json!({"restore_unwritten": true})).await;
    assert_eq!(asked["restore_unwritten"], true, "{asked}");
    for extra in [json!({"restore_unwritten": false}), json!({})] {
        let plain = program_params(extra.clone()).await;
        assert!(plain.get("restore_unwritten").is_none(), "{extra}: {plain}");
    }
}

/// Compare of the raw image on a scenario, a difference when asked for:
/// the answer and the flash requests sent
async fn compared(scenario: &str, differs: bool) -> (Value, Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    let image = raw_image(dir.path());
    let (_hub, frames, mut mcp) = relay_bench(hub(&[scenario]).await, |url| {
        Mcp::reading(url, &[dir.path()])
    })
    .await;
    let session = attached(&mut mcp, json!({})).await;
    if differs {
        let outcome = json!("verify_failed");
        frames.answer_with("flash.verify", &session, Value::Null, "outcome", outcome);
    }
    let mark = frames.mark();
    let answer = mcp
        .ok("opi_flash_verify", flash_on(json!(session), &image, None))
        .await;
    let sent = frames.flashes_since(mark);
    assert!(mcp.close().await.success());
    (answer, sent)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_compare_answers_equal_or_different_as_a_result_and_asks_for_no_write() {
    for (differs, outcome) in [(false, "verified"), (true, "verify_failed")] {
        let (answer, sent) = compared("success", differs).await;
        assert_eq!(answer["outcome"], outcome, "{answer}");
        assert!(answer.get("warnings").is_none(), "{answer}");
        assert_eq!(sent, ["flash.verify"], "{outcome}");

        let (answer, _) = compared("verify-runs-algorithm", differs).await;
        assert_eq!(answer["outcome"], outcome, "{answer}");
        let warnings = answer["warnings"].as_array().unwrap();
        assert_eq!(warnings.len(), 1, "{answer}");
        let warning = warnings[0].as_str().unwrap();
        assert!(warning.contains("the core was reset"), "{warning}");
    }
}

/// The step the warning names works in the same session
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_compare_that_warns_a_reset_is_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let image = raw_image(dir.path());
    let (_hub, _frames, mut mcp) = relay_bench(hub(&["verify-runs-algorithm"]).await, |url| {
        Mcp::reading(url, &[dir.path()])
    })
    .await;
    let session = attached(&mut mcp, json!({})).await;
    let answer = mcp
        .ok("opi_flash_verify", flash_on(json!(session), &image, None))
        .await;
    let warning = answer["warnings"][0].as_str().unwrap();
    assert!(warning.contains("reset"), "{warning}");
    mcp.ok("opi_debug_reset", json!({"session_id": session}))
        .await;
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_compare_takes_no_program_option_and_a_raw_image_needs_its_address() {
    let dir = tempfile::tempdir().unwrap();
    let image = raw_image(dir.path());
    let (_hub, frames, mut mcp) = relay_bench(hub(&["success"]).await, |url| {
        Mcp::reading(url, &[dir.path()])
    })
    .await;
    let session = attached(&mut mcp, json!({})).await;
    let compare = flash_on(json!(session), &image, None);
    let mark = frames.mark();
    for option in ["verify", "erase", "restore_unwritten"] {
        let arguments = merged(compare.clone(), &json!({option: true}));
        let refused = mcp.call("opi_flash_verify", arguments).await;
        assert!(refused.is_error(), "{option}: {}", refused.0);
        assert!(refused.text().contains(option), "{}", refused.0);
    }
    let mut bare = compare;
    without(&mut bare, &["base_address"]);
    let refused = mcp.call("opi_flash_verify", bare).await;
    assert!(refused.is_error(), "{}", refused.0);
    assert!(refused.text().contains("base_address"), "{}", refused.0);
    assert_eq!(frames.flashes_since(mark), Vec::<String>::new());
    assert!(mcp.close().await.success());
}
