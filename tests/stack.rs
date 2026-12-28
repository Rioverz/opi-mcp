//! Call stack of the halted core, the ELF loaded on each call that names it

mod common;

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::time::Instant;

use common::{
    ANSWER_BOUND, FLASH, Frames, HALTED, HOLD_CHANGE, Mcp, NOTHING_SENT, POLL, QUIET, READ_WAIT_MS,
    ToolResult, assert_argument_refused, attached, client, commands, count, dead_url, firmware,
    flash_on, id, is_busy, logged_hub, output_schemas, raw_image, refused, relay_bench,
    scripted_session, tool_named, unanswered, unowned_session, until_unheld, url,
};
use opi_client::Client;
use opi_hub::HubServerTask;
use opi_protocol::{EraseToken, ErrorCode, FlashRegion, ImageFormat, SessionId};
use serde_json::{Value, json};
use tempfile::TempDir;

const TOOL: &str = "opi_debug_stack_trace";
const LOAD: &str = "debug.load_debug_info";
const WALK: &str = "debug.stack_trace";
/// One piece of an upload
const APPEND: &str = "upload.append";
/// Worker log names of the same two
const LOADED: &str = "load_debug_info";
const WALKED: &str = "stack_trace";
/// Refusal of a walk without elf after a flash or lost events, and its step
const REFLASHED: &str = "a flash by any client, or lost hub events that may hide one, came since \
     this session last loaded debug info, which may be of the old image; no stack is given";
const REFLASHED_STEP: &str = "call this tool again with elf, the ELF you flashed, or, while \
     another client holds control, have that client load it, then call this tool again \
     without elf";
/// Step of a read-only server whose walk needs a load
const NEEDS_LOAD: &str = "this server runs read-only (--read-only) and loads no ELF: a client that \
     may load must load it (opi stack --elf, or this tool on a server without --read-only), then \
     call this tool again without elf";
const FLASH_PROGRAM: &str = "flash.program";
/// Largest ELF the server reads, written out, not the formula of the code
const ELF_LIMIT: u64 = 268_435_456;
/// Two probes whose cores halt by themselves
const TWO_HALTED: [&str; 5] = [
    "success",
    "--scripted-probes",
    "success,success",
    "--self-halt",
    "breakpoint",
];

/// Server behind the frame relay, reading one folder with two ELF files
struct Bench {
    dir: TempDir,
    _logs: TempDir,
    log: PathBuf,
    hub: HubServerTask,
    frames: Frames,
    mcp: Mcp,
    elf: String,
    other_elf: String,
}

fn put(folder: &Path, name: &str, bytes: &[u8]) -> String {
    let path = folder.join(name);
    std::fs::write(&path, bytes).unwrap();
    path.to_str().unwrap().to_owned()
}

/// Firmware with one more byte, so another file of the same kind
fn rebuilt() -> Vec<u8> {
    let mut bytes = firmware();
    bytes.push(0);
    bytes
}

/// ELF of the size, sparse after its first bytes
fn sized_elf(folder: &Path, size: u64) -> String {
    let path = put(folder, "sized.elf", &firmware());
    let file = OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(size).unwrap();
    path
}

async fn bench_with(args: &[&str], max_restarts: u32, options: &[&str]) -> Bench {
    let dir = tempfile::tempdir().unwrap();
    let elf = put(dir.path(), "firmware.elf", &firmware());
    let other_elf = put(dir.path(), "other.elf", &rebuilt());
    let (logs, log, hub) = logged_hub(args, max_restarts).await;
    let (hub, frames, mcp) = relay_bench(hub, |url| {
        let folder = dir.path().to_str().unwrap();
        let mut given = vec!["--hub", url, "--allow-read", folder];
        given.extend_from_slice(options);
        Mcp::start(&given, &[])
    })
    .await;
    Bench {
        dir,
        _logs: logs,
        log,
        hub,
        frames,
        mcp,
        elf,
        other_elf,
    }
}

async fn bench(args: &[&str]) -> Bench {
    bench_with(args, 0, &[]).await
}

/// Bench on a core that halted by itself, the server in control
async fn halted() -> (Bench, String) {
    let mut bench = bench(&HALTED).await;
    let session = attached(&mut bench.mcp, json!({})).await;
    (bench, session)
}

/// Bench on a halted core whose session nobody controls
async fn unheld() -> (Bench, SessionId) {
    let mut bench = bench(&HALTED).await;
    let session = unowned_session(&url(&bench.hub)).await;
    until_unheld(&mut bench.mcp, session).await;
    (bench, session)
}

