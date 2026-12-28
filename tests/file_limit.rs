//! Size limits of what one opi-hub request carries, refused unsent

mod common;

use std::path::{Path, PathBuf};

use common::{
    Frames, Mcp, NOTHING_SENT, RAM, ToolResult, assert_argument_refused, attached, count, flash_on,
    hub, merged, relay_bench, rtt_hub, write_on,
};
use opi_hub::HubServerTask;
use opi_protocol::{UPLOAD_PIECE_BYTES, UploadAppendParams};
use serde_json::{Value, json};
use tempfile::TempDir;

/// The image limit before uploads (one request), written out; a file one byte over it now goes in pieces
const OLD_IMAGE_LIMIT: usize = 12_579_840;
/// Largest memory write, written out as well
const WRITE_LIMIT: usize = 16_384;
/// Large write whose hex digits still fit a stdin line
const LARGE_WRITE: usize = 8_000_000;

/// Server behind the frame relay, its session and the image folder
struct Bench {
    dir: TempDir,
    _hub: HubServerTask,
    frames: Frames,
    mcp: Mcp,
    session: String,
}

async fn bench() -> Bench {
    bench_on(hub(&["success"]).await).await
}

/// Bench on the given hub
async fn bench_on(hub: HubServerTask) -> Bench {
    let dir = tempfile::tempdir().unwrap();
    let (hub, frames, mut mcp) = relay_bench(hub, |url| Mcp::reading(url, &[dir.path()])).await;
    let session = attached(&mut mcp, json!({})).await;
    Bench {
        dir,
        _hub: hub,
        frames,
        mcp,
        session,
    }
}

/// Raw image of the size whose bytes differ piece to piece, and the bytes
fn patterned_image(folder: &Path, size: usize) -> (PathBuf, Vec<u8>) {
    let path = folder.join("patterned.bin");
    // 251 is prime, so no piece of 1 MiB repeats the one before
    let bytes: Vec<u8> = (0..size)
        .map(|at| u8::try_from(at % 251).unwrap())
        .collect();
    std::fs::write(&path, &bytes).unwrap();
    (path, bytes)
}

fn hex_of(bytes: usize) -> String {
    "5a".repeat(bytes)
}

impl Bench {
    fn write(&self, bytes: usize) -> Value {
        merged(
            write_on(json!(self.session), None),
            &json!({"address": RAM, "data": hex_of(bytes)}),
        )
    }

    /// The refused call sent no change, and the next change just works
    async fn assert_still_in_control(&mut self, mark: usize) {
        let sent = self.frames.since(mark);
        assert!(
            !sent
                .iter()
                .any(|method| method.starts_with("flash.") || method == "debug.write_memory"),
            "{sent:?}"
        );
        let written = self.mcp.ok("opi_memory_write", self.write(4)).await;
        assert_eq!(written["ok"], true, "{written}");
        let sent = self.frames.since(mark);
        assert!(
            sent.iter().any(|method| method == "debug.write_memory"),
            "{sent:?}"
        );
        self.assert_connection_kept(mark);
    }

    /// A new connection negotiates first, a takeover acquires
    fn assert_connection_kept(&self, mark: usize) {
        let sent = self.frames.since(mark);
        for method in ["hub.negotiate", "session.attach", "session.acquire_control"] {
            assert!(
                !sent.iter().any(|sent| sent == method),
                "{method}: {sent:?}"
            );
        }
        assert_eq!(self.frames.open(), 1);
    }
}

fn message(result: &ToolResult) -> String {
    result.json()["message"].as_str().unwrap().to_owned()
}

