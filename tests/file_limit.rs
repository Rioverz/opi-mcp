//! Size limits of what one opi-hub request carries, refused unsent

mod common;

use std::fs::File;
use std::path::{Path, PathBuf};

use common::{
    Frames, Mcp, NOTHING_SENT, RAM, ToolResult, assert_argument_refused, attached, flash_on, hub,
    merged, relay_bench, write_on,
};
use opi_hub::HubServerTask;
use opi_protocol::{
    FlashProgramParams, JSONRPC_VERSION, MAX_REQUEST_MESSAGE_BYTES, RpcId, RpcRequest,
    UserFileAcceptance, UserFileCheck,
};
use serde_json::{Value, json};
use tempfile::TempDir;

/// Largest image file, written out, not the formula of the code
const IMAGE_LIMIT: u64 = 12_579_840;
/// Its base64 text
const IMAGE_TEXT_LEN: usize = 16_773_120;
/// Largest memory write, written out as well
const WRITE_LIMIT: usize = 16_384;
/// Large write whose hex digits still fit a stdin line
const LARGE_WRITE: usize = 8_000_000;
/// Longer than any chip name of the catalog
const LONG_TARGET: usize = 256;

/// Server behind the frame relay, its session and the image folder
struct Bench {
    dir: TempDir,
    _hub: HubServerTask,
    frames: Frames,
    mcp: Mcp,
    session: String,
}

async fn bench() -> Bench {
    let dir = tempfile::tempdir().unwrap();
    let (hub, frames, mut mcp) = relay_bench(hub(&["success"]).await, |url| {
        Mcp::reading(url, &[dir.path()])
    })
    .await;
    let session = attached(&mut mcp, json!({})).await;
    Bench {
        dir,
        _hub: hub,
        frames,
        mcp,
        session,
    }
}

/// Raw image of the size, its bytes zero and sparse on disk
fn sized_image(folder: &Path, size: u64) -> PathBuf {
    let path = folder.join("sized.bin");
    File::create(&path).unwrap().set_len(size).unwrap();
    path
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_image_one_byte_over_the_limit_is_refused_unsent_and_control_is_kept() {
    let mut bench = bench().await;
    let image = sized_image(bench.dir.path(), IMAGE_LIMIT + 1);
    for (tool, extra) in [
        ("opi_flash_program", json!({})),
        ("opi_flash_and_run", json!({"timeout_ms": 1_000})),
    ] {
        let mark = bench.frames.mark();
        let arguments = merged(flash_on(json!(bench.session), &image, None), &extra);
        let refused = bench.mcp.call(tool, arguments).await;
        assert_argument_refused(&refused, "path");
        assert_eq!(
            message(&refused),
            format!(
                "argument `path`: the file is 12579841 bytes, \
                 over the 12579840-byte limit{NOTHING_SENT}"
            ),
            "{tool}"
        );
        bench.assert_still_in_control(mark).await;
    }
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_image_of_exactly_the_limit_reaches_the_hub_and_is_flashed() {
    let mut bench = bench().await;
    let image = sized_image(bench.dir.path(), IMAGE_LIMIT);
    let mark = bench.frames.mark();
    let flashed = bench
        .mcp
        .ok(
            "opi_flash_program",
            flash_on(json!(bench.session), &image, None),
        )
        .await;
    assert_eq!(flashed["bytes_written"], IMAGE_LIMIT, "{flashed}");
    let programs = bench.frames.params_since(mark, "flash.program");
    assert_eq!(programs.len(), 1);
    let text = programs[0]["image"].as_str().unwrap();
    assert_eq!(text.len(), IMAGE_TEXT_LEN);
    bench.assert_connection_kept(mark);
    assert!(bench.mcp.close().await.success());
}

/// Every member as long as it gets, encoded as opi-client encodes it
#[test]
fn the_longest_flash_request_at_the_image_limit_fits_one_message() {
    let params = FlashProgramParams {
        session_id: serde_json::from_value(json!("sess-0123456789abcdef0123456789abcdef")).unwrap(),
        client_id: Some("opi-mcp".to_owned()),
        format: opi_protocol::ImageFormat::Raw,
        image: Some(vec![0xff; usize::try_from(IMAGE_LIMIT).unwrap()]),
        upload: None,
        base_address: Some(u64::MAX),
        verify: Some(false),
        accept_failed_checks: Some(UserFileAcceptance {
            target: "T".repeat(LONG_TARGET),
            checks: UserFileCheck::ALL.to_vec(),
        }),
    };
    let request = RpcRequest {
        jsonrpc: JSONRPC_VERSION.to_owned(),
        id: RpcId::Number(i64::MAX),
        method: "flash.program".to_owned(),
        params: Some(serde_json::to_value(params).unwrap()),
        start_within_ms: Some(u64::MAX),
    };
    let length = serde_json::to_string(&request).unwrap().len();
    assert!(length > IMAGE_TEXT_LEN, "{length}");
    assert!(length <= MAX_REQUEST_MESSAGE_BYTES, "{length}");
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
        ("opi_flash_program", "about 12 MiB"),
        ("opi_flash_and_run", "about 12 MiB"),
        ("opi_memory_write", "at most 16384 bytes"),
    ] {
        let tool = common::tool_named(&tools, tool);
        let description = tool["description"].as_str().unwrap();
        assert!(description.contains(stated), "{description}");
        assert!(!description.contains("64 MiB"), "{description}");
    }
    assert!(bench.mcp.close().await.success());
}