impl Bench {
    async fn walk(&mut self, session: &str) -> Value {
        self.mcp.ok(TOOL, json!({"session_id": session})).await
    }

    async fn walk_with(&mut self, session: &str, elf: &str) -> Value {
        let arguments = json!({"session_id": session, "elf": elf});
        self.mcp.ok(TOOL, arguments).await
    }

    async fn failed(&mut self, arguments: Value) -> ToolResult {
        let result = self.mcp.call(TOOL, arguments).await;
        assert!(result.is_error(), "{}", result.0);
        result
    }

    /// Loads and walks the worker got so far
    fn worker_calls(&self) -> (usize, usize) {
        (commands(&self.log, LOADED), commands(&self.log, WALKED))
    }

    /// Loads and walks sent from the mark on, in order
    fn stack_calls(&self, mark: usize) -> Vec<String> {
        let mut sent = self.frames.since(mark);
        sent.retain(|method| method == LOAD || method == WALK);
        sent
    }

    /// The tool never halts, runs, steps or resets the core
    fn assert_core_left_alone(&self) {
        for command in ["halt", "run", "step", "reset", "reset_halt"] {
            assert_eq!(commands(&self.log, command), 0, "{command}");
        }
    }

    /// Walks without elf until one is refused, as a hub event may come late
    async fn until_refused(&mut self, session: &str) -> Value {
        let start = Instant::now();
        loop {
            let result = self.mcp.call(TOOL, json!({"session_id": session})).await;
            if result.is_error() {
                return result.json();
            }
            assert!(
                start.elapsed() < ANSWER_BOUND,
                "never refused: {}",
                result.0
            );
            tokio::time::sleep(POLL).await;
        }
    }

    /// Walks without elf until one runs, as a hub event may come late
    async fn until_walked(&mut self, session: &str) -> Value {
        let start = Instant::now();
        loop {
            let result = self.mcp.call(TOOL, json!({"session_id": session})).await;
            if !result.is_error() {
                return result.json();
            }
            assert!(start.elapsed() < ANSWER_BOUND, "never walked: {}", result.0);
            tokio::time::sleep(POLL).await;
        }
    }

    async fn other(&self) -> Client {
        client(&url(&self.hub), "other").await
    }

    async fn close(self) {
        assert!(self.mcp.close().await.success());
    }
}

/// The scripted worker's three frames, as the tool answers them
fn frames() -> [Value; 3] {
    [
        json!({
            "function": "scripted_leaf",
            "pc": "0x08000140",
            "inlined": false,
            "location": {"file": "src/main.rs", "line": 12, "column": 5},
        }),
        json!({
            "function": "scripted_inline",
            "pc": "0x08000120",
            "inlined": true,
            "location": {"file": "src/main.rs", "line": 20},
        }),
        json!({"function": "scripted_main", "pc": "0x08000100", "inlined": false}),
    ]
}

fn stack(loaded: bool) -> Value {
    json!({"frames": frames(), "truncated": false, "ended_on_error": false, "loaded": loaded})
}

