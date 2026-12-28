//! Flash options an agent may give, what is sent and what is refused

mod common;

use std::path::{Path, PathBuf};

use common::{
    FLASH, Mcp, TOOLS, ToolResult, assert_argument_refused, attached, flash_on, hub, merged,
    raw_image, relay_bench, rtt_rig_reading, tool_named,
};
use serde_json::{Value, json};

const PROGRAM: &str = "opi_flash_program";
const RUN: &str = "opi_flash_and_run";
/// Wire members of the options, each left out unless asked for
const OPTIONS: [&str; 4] = [
    "preverify",
    "disable_double_buffering",
    "skip_sections",
    "reset",
];

fn raw_flash(session: &str, folder: &Path, extra: &Value) -> Value {
    let mut arguments = flash_on(json!(session), &raw_image(folder), None);
    arguments["base_address"] = json!(format!("{FLASH:#010x}"));
    merged(arguments, extra)
}

/// Write an ELF image into the folder, its path; only the magic is read before a request goes out
fn elf_image(folder: &Path) -> PathBuf {
    let path = folder.join("image.elf");
    let mut bytes = b"\x7fELF".to_vec();
    bytes.resize(64, 0);
    std::fs::write(&path, bytes).unwrap();
    path
}

fn elf_flash(session: &str, folder: &Path, extra: &Value) -> Value {
    let arguments = json!({"session_id": session, "path": elf_image(folder), "format": "elf"});
    merged(arguments, extra)
}

/// Answer of one raw flash with extra arguments, and the program params sent
async fn flashed(extra: &Value) -> (ToolResult, Vec<Value>) {
    flashed_as(raw_flash, extra).await
}