/// Over the old one-request limit, both flash tools send the image to a real opi-hub
/// by upload, in ordered pieces that rebuild the file, name the upload in `flash.program`, and discard it after
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_image_over_the_old_limit_goes_up_in_pieces_is_flashed_and_discarded() {
    // The rtt scenario has an RTT block, so opi_flash_and_run's read after the flash succeeds too
    let mut bench = bench_on(rtt_hub(&["rtt"]).await).await;
    let (image, bytes) = patterned_image(bench.dir.path(), OLD_IMAGE_LIMIT + 1);
    for (tool, extra) in [
        ("opi_flash_program", json!({})),
        ("opi_flash_and_run", json!({"timeout_ms": 1_000})),
    ] {
        let mark = bench.frames.mark();
        let arguments = merged(flash_on(json!(bench.session), &image, None), &extra);
        let flashed = bench.mcp.call(tool, arguments).await;
        assert!(!flashed.is_error(), "{tool}: {}", flashed.0);

        let sent = bench.frames.since(mark);
        let at = |method: &str| sent.iter().position(|sent| sent == method);
        let (created, program, discarded) = (
            at("upload.create"),
            at("flash.program"),
            at("upload.discard"),
        );
        assert!(
            created.is_some() && created < program && program < discarded,
            "{tool}: {sent:?}"
        );
        assert_eq!(
            sent.iter().filter(|sent| *sent == "upload.create").count(),
            1,
            "{tool}: {sent:?}"
        );

        let pieces: Vec<UploadAppendParams> = bench
            .frames
            .params_since(mark, "upload.append")
            .into_iter()
            .map(|params| serde_json::from_value(params).unwrap())
            .collect();
        assert_eq!(
            pieces.len(),
            (OLD_IMAGE_LIMIT + 1).div_ceil(UPLOAD_PIECE_BYTES),
            "{tool}"
        );
        let upload = pieces[0].upload_id;
        let mut rebuilt = Vec::new();
        for piece in &pieces {
            assert_eq!(piece.upload_id, upload, "{tool}");
            assert_eq!(piece.offset, rebuilt.len() as u64, "{tool}");
            assert!(piece.data.len() <= UPLOAD_PIECE_BYTES, "{tool}");
            rebuilt.extend_from_slice(&piece.data);
        }
        assert!(
            rebuilt == bytes,
            "{tool}: the pieces do not rebuild the file"
        );

        let programs = bench.frames.params_since(mark, "flash.program");
        assert_eq!(programs.len(), 1, "{tool}");
        assert_eq!(
            programs[0]["upload"],
            json!(upload.0),
            "{tool}: {}",
            programs[0]
        );
        assert!(
            programs[0].get("image").is_none(),
            "{tool}: the image went inline too"
        );
        let discards = bench.frames.params_since(mark, "upload.discard");
        assert_eq!(discards.len(), 1, "{tool}");
        assert_eq!(discards[0]["upload_id"], json!(upload.0), "{tool}");
        // The scripted worker reports the staged file's length
        let report = flashed.json();
        let written = report
            .get("bytes_written")
            .or_else(|| report.pointer("/flash/bytes_written"));
        assert_eq!(
            written,
            Some(&json!(OLD_IMAGE_LIMIT + 1)),
            "{tool}: {report}"
        );
        if tool == "opi_flash_program" {
            bench.assert_connection_kept(mark);
        } else {
            // opi_flash_and_run's RTT reader has its own connection, made before the flash; the
            // upload and the flash stay on the first one
            let (before_read, after) = sent.split_at(discarded.unwrap());
            assert_eq!(count(before_read, "hub.negotiate"), 1, "{tool}: {sent:?}");
            assert_eq!(count(after, "hub.negotiate"), 0, "{tool}: {sent:?}");
            for method in ["session.attach", "session.acquire_control"] {
                assert_eq!(count(before_read, method), 0, "{tool}: {method}: {sent:?}");
            }
        }
    }
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_memory_write_of_one_block_is_sent_and_one_byte_more_is_refused_unsent() {
    let mut bench = bench().await;
    let mark = bench.frames.mark();
    let written = bench
        .mcp
        .ok("opi_memory_write", bench.write(WRITE_LIMIT))
        .await;
    assert_eq!(written["ok"], true, "{written}");
    let sent = bench.frames.params_since(mark, "debug.write_memory");
    assert_eq!(sent.len(), 1);

    let mark = bench.frames.mark();
    let refused = bench
        .mcp
        .call("opi_memory_write", bench.write(WRITE_LIMIT + 1))
        .await;
    assert_argument_refused(&refused, "data");
    let text = message(&refused);
    for part in ["argument `data`: ", "16385", "16384", NOTHING_SENT] {
        assert!(text.contains(part), "{part:?} not in {text:?}");
    }
    assert!(bench.frames.since(mark).is_empty());
    bench.assert_still_in_control(mark).await;
    assert!(bench.mcp.close().await.success());
}

/// Near the most hex digits one stdin line of 16 MiB carries
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_largest_write_stdin_carries_is_refused_and_keeps_the_connection() {
    let mut bench = bench().await;
    let mark = bench.frames.mark();
    let refused = bench
        .mcp
        .call("opi_memory_write", bench.write(LARGE_WRITE))
        .await;
    assert_argument_refused(&refused, "data");
    bench.assert_still_in_control(mark).await;
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_descriptions_state_the_limits_and_no_old_one() {
    let mut bench = bench().await;
    let tools = bench.mcp.tools().await;
    for (tool, stated) in [
        ("opi_flash_program", None),
        ("opi_flash_and_run", None),
        ("opi_memory_write", Some("at most 16384 bytes")),
    ] {
        let tool = common::tool_named(&tools, tool);
        let description = tool["description"].as_str().unwrap();
        if let Some(stated) = stated {
            assert!(description.contains(stated), "{description}");
        }
        // The image limit went with uploads; neither old text is left
        for old in ["64 MiB", "about 12 MiB"] {
            assert!(!description.contains(old), "{description}");
        }
    }
    assert!(bench.mcp.close().await.success());
}