/// Failure is the hub's refusal with this worker code
fn assert_worker_refusal(failure: &Value, code: &str) {
    assert_eq!(failure["code"], ErrorCode::InvalidState.code(), "{failure}");
    assert_eq!(failure["data"]["code"], code, "{failure}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_call_with_an_elf_loads_it_and_one_without_walks_the_loaded_one() {
    let (mut bench, session) = halted().await;
    let elf = bench.elf.clone();
    let mark = bench.frames.mark();
    assert_eq!(bench.walk_with(&session, &elf).await, stack(true));
    assert_eq!(bench.walk_with(&session, &elf).await, stack(true));
    assert_eq!(bench.stack_calls(mark), [LOAD, WALK, LOAD, WALK]);

    let mark = bench.frames.mark();
    assert_eq!(bench.walk(&session).await, stack(false));
    assert_eq!(bench.frames.since(mark), [WALK]);
    let walks = bench.frames.params_since(mark, WALK);
    assert!(walks[0].get("max_frames").is_none(), "{walks:?}");
    assert_eq!(bench.worker_calls(), (2, 3));
    bench.assert_core_left_alone();
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn max_frames_cuts_the_stack_and_truncated_says_so() {
    let (mut bench, session) = halted().await;
    let elf = bench.elf.clone();
    bench.walk_with(&session, &elf).await;
    for (max_frames, len, truncated) in [
        (1, 1, true),
        (2, 2, true),
        (3, 3, true),
        (4, 3, false),
        (256, 3, false),
    ] {
        let mark = bench.frames.mark();
        let arguments = json!({"session_id": session, "max_frames": max_frames});
        let answer = bench.mcp.ok(TOOL, arguments).await;
        assert_eq!(answer["frames"], json!(frames()[..len]), "{max_frames}");
        assert_eq!(answer["truncated"], truncated, "{max_frames}: {answer}");
        let walks = bench.frames.params_since(mark, WALK);
        assert_eq!(walks.len(), 1);
        assert_eq!(walks[0]["max_frames"], max_frames);
    }
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_argument_is_named_and_never_sent() {
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;
    for bad in [json!(0), json!(257), json!(-1), json!(1.5), json!("3")] {
        let arguments = json!({"max_frames": bad});
        refused(&mut mcp, TOOL, arguments, "max_frames", NOTHING_SENT).await;
    }
    let old = json!({"path": "firmware.elf"});
    refused(&mut mcp, TOOL, old, "path", "unknown field").await;
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_that_is_no_elf_fails_with_no_walk_and_the_earlier_one_stays() {
    let (mut bench, session) = halted().await;
    let elf = bench.elf.clone();
    bench.walk_with(&session, &elf).await;
    let text = put(bench.dir.path(), "notes.elf", b"no ELF file");
    let mark = bench.frames.mark();
    bench
        .failed(json!({"session_id": session, "elf": text}))
        .await;
    assert_eq!(count(&bench.frames.since(mark), WALK), 0);
    assert_eq!(bench.walk(&session).await, stack(false));
    bench.close().await;
}

/// The hub itself refuses this load, whatever the server checks first
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_load_refused_for_another_controller_says_so_and_a_walk_still_runs() {
    let (mut bench, session) = unheld().await;
    let named = id(session);
    let (elf, other_elf) = (bench.elf.clone(), bench.other_elf.clone());
    assert_eq!(bench.walk_with(&named, &elf).await, stack(true));
    let other = bench.other().await;
    other.session(session).acquire_control().await.unwrap();

    let mark = bench.frames.mark();
    let failure = bench
        .failed(json!({"session_id": named, "elf": other_elf}))
        .await
        .json();
    assert_eq!(failure["code"], ErrorCode::NoController.code(), "{failure}");
    assert_eq!(failure["action"], "acquire_control", "{failure}");
    assert!(failure["next_step"].is_string(), "{failure}");
    assert_eq!(bench.stack_calls(mark), [LOAD]);
    assert_eq!(commands(&bench.log, LOADED), 1);
    // A walk needs no control
    assert_eq!(bench.walk(&named).await, stack(false));
    other.close().await;
    bench.close().await;
}

/// A call with elf loads, whatever another client loaded
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_another_clients_load_a_call_with_an_elf_loads_again() {
    let (mut bench, session) = unheld().await;
    let named = id(session);
    let elf = bench.elf.clone();
    assert_eq!(bench.walk_with(&named, &elf).await, stack(true));
    let other = bench.other().await;
    let held = other.session(session);
    held.acquire_control().await.unwrap();
    held.load_debug_info(&rebuilt()).await.unwrap();
    other.close().await;
    until_unheld(&mut bench.mcp, session).await;

    let mark = bench.frames.mark();
    assert_eq!(bench.walk_with(&named, &elf).await, stack(true));
    assert_eq!(bench.stack_calls(mark), [LOAD, WALK]);
    assert_eq!(commands(&bench.log, LOADED), 3);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_with_an_elf_takes_no_control() {
    const ACQUIRE: &str = "session.acquire_control";
    let (mut bench, session) = unheld().await;
    let elf = bench.elf.clone();
    let mark = bench.frames.mark();
    assert_eq!(bench.walk_with(&id(session), &elf).await, stack(true));
    assert_eq!(bench.walk(&id(session)).await, stack(false));
    assert_eq!(bench.mcp.ok(TOOL, json!({})).await, stack(false));
    assert_eq!(bench.mcp.ok(TOOL, json!({"elf": elf})).await, stack(true));
    assert_eq!(count(&bench.frames.since(mark), ACQUIRE), 0);
    // Nobody holds the session, so another client takes it
    let other = bench.other().await;
    other.session(session).acquire_control().await.unwrap();
    other.close().await;
    bench.close().await;
}

/// A walk refused after a flash or lost events
fn assert_reflashed(failure: &Value) {
    assert_eq!(failure["action"], "fix_request", "{failure}");
    assert_eq!(failure["target_state_uncertain"], false, "{failure}");
    assert_eq!(failure["message"], REFLASHED, "{failure}");
    assert_eq!(failure["next_step"], REFLASHED_STEP, "{failure}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_this_servers_flash_a_walk_without_an_elf_is_refused_until_one_is_loaded() {
    let (mut bench, session) = halted().await;
    let elf = bench.elf.clone();
    let image = raw_image(bench.dir.path());
    bench.walk_with(&session, &elf).await;
    let flash = flash_on(json!(session), &image, None);
    bench.mcp.ok("opi_flash_program", flash).await;

    let mark = bench.frames.mark();
    for _ in 0..2 {
        let failure = bench.failed(json!({"session_id": session})).await.json();
        assert_reflashed(&failure);
    }
    assert_eq!(bench.frames.since(mark), Vec::<String>::new());
    assert_eq!(bench.walk_with(&session, &elf).await, stack(true));
    assert_eq!(bench.walk(&session).await, stack(false));
    bench.close().await;
}

/// A compare writes nothing, so the loaded debug info still fits
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_compare_a_walk_without_an_elf_still_runs() {
    let (mut bench, session) = halted().await;
    let elf = bench.elf.clone();
    let image = raw_image(bench.dir.path());
    bench.walk_with(&session, &elf).await;
    let compare = flash_on(json!(session), &image, None);
    bench.mcp.ok("opi_flash_verify", compare).await;
    assert_eq!(bench.walk(&session).await, stack(false));
    bench.close().await;
}

/// A flash cut off after its image went up counts; its outcome unknown,
/// a walk with elf still runs, as it changes nothing
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flash_that_failed_after_its_image_went_up_refuses_a_walk_without_an_elf() {
    let (mut bench, session) = halted().await;
    let elf = bench.elf.clone();
    let image = raw_image(bench.dir.path());
    bench.walk_with(&session, &elf).await;
    bench.frames.drop_on("flash.program", &session);
    let flash = flash_on(json!(session), &image, None);
    let flashed = bench.mcp.call("opi_flash_program", flash).await;
    assert!(flashed.is_error(), "{}", flashed.0);
    assert_eq!(
        flashed.json()["target_state_uncertain"],
        true,
        "{}",
        flashed.0
    );

    let failure = bench.failed(json!({"session_id": session})).await.json();
    assert_reflashed(&failure);
    assert_eq!(bench.walk_with(&session, &elf).await, stack(true));
    bench.close().await;
}

/// The flash's own answer marks it, before any hub event comes
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_own_flash_refuses_a_walk_without_an_elf_before_its_events_come() {
    let (mut bench, session) = halted().await;
    let elf = bench.elf.clone();
    let image = raw_image(bench.dir.path());
    assert_eq!(bench.walk_with(&session, &elf).await, stack(true));
    bench.frames.hold_notices(ANSWER_BOUND);
    let flash = flash_on(json!(session), &image, None);
    bench.mcp.ok("opi_flash_program", flash).await;

    let failure = bench.failed(json!({"session_id": session})).await.json();
    assert_reflashed(&failure);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flash_on_one_session_leaves_the_other_walking() {
    let mut bench = bench(&TWO_HALTED).await;
    let probes = bench.mcp.ok("opi_probe_list", json!({})).await;
    let probes: Vec<Value> = probes["probes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|probe| probe["selector"].clone())
        .collect();
    assert_eq!(probes.len(), 2);
    let elf = bench.elf.clone();
    let mut sessions = Vec::new();
    for probe in probes {
        let session = attached(&mut bench.mcp, json!({"probe": probe})).await;
        assert_eq!(bench.walk_with(&session, &elf).await, stack(true));
        sessions.push(session);
    }
    let image = raw_image(bench.dir.path());
    let flash = flash_on(json!(sessions[0]), &image, None);
    bench.mcp.ok("opi_flash_program", flash).await;

    let failure = bench
        .failed(json!({"session_id": sessions[0]}))
        .await
        .json();
    assert_reflashed(&failure);
    assert_eq!(bench.walk(&sessions[1]).await, stack(false));
    bench.close().await;
}

/// The hub refuses a flash of a client without control before it runs
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flash_the_hub_refused_leaves_a_walk_without_an_elf_running() {
    let (mut bench, session) = unheld().await;
    let named = id(session);
    let elf = bench.elf.clone();
    assert_eq!(bench.walk_with(&named, &elf).await, stack(true));
    let other = bench.other().await;
    other.session(session).acquire_control().await.unwrap();

    let mark = bench.frames.mark();
    let image = raw_image(bench.dir.path());
    let flash = flash_on(json!(named), &image, None);
    let flashed = bench.mcp.call("opi_flash_program", flash).await;
    assert!(flashed.is_error(), "{}", flashed.0);
    assert_eq!(count(&bench.frames.since(mark), FLASH_PROGRAM), 1);
    tokio::time::sleep(QUIET).await;
    assert_eq!(bench.walk(&named).await, stack(false));
    other.close().await;
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_clients_erase_refuses_a_walk_without_an_elf() {
    let (mut bench, session) = unheld().await;
    let named = id(session);
    let elf = bench.elf.clone();
    assert_eq!(bench.walk_with(&named, &elf).await, stack(true));
    let other = bench.other().await;
    let held = other.session(session);
    held.acquire_control().await.unwrap();
    let status = held.status().await.unwrap();
    let token = EraseToken::for_target(status.target.as_ref().unwrap(), FlashRegion::Main);
    held.erase(FlashRegion::Main, Some(token)).await.unwrap();

    let failure = bench.until_refused(&named).await;
    assert_reflashed(&failure);
    other.close().await;
    bench.close().await;
}

/// The hub's error after the flash ran leaves the mark to its Issued event
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_own_flash_answered_with_an_error_after_it_ran_refuses_a_walk_without_an_elf() {
    let mut bench = bench(&["uncertain-on-flash", "--self-halt", "breakpoint"]).await;
    let session = attached(&mut bench.mcp, json!({})).await;
    let elf = bench.elf.clone();
    assert_eq!(bench.walk_with(&session, &elf).await, stack(true));
    let image = raw_image(bench.dir.path());
    let flash = flash_on(json!(session), &image, None);
    let flashed = bench.mcp.call("opi_flash_program", flash).await;
    assert!(flashed.is_error(), "{}", flashed.0);

    let failure = bench.until_refused(&session).await;
    assert_reflashed(&failure);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flash_through_flash_and_run_refuses_a_walk_without_an_elf() {
    let (mut bench, session) = halted().await;
    let elf = bench.elf.clone();
    assert_eq!(bench.walk_with(&session, &elf).await, stack(true));
    let mark = bench.frames.mark();
    let image = raw_image(bench.dir.path());
    let mut flash = flash_on(json!(session), &image, None);
    flash["timeout_ms"] = json!(READ_WAIT_MS);
    bench.mcp.call("opi_flash_and_run", flash).await;
    assert_eq!(count(&bench.frames.since(mark), FLASH_PROGRAM), 1);

    let failure = bench.failed(json!({"session_id": session})).await.json();
    assert_reflashed(&failure);
    bench.close().await;
}

/// Events while the connection was down are lost and may hide a flash;
/// the first walk after the drop is refused, before any other call
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_lost_connection_a_walk_without_an_elf_is_refused_until_a_load() {
    let (mut bench, session) = halted().await;
    let elf = bench.elf.clone();
    assert_eq!(bench.walk_with(&session, &elf).await, stack(true));
    bench.frames.cut();
    let start = Instant::now();
    while bench.frames.open() > 0 {
        assert!(start.elapsed() < ANSWER_BOUND, "connection still open");
        tokio::time::sleep(POLL).await;
    }
    // Time for the server to see the closed connection
    tokio::time::sleep(QUIET).await;

    let mark = bench.frames.mark();
    let failure = bench.failed(json!({"session_id": session})).await.json();
    assert_reflashed(&failure);
    // Only the new connection, no request for the session
    assert_eq!(
        bench.frames.since(mark),
        ["hub.negotiate", "hub.status", "session.subscribe"]
    );
    assert_eq!(bench.walk_with(&session, &elf).await, stack(true));
    assert_eq!(bench.walk(&session).await, stack(false));
    bench.close().await;
}

/// The walk that finds the connection dead is sent again on a new one,
/// and its events may hide a flash, so it is refused
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_walk_that_finds_the_connection_dead_is_refused_not_answered() {
    let (mut bench, session) = halted().await;
    let elf = bench.elf.clone();
    assert_eq!(bench.walk_with(&session, &elf).await, stack(true));
    bench.frames.drop_on(WALK, &session);

    let failure = bench.failed(json!({"session_id": session})).await.json();
    assert_reflashed(&failure);
    assert_eq!(bench.walk_with(&session, &elf).await, stack(true));
    bench.close().await;
}

/// A call with elf whose load works and whose walk finds the connection
/// dead is refused as well
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_walk_with_an_elf_that_finds_the_connection_dead_is_refused() {
    let (mut bench, session) = halted().await;
    let elf = bench.elf.clone();
    let mark = bench.frames.mark();
    bench.frames.drop_on(WALK, &session);

    let failure = bench
        .failed(json!({"session_id": session, "elf": elf}))
        .await
        .json();
    assert_reflashed(&failure);
    assert_eq!(bench.stack_calls(mark), [LOAD, WALK, WALK]);
    assert_eq!(bench.walk_with(&session, &elf).await, stack(true));
    bench.close().await;
}

/// A load lost after its ELF went up does not say the ELF never reached
/// opi-hub
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_load_lost_after_its_upload_is_not_answered_as_unsent() {
    let (mut bench, session) = halted().await;
    let elf = bench.elf.clone();
    let mark = bench.frames.mark();
    bench.frames.drop_on(LOAD, &session);

    let failure = bench
        .failed(json!({"session_id": session, "elf": elf}))
        .await
        .json();
    assert!(
        !failure.to_string().contains("did not all reach"),
        "{failure}"
    );
    assert_eq!(bench.stack_calls(mark), [LOAD]);
    bench.close().await;
}

/// A walk lost on the new connection too answers its own failure; the
/// next walk without elf is refused for the gap
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_walk_lost_twice_answers_the_loss_not_the_refusal() {
    let (mut bench, session) = halted().await;
    let elf = bench.elf.clone();
    assert_eq!(bench.walk_with(&session, &elf).await, stack(true));
    let mark = bench.frames.mark();
    bench.frames.drop_on(WALK, &session);
    bench.frames.drop_on(WALK, &session);

    let failure = bench.failed(json!({"session_id": session})).await.json();
    assert_ne!(failure["message"], REFLASHED, "{failure}");
    assert_eq!(bench.stack_calls(mark), [WALK, WALK]);
    let failure = bench.failed(json!({"session_id": session})).await.json();
    assert_reflashed(&failure);
    bench.close().await;
}

/// Another client's flash and load come as hub events; read-only, only
/// that client can load
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_only_server_follows_another_clients_flash_and_load_and_says_who_must_load() {
    let mut bench = bench_with(&HALTED, 0, &["--read-only"]).await;
    let other = bench.other().await;
    let held = scripted_session(&other).await;
    let session = id(held.id());
    let failure = bench.failed(json!({"session_id": session})).await.json();
    assert_worker_refusal(&failure, "no_debug_info");
    assert_eq!(failure["next_step"], NEEDS_LOAD, "{failure}");

    held.load_debug_info(&firmware()).await.unwrap();
    assert_eq!(bench.until_walked(&session).await, stack(false));
    let image = std::fs::read(raw_image(bench.dir.path())).unwrap();
    held.program(ImageFormat::Raw, image, Some(FLASH), None)
        .await
        .unwrap();
    let failure = bench.until_refused(&session).await;
    assert_eq!(failure["action"], "fix_request", "{failure}");
    assert_eq!(failure["next_step"], NEEDS_LOAD, "{failure}");

    held.load_debug_info(&firmware()).await.unwrap();
    assert_eq!(bench.until_walked(&session).await, stack(false));
    other.close().await;
    bench.close().await;
}

/// Two frames, the second named as given
fn frames_named(function: &str) -> Value {
    json!([
        {"function": "main", "pc": 0x0800_0274, "inlined": false},
        {"function": function, "pc": 0x0800_0100, "inlined": false},
    ])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_walk_that_ended_on_an_engine_error_says_so() {
    let (mut bench, session) = halted().await;
    let elf = bench.elf.clone();
    bench.walk_with(&session, &elf).await;
    for (function, ended) in [
        ("Reset_Handler : ERROR : no unwind info", true),
        ("UNWIND: Error while unwinding", true),
        ("Reset_Handler (unwinding stopped due to an error)", true),
        ("Reset_Handler : ERROR: cfa not found", true),
        ("Reset_Handler", false),
        ("<unknown function @ 0x08000100>", false),
        ("log_UNWIND: done", false),
        ("on_ERROR_retry", false),
    ] {
        let frames = frames_named(function);
        bench
            .frames
            .answer_instead(WALK, &session, Value::Null, "frames", frames);
        let answer = bench.walk(&session).await;
        assert_eq!(answer["ended_on_error"], ended, "{function}: {answer}");
        assert_eq!(answer["frames"][1]["function"], function, "{answer}");
        assert_eq!(answer["truncated"], false, "{answer}");
    }
    // A mark on the innermost frame counts as well
    let innermost = json!([
        {"function": "UNWIND: Error while unwinding", "pc": 0x0800_0274, "inlined": false},
        {"function": "main", "pc": 0x0800_0100, "inlined": false},
    ]);
    bench
        .frames
        .answer_instead(WALK, &session, Value::Null, "frames", innermost);
    assert_eq!(bench.walk(&session).await["ended_on_error"], true);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drop_while_the_elf_goes_up_changed_nothing_and_the_next_call_loads() {
    let (mut bench, session) = halted().await;
    let elf = bench.elf.clone();
    let mark = bench.frames.mark();
    // An upload names no session
    bench.frames.hold_once(APPEND, "", HOLD_CHANGE);
    let arguments = json!({"session_id": session, "elf": elf});
    let loading = bench.mcp.send_call(TOOL, arguments).await;
    bench.frames.until_sent(mark, APPEND).await;
    bench.frames.cut();
    let failure = bench.mcp.call_answer(loading, TOOL).await;
    assert!(failure.is_error(), "{}", failure.0);
    let failure = failure.json();
    assert_eq!(failure["target_state_uncertain"], false, "{failure}");
    assert_eq!(count(&bench.frames.since(mark), LOAD), 0);

    assert_eq!(bench.walk_with(&session, &elf).await, stack(true));
    assert_eq!(commands(&bench.log, LOADED), 1);
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_while_the_elf_goes_up_discards_it_and_loads_nothing() {
    let (mut bench, session) = halted().await;
    let elf = bench.elf.clone();
    let mark = bench.frames.mark();
    bench.frames.hold_once(APPEND, "", HOLD_CHANGE);
    let arguments = json!({"session_id": session, "elf": elf});
    let loading = bench.mcp.send_call(TOOL, arguments).await;
    bench.frames.until_sent(mark, APPEND).await;
    let held = Instant::now();
    bench.mcp.cancel(loading).await;

    // Past the hold, so a call that missed the cancel has loaded by now
    tokio::time::sleep((HOLD_CHANGE + QUIET).saturating_sub(held.elapsed())).await;
    let sent = bench.frames.since(mark);
    assert_eq!(count(&sent, LOAD), 0, "{sent:?}");
    assert_eq!(count(&sent, WALK), 0, "{sent:?}");
    assert_eq!(count(&sent, "upload.discard"), 1, "{sent:?}");
    assert_eq!(commands(&bench.log, LOADED), 0);
    unanswered(&mut bench.mcp, loading, TOOL).await;
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_load_keeps_other_changes_off_its_session_and_a_walk_does_not() {
    let (mut bench, session) = halted().await;
    let named = json!({"session_id": session});
    let mark = bench.frames.mark();
    bench.frames.hold_once(LOAD, &session, HOLD_CHANGE);
    let arguments = json!({"session_id": session, "elf": bench.elf});
    let loading = bench.mcp.send_call(TOOL, arguments).await;
    bench.frames.until_sent(mark, LOAD).await;
    let halt = bench.mcp.call("opi_debug_halt", named.clone()).await;
    assert!(is_busy(&halt), "{}", halt.0);
    let loaded = bench.mcp.call_answer(loading, TOOL).await;
    assert_eq!(loaded.json(), stack(true));

    let mark = bench.frames.mark();
    bench.frames.hold_once(WALK, &session, HOLD_CHANGE);
    let walking = bench.mcp.send_call(TOOL, named.clone()).await;
    bench.frames.until_sent(mark, WALK).await;
    bench.mcp.ok("opi_debug_halt", named).await;
    let walked = bench.mcp.call_answer(walking, TOOL).await;
    assert_eq!(walked.json(), stack(false));
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_walk_gets_no_answer_and_the_next_one_does() {
    let (mut bench, session) = halted().await;
    let elf = bench.elf.clone();
    bench.walk_with(&session, &elf).await;
    let mark = bench.frames.mark();
    bench.frames.hold_once(WALK, &session, HOLD_CHANGE);
    let arguments = json!({"session_id": session});
    let walking = bench.mcp.send_call(TOOL, arguments).await;
    bench.frames.until_sent(mark, WALK).await;
    bench.mcp.cancel(walking).await;
    assert_eq!(bench.walk(&session).await, stack(false));
    unanswered(&mut bench.mcp, walking, TOOL).await;
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_debug_info_says_to_pass_the_elf() {
    let (mut bench, session) = halted().await;
    let mark = bench.frames.mark();
    let failure = bench.failed(json!({"session_id": session})).await.json();
    assert_worker_refusal(&failure, "no_debug_info");
    assert_eq!(
        failure["next_step"],
        "this session has no debug info: call this tool again with elf, the ELF you flashed",
        "{failure}"
    );
    assert_eq!(bench.stack_calls(mark), [WALK]);
    bench.close().await;
}

/// The worker looks for debug info first, so the call loads
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_core_is_refused_and_left_running() {
    let mut bench = bench(&["success"]).await;
    let session = attached(&mut bench.mcp, json!({})).await;
    let with_elf = json!({"session_id": session, "elf": bench.elf});
    for arguments in [with_elf, json!({"session_id": session})] {
        let failure = bench.failed(arguments).await.json();
        assert_worker_refusal(&failure, "core_not_halted");
        let step = failure["next_step"].as_str().unwrap();
        assert!(step.contains("opi_debug_halt halts it"), "{failure}");
    }
    assert_eq!(bench.worker_calls(), (1, 2));
    bench.assert_core_left_alone();
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_elf_outside_the_folders_is_refused_unsent() {
    let (mut bench, session) = halted().await;
    let outside = tempfile::tempdir().unwrap();
    let elf = put(outside.path(), "firmware.elf", &firmware());
    let missing = bench.dir.path().join("gone.elf");
    let mark = bench.frames.mark();
    for path in [elf.as_str(), missing.to_str().unwrap()] {
        let result = bench
            .failed(json!({"session_id": session, "elf": path}))
            .await;
        assert_argument_refused(&result, "elf");
        let failure = result.json();
        let message = failure["message"].as_str().unwrap();
        assert!(
            message.starts_with("argument `elf`: not_allowed: "),
            "{message}"
        );
        assert!(message.ends_with(NOTHING_SENT), "{message}");
    }
    assert_eq!(bench.frames.since(mark), Vec::<String>::new());
    bench.close().await;
}

/// An ELF over the read limit is refused before anything is sent
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_elf_over_the_limit_is_refused_unsent() {
    let (mut bench, session) = halted().await;
    let elf = sized_elf(bench.dir.path(), ELF_LIMIT + 1);
    let mark = bench.frames.mark();
    let result = bench
        .failed(json!({"session_id": session, "elf": elf}))
        .await;
    assert_argument_refused(&result, "elf");
    let failure = result.json();
    let message = failure["message"].as_str().unwrap();
    for part in ["268435457", "268435456", NOTHING_SENT] {
        assert!(message.contains(part), "{part:?} not in {message:?}");
    }
    assert_eq!(bench.frames.since(mark), Vec::<String>::new());
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_only_server_walks_and_refuses_an_elf_unsent() {
    let mut bench = bench_with(&HALTED, 0, &["--read-only"]).await;
    let other = bench.other().await;
    let held = scripted_session(&other).await;
    held.load_debug_info(&firmware()).await.unwrap();
    let session = id(held.id());
    assert_eq!(bench.walk(&session).await, stack(false));
    let null = json!({"session_id": session, "elf": null});
    assert_eq!(bench.mcp.ok(TOOL, null).await, stack(false));

    let mark = bench.frames.mark();
    let result = bench
        .failed(json!({"session_id": session, "elf": bench.elf.clone()}))
        .await;
    assert_argument_refused(&result, "elf");
    let failure = result.json();
    let message = failure["message"].as_str().unwrap();
    for part in ["--read-only", "session write"] {
        assert!(message.contains(part), "{part:?} not in {message:?}");
    }
    assert_eq!(bench.frames.since(mark), Vec::<String>::new());
    assert_eq!(commands(&bench.log, LOADED), 1);
    other.close().await;
    bench.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tool_is_listed_as_a_typed_read_with_its_limits_told() {
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;
    let tools = mcp.tools().await;
    let tool = tool_named(&tools, TOOL);
    let stop_reason = tool_named(&tools, "opi_debug_stop_reason");
    assert_eq!(tool["annotations"], stop_reason["annotations"], "{tool}");
    assert_eq!(tool["annotations"]["readOnlyHint"], true, "{tool}");

    let schemas = output_schemas(&tools);
    assert_eq!(
        schemas[TOOL].as_ref().unwrap().members(),
        [
            "ended_on_error: boolean",
            "frames: array",
            "frames[].function: string",
            "frames[].inlined: boolean",
            "frames[].location.column?: integer",
            "frames[].location.file: string",
            "frames[].location.line?: integer",
            "frames[].location?: object",
            "frames[].pc: string",
            "frames[]: object",
            "loaded: boolean",
            "truncated: boolean",
        ]
    );
    let max_frames = &tool["inputSchema"]["properties"]["max_frames"];
    assert_eq!(max_frames["minimum"], 1, "{max_frames}");
    assert_eq!(max_frames["maximum"], 256, "{max_frames}");

    let description = tool["description"].as_str().unwrap();
    assert!(description.len() <= 500, "{}", description.len());
    for part in [
        "halted",
        "--allow-read",
        "256 MiB",
        "loaded with no control",
        "After any flash, a call without elf is refused until a load",
        "A flash before this server's first connection to the hub is unseen: pass elf",
        "false does not prove a whole stack",
        "<unknown function @ 0x...>",
        "ended_on_error",
        "max_frames",
    ] {
        assert!(description.contains(part), "{part:?}: {description}");
    }
    assert!(mcp.close().await.success());
}