/// Answer of one flash of the image the arguments name, and the program params sent
async fn flashed_as(
    image: fn(&str, &Path, &Value) -> Value,
    extra: &Value,
) -> (ToolResult, Vec<Value>) {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(&["success"]).await;
    let (_hub, frames, mut mcp) = relay_bench(hub, |url| Mcp::reading(url, &[dir.path()])).await;
    let session = attached(&mut mcp, json!({})).await;
    let mark = frames.mark();
    let result = mcp.call(PROGRAM, image(&session, dir.path(), extra)).await;
    let sent = frames.flashes_since(mark);
    let programs = frames.params_since(mark, "flash.program");
    assert_eq!(sent.len(), programs.len(), "{sent:?}");
    assert!(mcp.close().await.success());
    (result, programs)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_option_is_sent_as_given_and_left_out_without_it() {
    let cases = [
        (json!({}), None),
        (json!({"preverify": true}), Some("preverify")),
        (
            json!({"disable_double_buffering": true}),
            Some("disable_double_buffering"),
        ),
        (json!({"reset": "halt"}), Some("reset")),
    ];
    for (extra, given) in cases {
        let (result, programs) = flashed(&extra).await;
        assert!(!result.is_error(), "{extra}: {}", result.0);
        let [program] = &programs[..] else {
            panic!("{extra}: {programs:?}");
        };
        for option in OPTIONS {
            let want = (given == Some(option)).then(|| &extra[option]);
            assert_eq!(program.get(option), want, "{extra}: {program}");
        }
        assert!(program.get("chip_erase").is_none(), "{program}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skipped_sections_are_sent_by_name_in_order() {
    let extra = json!({"skip_sections": [".ext", ".pad"]});
    let (_, programs) = flashed_as(elf_flash, &extra).await;
    assert_eq!(programs.len(), 1, "{programs:?}");
    assert_eq!(programs[0]["skip_sections"], extra["skip_sections"]);
}

/// One Intel HEX data record of four bytes and the end record
const HEX_IMAGE: &str = ":0400000001020304F2\n:00000001FF\n";

/// A hex or raw image has no sections: `skip_sections` is refused before anything is erased or written
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skipped_sections_of_a_hex_or_raw_image_are_refused_and_nothing_is_sent() {
    let dir = tempfile::tempdir().unwrap();
    let hex = dir.path().join("image.hex");
    std::fs::write(&hex, HEX_IMAGE).unwrap();
    let hub = hub(&["success"]).await;
    let (_hub, frames, mut mcp) = relay_bench(hub, |url| Mcp::reading(url, &[dir.path()])).await;
    let session = attached(&mut mcp, json!({})).await;
    let skip = json!({"skip_sections": [".ext"]});
    let raw = raw_flash(&session, dir.path(), &skip);
    let hex = merged(
        json!({"session_id": session, "path": hex, "format": "hex"}),
        &skip,
    );
    for arguments in [raw, hex] {
        for erase in [false, true] {
            let arguments = merged(arguments.clone(), &json!({"erase": erase}));
            let mark = frames.mark();
            let result = mcp.call(PROGRAM, arguments.clone()).await;
            assert_argument_refused(&result, "skip_sections");
            let sent = frames.since(mark);
            assert!(sent.is_empty(), "{arguments}: {sent:?}");
        }
    }
    assert!(mcp.close().await.success());
}

/// A compare of an ELF image sends the sections to skip by name, in order
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_verify_sends_the_skipped_sections_by_name_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let elf = elf_image(dir.path());
    let hub = hub(&["success"]).await;
    let (_hub, frames, mut mcp) = relay_bench(hub, |url| Mcp::reading(url, &[dir.path()])).await;
    let session = attached(&mut mcp, json!({})).await;
    let skip = json!([".ext", ".pad"]);
    let mark = frames.mark();
    let arguments =
        json!({"session_id": session, "path": elf, "format": "elf", "skip_sections": skip});
    let _ = mcp.call("opi_flash_verify", arguments).await;
    let verifies = frames.params_since(mark, "flash.verify");
    assert_eq!(verifies.len(), 1, "{:?}", frames.since(mark));
    assert_eq!(verifies[0]["skip_sections"], skip, "{}", verifies[0]);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chip_erase_and_an_unknown_reset_are_refused_and_nothing_is_flashed() {
    for (extra, named) in [
        (json!({"chip_erase": true}), "chip_erase"),
        (json!({"erase_all": true}), "erase_all"),
        (json!({"reset": "none"}), "none"),
    ] {
        let (result, programs) = flashed(&extra).await;
        assert!(result.is_error(), "{extra}: {}", result.0);
        assert!(result.text().contains(named), "{extra}: {}", result.0);
        assert!(programs.is_empty(), "{extra}: {programs:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flash_and_run_refuses_a_reset_and_sends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rtt_rig_reading(&["rtt"], &[dir.path()]).await;
    let mark = rig.frames.mark();
    let extra = json!({"timeout_ms": 1000, "reset": "halt"});
    let result = rig
        .mcp
        .call(RUN, raw_flash(&rig.session, dir.path(), &extra))
        .await;
    assert_argument_refused(&result, "reset");
    let sent = rig.frames.since(mark);
    assert!(sent.is_empty(), "{sent:?}");
    assert!(rig.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_listed_tools_offer_the_options_and_no_whole_chip_erase() {
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::at(&common::url(&hub));
    mcp.initialize().await;
    let tools = mcp.tools().await;
    let offered = &tool_named(&tools, PROGRAM)["inputSchema"]["properties"];
    for option in OPTIONS {
        let about = offered[option]["description"].as_str();
        assert!(about.is_some_and(|text| !text.is_empty()), "{option}");
    }
    let run = &tool_named(&tools, RUN)["inputSchema"]["properties"];
    assert!(run.get("reset").is_none(), "{run}");
    for name in TOOLS {
        let input = &tool_named(&tools, name)["inputSchema"]["properties"];
        for never in ["chip_erase", "erase_all"] {
            assert!(input.get(never).is_none(), "{name}: {input}");
        }
        assert!(!name.contains("erase"), "{name}");
    }
    assert!(mcp.close().await.success());
}
