//! Test support with in-process opi-hub, scripted worker and MCP client

// Each test file uses its own part
#![allow(dead_code)]

mod eval;
mod golden;
mod names;
mod negotiate;
mod progress;
mod stall;
mod typed;
mod wait;

// Each test file uses its own part
#[allow(unused_imports)] // not every test file calls it
pub use eval::{EvalCall, eval_calls, sample_elf};
#[allow(unused_imports)] // not every test file calls it
pub use golden::{golden, golden_bytes, type_name};
#[allow(unused_imports)] // not every test file calls it
pub use names::{OLD_NAMES, assert_new_names, old_names_in};
#[allow(unused_imports)] // not every test file calls it
pub use negotiate::negotiated;
#[allow(unused_imports)] // not every test file calls it
pub use progress::{AFTER_ANSWER, Note, PROGRESS_INTERVAL, Progressed};
pub use stall::test_keys;
#[allow(unused_imports)] // not every test file calls it
pub use typed::{
    OutputSchema, TYPED_TOOLS, assert_error_form, assert_error_form_of, assert_form,
    assert_form_of, output_schemas,
};
#[allow(unused_imports)]
pub use wait::{CLOSE_BOUND, POLL, until_closed};

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use opi_client::{Client, Session};
use opi_hub::{
    CatalogConfig, CommandDeadlines, EndpointConfig, HubServer, HubServerTask, HubTargetCatalog,
    OriginPolicy, RpcState, STATUS_POLL_INTERVAL, SupervisorConfig, TestHubAt, TlsStandIn,
    WorkerProgram, dial_hub_key,
};
use opi_protocol::{
    Call, DiscoveryRecord, RttFrom, RttFromWord, RttRead, RttReadLimit, RttReadParams,
    RttSubscribe, RttSubscribeParams, RttText, RttUnsubscribe, RttUnsubscribeParams, RttWaitMs,
    SessionId,
};
use opi_symbols::test_elf::TestElf;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

/// opi-hub supervisor wait bound
pub const HUB_DEADLINE: Duration = Duration::from_secs(5);
/// Max wait for one server answer
pub const ANSWER_BOUND: Duration = Duration::from_mins(1);
/// Max wait for server exit after stdin close
pub const EXIT_BOUND: Duration = Duration::from_secs(5);
/// Max wait for an expected server stderr line
pub const STDERR_BOUND: Duration = Duration::from_secs(5);
/// Max halt wait or run until past its end, poll and round trips
pub const HALT_BOUND: Duration = Duration::from_secs(1);
/// Every argument failure ends so
pub const NOTHING_SENT: &str = "; nothing was sent to opi-hub";
/// Target used by the scripted probe
pub const TARGET: &str = "STM32F072RB";
/// Catalog target other than the scripted probe target
pub const OTHER_TARGET: &str = "STM32F030C8";
/// Selector of the single scripted probe
pub const PROBE: &str = "scripted-probe";
/// The server binary under test
const SERVER: &str = env!("CARGO_BIN_EXE_opi-mcp");
/// Scripted target flash start
pub const FLASH: u64 = 0x0800_0000;
/// Scripted target RAM start
pub const RAM: u64 = 0x2000_0000;
/// Breakpoint address
pub const BP: u64 = FLASH + 0x100;
/// RAM word the tests write and compare
pub const WORD: u64 = RAM + 0x100;
/// Value the word must reach
pub const AT_LEAST: u64 = 10;
/// `AT_LEAST` as the hub sends memory: base64 of its little-endian bytes
pub const AT_LEAST_DATA: &str = "CgAAAA==";
/// Base of the second flash region of scenario second-flash-region
pub const SECOND_REGION_BASE: &str = "0x08100000";
/// Valid session id no hub made
pub const UNKNOWN: SessionId =
    SessionId::from_be_bytes(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef_u128.to_be_bytes());
/// ELF symbol binding and types packed into the info byte
pub const STB_GLOBAL: u8 = 1;
pub const STB_LOCAL: u8 = 0;
pub const STT_OBJECT: u8 = 1;
pub const STT_FUNC: u8 = 2;
/// Section index of the builder text section
pub const TEXT: u16 = 1;
/// Server's status poll, `HALT_POLL` in src/tools.rs
pub const HALT_POLL: Duration = Duration::from_millis(100);
/// opi-hub poll no test reaches: opi-hub never reads the text on its own
pub const NEVER_TICK: Duration = Duration::from_mins(1);
/// Time a cancelled call must stay quiet
pub const QUIET: Duration = Duration::from_millis(500);
/// Hold longer than any bound below
pub const HOLD_LONG: Duration = Duration::from_secs(5);
/// Hold that never ends, past every time limit of a test
pub const HOLD_ALWAYS: Duration = Duration::MAX;
/// Change hold past the read end
pub const HOLD_CHANGE: Duration = Duration::from_millis(1500);
/// Timeout of the held-read tests
pub const READ_WAIT_MS: u64 = 1000;
/// Timeout the meeting and cancel tests never reach
pub const LONG_WAIT_MS: u64 = 5000;
/// Timeout of the tests that end on it
pub const SHORT_WAIT_MS: u64 = 500;
/// Server read floor of 1 s, as the tests expect it
pub const READ_FLOOR_MS: u64 = 1000;
/// Scheduling margin on a read end
pub const SCHEDULING: Duration = Duration::from_millis(200);
/// Check for a read end 1 s too late, from a clock started before the call
///
/// It leaves a slow host 1 s. Unit tests check the read ends that `Poll::new`,
/// `Poll::renewed` and `ends` give, not those other functions compute in place
pub const READ_END_BOUND: Duration = Duration::from_millis(2 * READ_FLOOR_MS);
/// Bound of a call that ends at its timeout of `SHORT_WAIT_MS` or sooner
pub const TIMEOUT_END_BOUND: Duration =
    Duration::from_millis(READ_FLOOR_MS).saturating_add(SCHEDULING);
/// End of an `opi_rtt_read` of `SHORT_WAIT_MS`: deadline plus 1 s floor
pub const GATHER_END: Duration = Duration::from_millis(SHORT_WAIT_MS + READ_FLOOR_MS);
/// Room for a slow host, short enough that an end 1 s too late still fails
pub const SLOW_HOST: Duration = Duration::from_millis(900);
/// Gather read end plus the room for a slow host
pub const GATHER_END_BOUND: Duration = GATHER_END.saturating_add(SLOW_HOST);
/// Read end plus two opi-hub call limits, the bound when a change is held
pub const CHANGE_BOUND: Duration =
    Duration::from_millis(READ_WAIT_MS).saturating_add(HUB_DEADLINE.saturating_mul(2));
/// Breakpoint scenario whose core runs until halted
pub const BREAKPOINTS: [&str; 1] = ["pinned-breakpoints"];
/// Breakpoint units of the scripted worker in that scenario
const BREAKPOINT_UNITS: u64 = 4;
/// Breakpoint scenario, each status halts core at a breakpoint
pub const HITS: [&str; 3] = ["pinned-breakpoints", "--self-halt", "breakpoint"];
/// Success scenario, each status halts the core at a breakpoint
pub const HALTED: [&str; 3] = ["success", "--self-halt", "breakpoint"];
/// Breakpoint scenario, each status halts the core on a fault
pub const FAULTS: [&str; 3] = ["pinned-breakpoints", "--self-halt", "fault"];
/// Scripted up channel 0 text, loaded on each RTT attach
pub const TICKS: &str = "tick 0\ntick 1\ntick 2\n";
/// Flood line filler, in every line: any read that holds a line matches
pub const FILLER: &str = ".";
/// Answer text bytes of the found tests, two flood lines
pub const ANSWER_BYTES: u64 = 128;
/// Read sent before the test acts on it
pub const WAITING: Duration = Duration::from_millis(200);
/// Timeout of a held read another read queues behind
pub const HELD_READ_MS: u64 = 3000;
/// Control block A, the H743 RAM start
pub const BLOCK_A: u64 = 0x2400_0000;
/// Control block B, another address
pub const BLOCK_B: u64 = 0x2000_0000;
/// Scenario whose first memory read loses the worker
pub const CRASHES: [&str; 1] = ["crash-on-read"];
/// Scenario whose core locks up when run
pub const LOCKS: [&str; 2] = ["success", "--lock-up"];
/// Scripted hub with two probes
pub const TWO_PROBES: [&str; 3] = ["success", "--scripted-probes", "success,success"];
/// Thumb main and its size
pub const MAIN: u32 = 0x0800_0261;
pub const MAIN_SIZE: u32 = 64;
/// Address of main, MAIN with the Thumb bit cleared
pub const MAIN_AT: u64 = (MAIN & !1) as u64;
/// Shared handler range of the startup aliases, Thumb bit set
pub const HANDLER: u32 = 0x0800_0301;
pub const HANDLER_SIZE: u32 = 8;
/// Halt pc inside main, 0x14 past its start
pub const PC: u64 = 0x0800_0274;
/// Halt pc held by no symbol
pub const NOWHERE: u64 = 0x0900_0000;
/// Default reply budget of a halted stop with an ELF
pub const REPLY_BUDGET: usize = 300;

/// Variables removed from server environment
pub const REMOVED: [&str; 7] = [
    "OPI_HUB_URL",
    opi_client::KEY_FILE_VARIABLE,
    "OPI_CLIENT_ID",
    "OPI_HUB_DATA_DIR",
    "OPI_HUB_ENDPOINT",
    "OPI_HUB_LISTEN",
    "OPI_HUB_PORT",
];

/// All tools in docs/tools.md order
pub const TOOLS: [&str; 28] = [
    "opi_hub_status",
    "opi_probe_list",
    "opi_target_list",
    "opi_session_list",
    "opi_session_attach",
    "opi_session_acquire",
    "opi_session_detach",
    "opi_debug_halt",
    "opi_debug_run",
    "opi_debug_reset",
    "opi_register_read",
    "opi_memory_read",
    "opi_memory_write",
    "opi_flash_program",
    "opi_flash_verify",
    "opi_events_read",
    "opi_breakpoint_set",
    "opi_breakpoint_clear",
    "opi_debug_wait_halt",
    "opi_debug_run_until",
    "opi_elf_symbols",
    "opi_rtt_read",
    "opi_semihosting_read",
    "opi_debug_stop_reason",
    "opi_debug_stack_trace",
    "opi_debug_run_to",
    "opi_debug_run_to_text",
    "opi_flash_and_run",
];

/// Read-only tools the client may run without asking
pub const READ_TOOLS: [&str; 13] = [
    "opi_hub_status",
    "opi_probe_list",
    "opi_target_list",
    "opi_session_list",
    "opi_events_read",
    "opi_register_read",
    "opi_memory_read",
    "opi_debug_wait_halt",
    "opi_elf_symbols",
    "opi_rtt_read",
    "opi_semihosting_read",
    "opi_debug_stop_reason",
    "opi_debug_stack_trace",
];

/// Tools that may destroy target contents
pub const DESTRUCTIVE_TOOLS: [&str; 5] = [
    "opi_memory_write",
    "opi_flash_program",
    "opi_flash_verify",
    "opi_debug_reset",
    "opi_flash_and_run",
];

pub fn scripted_worker() -> PathBuf {
    std::env::var_os("OPI_SCRIPTED_WORKER")
        .map(PathBuf::from)
        .expect("OPI_SCRIPTED_WORKER must point to the opi-scripted-worker built at the pinned opi-hub commit")
}

/// opi-hub with scripted worker args, scenario first
pub async fn hub(args: &[&str]) -> HubServerTask {
    hub_with_restarts(args, 0).await
}

/// opi-hub whose lost worker is replaced up to max restarts
pub async fn hub_with_restarts(args: &[&str], max_restarts: u32) -> HubServerTask {
    tuned_hub(args, CommandDeadlines::uniform(HUB_DEADLINE), max_restarts).await
}

/// opi-hub with its own worker deadlines and restart budget
pub async fn tuned_hub(
    args: &[&str],
    deadlines: CommandDeadlines,
    max_restarts: u32,
) -> HubServerTask {
    serve(state(args, deadlines, max_restarts, empty_catalog())).await
}

/// opi-hub that polls status, so it drains RTT, scenario first
pub async fn rtt_hub(args: &[&str]) -> HubServerTask {
    rtt_hub_ticking(args, STATUS_POLL_INTERVAL).await
}

/// RTT opi-hub as above whose status poll runs every tick
///
/// The poll both drains RTT and takes a scripted self-halt
pub async fn rtt_hub_ticking(args: &[&str], tick: Duration) -> HubServerTask {
    HubServer::for_test(
        EndpointConfig::exact("127.0.0.1:0".parse().unwrap()).unwrap(),
        OriginPolicy::default(),
        state(
            args,
            CommandDeadlines::uniform(HUB_DEADLINE),
            0,
            empty_catalog(),
        ),
    )
    .unwrap()
    .poll_status(tick)
    .spawn()
    .await
    .unwrap()
}

/// opi-hub state with scripted worker args
fn state(
    args: &[&str],
    deadlines: CommandDeadlines,
    max_restarts: u32,
    catalog: Arc<HubTargetCatalog>,
) -> RpcState {
    RpcState::with_supervisor(
        SupervisorConfig {
            program: WorkerProgram::scripted(scripted_worker(), args),
            queue_capacity: 4,
            startup_timeout: HUB_DEADLINE,
            deadlines,
            max_restarts,
            discovery_deadline: HUB_DEADLINE,
        },
        catalog,
    )
}

/// Success scenario opi-hub, worker logs every command
pub async fn logging_hub(log: &Path) -> HubServerTask {
    hub(&["success", "--command-log", log.to_str().unwrap()]).await
}

/// opi-hub with args plus a worker command log in a new folder
pub async fn logged_hub(args: &[&str], max_restarts: u32) -> (TempDir, PathBuf, HubServerTask) {
    let (dir, log, args) = with_command_log(args);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let hub = hub_with_restarts(&args, max_restarts).await;
    (dir, log, hub)
}

/// Logged hub whose worker holds each flash until released
pub struct HeldFlashHub {
    pub dir: TempDir, // Free for images, holds the release file
    pub log: PathBuf,
    pub hub: HubServerTask,
    release: PathBuf,
    _logs: TempDir,
}

impl HeldFlashHub {
    pub async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let release = dir.path().join("release");
        let args = [
            "hold-before-safe-point",
            "--release",
            release.to_str().unwrap(),
        ];
        let (logs, log, hub) = logged_hub(&args, 0).await;
        Self {
            dir,
            log,
            hub,
            release,
            _logs: logs,
        }
    }

    /// Let the held flash go on
    pub fn release(&self) {
        std::fs::write(&self.release, b"").unwrap();
    }
}

/// RTT opi-hub, status poll on, args plus a command log in a new folder
pub async fn logged_rtt_hub(args: &[&str]) -> (TempDir, PathBuf, HubServerTask) {
    logged_rtt_hub_ticking(args, STATUS_POLL_INTERVAL).await
}

/// Logged RTT opi-hub as above whose status poll runs every tick
async fn logged_rtt_hub_ticking(
    args: &[&str],
    tick: Duration,
) -> (TempDir, PathBuf, HubServerTask) {
    let (dir, log, args) = with_command_log(args);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let hub = rtt_hub_ticking(&args, tick).await;
    (dir, log, hub)
}

/// Logged hub on the F0 correction user file, overlapping if asked
pub async fn user_file_hub(args: &[&str], overlapping: bool) -> (TempDir, PathBuf, HubServerTask) {
    let (dir, log, args) = with_command_log(args);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let fixture = hub_checkout()
        .join("crates/opi-target-catalog/tests/fixtures/catalog/corrected-family.yaml");
    let mut correction = std::fs::read_to_string(fixture).unwrap();
    if overlapping {
        let anchor = "        cores: [main]\n";
        assert_eq!(correction.matches(anchor).count(), 1, "{correction}");
        correction = correction.replacen(
            anchor,
            "        cores: [main]\n      - !Nvm\n        range:\n          start: 0x20000000\n          end: 0x20001000\n        cores: [main]\n",
            1,
        );
    }
    let user_targets = dir.path().join("user-targets");
    std::fs::create_dir(&user_targets).unwrap();
    std::fs::write(user_targets.join("stm32f0-correction.yaml"), correction).unwrap();
    let state = state(
        &args,
        CommandDeadlines::uniform(HUB_DEADLINE),
        0,
        catalog(&user_targets),
    );
    (dir, log, serve(state).await)
}

/// Args plus --command-log naming a log file in a new folder
fn with_command_log(args: &[&str]) -> (TempDir, PathBuf, Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("commands.log");
    let mut args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    args.extend(["--command-log".to_owned(), log.to_str().unwrap().to_owned()]);
    (dir, log, args)
}

/// Pinned opi-hub catalog with an empty user folder
pub fn empty_catalog() -> Arc<HubTargetCatalog> {
    // Catalog reads user folder only during load
    let user_targets = tempfile::tempdir().unwrap();
    catalog(user_targets.path())
}

/// Pinned opi-hub catalog, user folder read only at load
pub fn catalog(user_targets: &Path) -> Arc<HubTargetCatalog> {
    Arc::new(
        HubTargetCatalog::load(&CatalogConfig {
            user_target_dir: user_targets.to_path_buf(),
        })
        .unwrap(),
    )
}

/// Serve opi-hub state on free loopback port
pub async fn serve(state: RpcState) -> HubServerTask {
    HubServer::for_test(
        EndpointConfig::exact("127.0.0.1:0".parse().unwrap()).unwrap(),
        OriginPolicy::default(),
        state,
    )
    .unwrap()
    .spawn()
    .await
    .unwrap()
}

/// opi-hub URL, its run folder recorded for the pinned dials
pub fn url(hub: &HubServerTask) -> String {
    let at = TestHubAt::of(hub).unwrap();
    record(&at.url, at.key_file.parent().unwrap());
    at.url
}

/// Run folder of each test URL, whose access.key a pinned dial reads
static RUN_DIRS: LazyLock<Mutex<HashMap<String, PathBuf>>> = LazyLock::new(Mutex::default);

/// Note the run folder a pinned dial to this URL reads its key from
pub fn record(url: &str, run_dir: &Path) {
    RUN_DIRS
        .lock()
        .unwrap()
        .insert(url.to_owned(), run_dir.to_owned());
}

/// TLS stand-in on loopback, its URL recorded for pinned dials
pub async fn recorded_stand_in() -> (TlsStandIn, String) {
    let stand_in = TlsStandIn::bind().await.unwrap();
    let url = stand_in.at.url.clone();
    record(&url, stand_in.at.key_file.parent().unwrap());
    (stand_in, url)
}

/// Close a key folder or file to other accounts, whatever the umask
pub fn private(path: &Path) {
    #[cfg(unix)]
    {
        let mode = if path.is_dir() { 0o700 } else { 0o600 };
        opi_crash::test_support::set_mode(path, mode).unwrap();
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Run folder recorded for a test URL
pub fn run_dir_of(url: &str) -> Option<PathBuf> {
    RUN_DIRS.lock().unwrap().get(url).cloned()
}

/// Root of opi-hub dev-dependency checkout from cargo metadata
pub fn hub_checkout() -> PathBuf {
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--locked"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo metadata runs");
    assert!(output.status.success(), "cargo metadata failed");
    let metadata: Value = serde_json::from_slice(&output.stdout).unwrap();
    let manifest = metadata["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|package| package["name"] == "opi-hub")
        .and_then(|package| package["manifest_path"].as_str())
        .expect("opi-hub is a dev-dependency");
    // Manifest at checkout/crates/opi-hub/Cargo.toml
    Path::new(manifest)
        .ancestors()
        .nth(3)
        .unwrap()
        .to_path_buf()
}

/// Named contract fixture of same opi-hub checkout
pub fn fixture(name: &str) -> Value {
    let path = hub_checkout()
        .join("contracts")
        .join("fixtures")
        .join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{} does not read: {error}", path.display()));
    serde_json::from_str(&text).unwrap()
}

/// Empty session subscribe answer
pub fn no_sessions() -> Value {
    json!({"generated_at_ms": 1, "event_seq": 1, "sessions": []})
}

/// Other hub client acting as GDB or TUI
pub async fn client(url: &str, name: &str) -> Client {
    let mut options = opi_client::Options::default();
    name.clone_into(&mut options.name);
    let run_dir = run_dir_of(url).unwrap_or_else(|| panic!("no run folder recorded for {url}"));
    Box::pin(opi_client::connect_pinned(url, &run_dir, options))
        .await
        .unwrap()
}

/// Scripted probe session no one controls, opener closed
pub async fn unowned_session(url: &str) -> SessionId {
    opened_session(url, None).await
}

/// Unowned session whose pc the opener wrote before closing
pub async fn session_with_pc(url: &str, pc: u64) -> SessionId {
    opened_session(url, Some(pc)).await
}

/// Scripted probe session the opener controls
pub async fn scripted_session(opener: &Client) -> Session<'_> {
    let (session, _) = opener
        .attach(PROBE, Some(TARGET), None, false, None)
        .await
        .unwrap();
    session
}

async fn opened_session(url: &str, pc: Option<u64>) -> SessionId {
    let opener = client(url, "opener").await;
    let session = scripted_session(&opener).await;
    if let Some(pc) = pc {
        session.write_register("pc", pc).await.unwrap();
    }
    let id = session.id();
    opener.close().await;
    id
}

/// Scripted worker command log lines
pub fn log_lines(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Count of named commands sent to worker, name on own log line
pub fn commands(log: &Path, command: &str) -> usize {
    count(&log_lines(log), command)
}

/// Server arguments: the hub URL, then each folder after --allow-read
fn reading_args(url: &str, folders: &[&Path]) -> Vec<String> {
    let mut args = vec!["--hub".to_owned(), url.to_owned()];
    for folder in folders {
        args.push("--allow-read".to_owned());
        args.push(folder.to_str().unwrap().to_owned());
    }
    args
}

/// Write discovery file for opi-hub URL in run dir, with the access.key
/// recorded for that URL
pub fn publish(run_dir: &Path, url: &str) {
    private(run_dir);
    if let Some(from) = run_dir_of(url)
        && from != run_dir
    {
        // A copy onto itself would empty the key
        std::fs::copy(
            from.join(opi_protocol::ACCESS_KEY_FILE),
            run_dir.join(opi_protocol::ACCESS_KEY_FILE),
        )
        .unwrap();
    }
    let record = DiscoveryRecord {
        pid: std::process::id(),
        endpoint: url.to_owned(),
        api_version: opi_protocol::RPC_API_VERSION.to_owned(),
        started_at_ms: 0,
    };
    let discovery = run_dir.join(opi_protocol::DISCOVERY_FILE);
    std::fs::write(&discovery, serde_json::to_string(&record).unwrap()).unwrap();
    private(&discovery);
}

/// Accept tasks per relay, so a stalled TLS handshake blocks no client
const ACCEPT_TASKS: usize = 4;

/// Work on one relay connection after its TLS and WebSocket upgrade
trait OnSocket: Send + Sync + 'static {
    fn serve<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
        &self,
        near: WebSocketStream<S>,
    ) -> impl Future<Output = ()> + Send + 'static;
}

/// Accept from several tasks, each TLS stream served in pipes
fn accept_each(
    stand_in: &Arc<TlsStandIn>,
    pipes: &Arc<Mutex<JoinSet<()>>>,
    on_socket: impl OnSocket,
) -> JoinSet<()> {
    let on_socket = Arc::new(on_socket);
    let mut tasks = JoinSet::new();
    for _ in 0..ACCEPT_TASKS {
        let (stand_in, pipes, on_socket) = (
            Arc::clone(stand_in),
            Arc::clone(pipes),
            Arc::clone(&on_socket),
        );
        tasks.spawn(async move {
            loop {
                let Ok(stream) = stand_in.accept_tls().await else {
                    continue;
                };
                let on_socket = Arc::clone(&on_socket);
                pipes.lock().unwrap().spawn(async move {
                    if let Ok(near) = tokio_tungstenite::accept_async(stream).await {
                        on_socket.serve(near).await;
                    }
                });
            }
        });
    }
    tasks
}

/// TLS relay before opi-hub, cut drops connections, opi-hub sessions stay
#[derive(Debug)]
pub struct Relay {
    url: String,
    pipes: Arc<Mutex<JoinSet<()>>>,
    accepted: Arc<AtomicUsize>,
    accept: JoinSet<()>,
}

/// Relay connection work: count it, then copy messages to the hub
struct RelayPipe {
    hub: TestHubAt,
    accepted: Arc<AtomicUsize>,
}

impl OnSocket for RelayPipe {
    fn serve<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
        &self,
        near: WebSocketStream<S>,
    ) -> impl Future<Output = ()> + Send + 'static {
        self.accepted.fetch_add(1, Ordering::SeqCst);
        pipe(near, self.hub.clone())
    }
}

impl Relay {
    pub async fn to(hub: &HubServerTask) -> Self {
        let (stand_in, url) = recorded_stand_in().await;
        let stand_in = Arc::new(stand_in);
        let pipes = Arc::new(Mutex::new(JoinSet::new()));
        let accepted = Arc::new(AtomicUsize::new(0));
        let on_socket = RelayPipe {
            hub: TestHubAt::of(hub).unwrap(),
            accepted: Arc::clone(&accepted),
        };
        let accept = accept_each(&stand_in, &pipes, on_socket);
        Self {
            url,
            pipes,
            accepted,
            accept,
        }
    }

    pub fn url(&self) -> String {
        self.url.clone()
    }

    /// Close every relay connection
    pub fn cut(&self) {
        self.pipes.lock().unwrap().abort_all();
    }

    /// Connections whose TLS handshake and upgrade the relay finished
    pub fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }

    /// Connections still open, both ends not yet closed
    pub fn open(&self) -> usize {
        still_open(&self.pipes)
    }
}

/// Copy messages both ways
async fn pipe<S: AsyncRead + AsyncWrite + Unpin>(near: WebSocketStream<S>, hub: TestHubAt) {
    let Ok(far) = dial_hub_key(&hub.url, &hub.key_file).await else {
        return;
    };
    let (mut near_write, mut near_read) = near.split();
    let (mut far_write, mut far_read) = far.split();
    let down = async move {
        while let Some(Ok(message)) = far_read.next().await {
            if near_write.send(message).await.is_err() {
                break;
            }
        }
    };
    // opi-hub must see the MCP close, so this future owns the hub write half
    let up = async move {
        while let Some(Ok(message)) = near_read.next().await {
            if far_write.send(message).await.is_err() {
                break;
            }
        }
        let _ = far_write.close().await;
    };
    tokio::join!(down, up);
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.accept.abort_all();
        self.cut();
    }
}

/// One armed hold, replies to matching requests wait
#[derive(Debug, Clone)]
struct Hold {
    method: String,
    session: String,
    skip: usize, // Matching requests passed before the hold starts
    delay: Held,
    once: bool, // Spent by the first request it holds
}

/// How long a reply is held
#[derive(Debug, Clone, Copy)]
enum Held {
    For(Duration),
    /// Until the test opens the gate
    AtGate,
}

/// Hold session that matches a request on any session
pub const ANY_SESSION: &str = "*";

/// One armed rewrite: a member of the next matching request, in its
/// params or at its top level
#[derive(Debug, Clone)]
struct Rewrite {
    method: String,
    session: String,
    member: String,
    value: Value,
    in_params: bool,
}

/// Method each relay connection sent, and the close of that connection
type Senders = Arc<Mutex<Vec<(String, Arc<tokio::sync::Notify>)>>>;

/// One armed answer: a result member of every reply to matching requests
#[derive(Debug, Clone)]
struct Answer {
    skip: usize, // Matching requests passed before the answer starts
    method: String,
    session: String,
    address: Value,
    member: String,
    value: Value,
}

/// Result members of the `rtt.read` replies after a stop, one set each
///
/// A wait for text reads with a hub wait, its first read after a stop with none
#[derive(Debug)]
struct AfterStop {
    session: String,
    waited: bool,
    stopped: bool,
    replies: VecDeque<Value>,
}

/// Message of a read whose connection was lost, nothing in it to do again
pub const READ_LOST: &str = "the connection to opi-hub was lost during a read";

/// WebSocket relay before opi-hub, holds chosen replies whole
#[derive(Debug)]
pub struct Frames {
    url: String,
    holds: Arc<Mutex<Vec<Hold>>>,
    drops: Arc<Mutex<Vec<(String, String)>>>, // Method and session, each cuts once
    rewrites: Arc<Mutex<Vec<Rewrite>>>,
    answers: Arc<Mutex<Vec<Answer>>>,
    after_stop: Arc<Mutex<Option<AfterStop>>>,
    notices: Arc<Mutex<Option<Duration>>>, // Hold of every hub notification
    gate: Arc<tokio::sync::watch::Sender<usize>>, // Times it was opened
    at_gate: Arc<AtomicUsize>,             // Replies that came to the gate
    senders: Senders,
    sent: Arc<Mutex<Vec<(String, Value)>>>, // Request methods and params in arrival order
    seen: Seen,                             // What passed the relay, and when
    pipes: Arc<Mutex<JoinSet<()>>>,
    accept: JoinSet<()>,
}

/// Frame relay connection work: holds, drops, rewrites, request log
#[derive(Clone)]
struct FramePipe {
    hub: TestHubAt,
    holds: Arc<Mutex<Vec<Hold>>>,
    drops: Arc<Mutex<Vec<(String, String)>>>,
    rewrites: Arc<Mutex<Vec<Rewrite>>>,
    answers: Arc<Mutex<Vec<Answer>>>,
    after_stop: Arc<Mutex<Option<AfterStop>>>,
    notices: Arc<Mutex<Option<Duration>>>,
    gate: Arc<tokio::sync::watch::Sender<usize>>,
    at_gate: Arc<AtomicUsize>,
    senders: Senders,
    sent: Arc<Mutex<Vec<(String, Value)>>>,
    seen: Seen,
}

impl OnSocket for FramePipe {
    fn serve<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
        &self,
        near: WebSocketStream<S>,
    ) -> impl Future<Output = ()> + Send + 'static {
        frame_pipe(near, self.clone())
    }
}

impl FramePipe {
    /// Whether an armed drop matches the request, each cuts once
    fn cut(&self, request: &Value) -> bool {
        let mut drops = self.drops.lock().unwrap();
        let at = drops.iter().position(|(method, session)| {
            request["method"] == method.as_str()
                && request["params"]["session_id"] == session.as_str()
        });
        at.map(|at| drops.remove(at)).is_some()
    }

    /// Whether a matching armed rewrite changed the request, once
    fn rewrite(&self, request: &mut Value) -> bool {
        let rewrite = {
            let mut rewrites = self.rewrites.lock().unwrap();
            let at = rewrites.iter().position(|rewrite| {
                request["method"] == rewrite.method.as_str()
                    && request["params"]["session_id"] == rewrite.session.as_str()
            });
            at.map(|at| rewrites.remove(at))
        };
        let Some(rewrite) = rewrite else {
            return false;
        };
        let place = if rewrite.in_params {
            &mut request["params"]
        } else {
            request
        };
        place[rewrite.member.as_str()] = rewrite.value;
        true
    }

    /// Result member and value an armed answer puts in the reply
    fn answer(&self, request: &Value) -> Option<(String, Value)> {
        let mut answers = self.answers.lock().unwrap();
        let answer = answers.iter_mut().find(|answer| {
            let params = &request["params"];
            request["method"] == answer.method.as_str()
                && params["session_id"] == answer.session.as_str()
                && params["address"] == answer.address
        })?;
        if answer.skip > 0 {
            answer.skip -= 1;
            return None;
        }
        Some((answer.member.clone(), answer.value.clone()))
    }

    /// Members for the reply, when the read comes after the stop
    ///
    ///   return: None to cut the connection
    fn after_stop(&self, request: &Value) -> Option<Vec<(String, Value)>> {
        let mut armed = self.after_stop.lock().unwrap();
        let Some(armed) = armed.as_mut() else {
            return Some(Vec::new());
        };
        let params = &request["params"];
        if request["method"] != "rtt.read" || params["session_id"] != armed.session.as_str() {
            return Some(Vec::new());
        }
        let waits = params["wait_ms"].as_u64().unwrap_or(0) > 0;
        armed.stopped |= armed.waited && !waits;
        armed.waited |= waits;
        if !armed.stopped {
            return Some(Vec::new());
        }
        let mut members = vec![("read_halt_seq".to_owned(), Value::Null)];
        match armed.replies.pop_front() {
            Some(Value::Object(set)) => members.extend(set),
            Some(_) => return None,
            None => {}
        }
        Some(members)
    }

    /// Take what is armed for the request: its rewrite, answer and hold
    ///
    ///   return: false to cut the connection
    fn arm_reply(
        &self,
        request: &mut Value,
        message: &mut Message,
        answered: &Mutex<HashMap<String, Vec<(String, Value)>>>,
        delays: &Mutex<HashMap<String, (Held, usize)>>,
    ) -> bool {
        if self.cut(request) {
            return false;
        }
        if self.rewrite(request) {
            *message = Message::Text(request.to_string().into());
        }
        let id = request["id"].to_string();
        let Some(mut members) = self.after_stop(request) else {
            return false;
        };
        members.extend(self.answer(request));
        if !members.is_empty() {
            answered.lock().unwrap().insert(id.clone(), members);
        }
        if let Some(delay) = self.delay(request) {
            let opened = *self.gate.borrow();
            delays.lock().unwrap().insert(id, (delay, opened));
        }
        true
    }

    /// Delay of the matching armed hold, if it holds this request
    fn delay(&self, request: &Value) -> Option<Held> {
        let mut holds = self.holds.lock().unwrap();
        let at = holds.iter().position(|hold| {
            let session = &request["params"]["session_id"];
            request["method"] == hold.method.as_str()
                && (session == hold.session.as_str()
                    || hold.session == ANY_SESSION
                    || hold.session.is_empty() && session.is_null())
        })?;
        let hold = &mut holds[at];
        if hold.skip > 0 {
            hold.skip -= 1;
            return None;
        }
        let delay = hold.delay;
        if hold.once {
            holds.remove(at);
        }
        Some(delay)
    }
}

impl Frames {
    pub async fn to(hub: &HubServerTask) -> Self {
        let (stand_in, url) = recorded_stand_in().await;
        let stand_in = Arc::new(stand_in);
        let holds = Arc::new(Mutex::new(Vec::new()));
        let drops = Arc::new(Mutex::new(Vec::new()));
        let rewrites = Arc::new(Mutex::new(Vec::new()));
        let answers = Arc::new(Mutex::new(Vec::new()));
        let after_stop = Arc::new(Mutex::new(None));
        let notices = Arc::new(Mutex::new(None));
        let gate = Arc::new(tokio::sync::watch::Sender::new(0));
        let at_gate = Arc::new(AtomicUsize::new(0));
        let senders = Arc::new(Mutex::new(Vec::new()));
        let sent = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let pipes = Arc::new(Mutex::new(JoinSet::new()));
        let on_socket = FramePipe {
            hub: TestHubAt::of(hub).unwrap(),
            holds: Arc::clone(&holds),
            drops: Arc::clone(&drops),
            rewrites: Arc::clone(&rewrites),
            answers: Arc::clone(&answers),
            after_stop: Arc::clone(&after_stop),
            notices: Arc::clone(&notices),
            gate: Arc::clone(&gate),
            at_gate: Arc::clone(&at_gate),
            senders: Arc::clone(&senders),
            sent: Arc::clone(&sent),
            seen: Arc::clone(&seen),
        };
        let accept = accept_each(&stand_in, &pipes, on_socket);
        Self {
            url,
            holds,
            drops,
            rewrites,
            answers,
            after_stop,
            notices,
            gate,
            at_gate,
            senders,
            sent,
            seen,
            pipes,
            accept,
        }
    }

    /// Methods of requests sent so far, all connections, arrival order
    pub fn sent(&self) -> Vec<String> {
        let sent = self.sent.lock().unwrap();
        sent.iter().map(|(method, _)| method.clone()).collect()
    }

    /// Count of requests sent so far, where later requests start
    pub fn mark(&self) -> usize {
        self.sent.lock().unwrap().len()
    }

    /// Methods of requests sent from the mark on
    pub fn since(&self, mark: usize) -> Vec<String> {
        self.sent()[mark..].to_vec()
    }

    /// What passed the relay from started on, for the message of a late answer
    ///
    /// A cut itself does not show here, only what follows it: the close of an
    /// RTT connection or the next request
    pub fn times(&self, started: impl Into<std::time::Instant>) -> String {
        let started = started.into();
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .filter_map(|(at, what)| Some((at.checked_duration_since(started)?, what)))
            .map(|(after, what)| format!("\n{:>6} ms {what}", after.as_millis()))
            .collect::<Vec<_>>()
            .concat()
    }

    /// Time from started to the first method request after it
    pub fn first_asked(&self, started: std::time::Instant, method: &str) -> Duration {
        let asked = format!("{method} asked");
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .filter(|(_, what)| *what == asked)
            .find_map(|(at, _)| at.checked_duration_since(started))
            .unwrap_or_else(|| panic!("no {method} sent"))
    }

    /// Methods of `flash.` requests sent from the mark on
    pub fn flashes_since(&self, mark: usize) -> Vec<String> {
        self.since(mark)
            .into_iter()
            .filter(|method| method.starts_with("flash."))
            .collect()
    }

    /// Params of each `method` request sent from the mark on
    pub fn params_since(&self, mark: usize, method: &str) -> Vec<Value> {
        let sent = self.sent.lock().unwrap();
        sent[mark..]
            .iter()
            .filter(|(sent, _)| sent == method)
            .map(|(_, params)| params.clone())
            .collect()
    }

    pub fn url(&self) -> String {
        self.url.clone()
    }

    /// Connections still open, both ends not yet closed
    pub fn open(&self) -> usize {
        still_open(&self.pipes)
    }

    /// Hold replies to later method calls on session for delay from arrival
    ///
    /// An empty session holds calls that name none, such as an attach
    pub fn hold(&self, method: &str, session: &str, delay: Duration) {
        self.hold_after(method, session, 0, delay);
    }

    /// Hold as above once skip matching requests have passed
    pub fn hold_after(&self, method: &str, session: &str, skip: usize, delay: Duration) {
        self.arm(method, session, skip, Held::For(delay), false);
    }

    /// Hold one reply as above once skip matching requests have passed
    pub fn hold_once_after(&self, method: &str, session: &str, skip: usize, delay: Duration) {
        self.arm(method, session, skip, Held::For(delay), true);
    }

    /// Hold the reply to the next method call on session until `open_gate`,
    /// so what the test arms meanwhile is there before the server goes on
    pub fn gate_once(&self, method: &str, session: &str) {
        self.gate_once_after(method, session, 0);
    }

    /// Gate as above once skip matching requests have passed
    pub fn gate_once_after(&self, method: &str, session: &str, skip: usize) {
        self.arm(method, session, skip, Held::AtGate, true);
    }

    /// Let the replies held at the gate go, of every method. A request sent
    /// after this waits for the next opening
    pub fn open_gate(&self) {
        self.gate.send_modify(|opened| *opened += 1);
    }

    /// Wait until opi-hub has answered that many gated requests
    pub async fn until_at_gate(&self, replies: usize) {
        let start = std::time::Instant::now();
        while self.at_gate.load(Ordering::SeqCst) < replies {
            assert!(start.elapsed() < ANSWER_BOUND, "no reply at the gate");
            tokio::time::sleep(POLL).await;
        }
    }

    /// Hold every later hub notification, such as an event, for delay
    /// from arrival; replies pass at once
    pub fn hold_notices(&self, delay: Duration) {
        *self.notices.lock().unwrap() = Some(delay);
    }

    /// Hold the reply to the next method call on session only
    pub fn hold_once(&self, method: &str, session: &str, delay: Duration) {
        self.arm(method, session, 0, Held::For(delay), true);
    }

    fn arm(&self, method: &str, session: &str, skip: usize, delay: Held, once: bool) {
        self.holds.lock().unwrap().push(Hold {
            method: method.to_owned(),
            session: session.to_owned(),
            skip,
            delay,
            once,
        });
    }

    /// Wait until a method request is sent from the mark on
    pub async fn until_sent(&self, mark: usize, method: &str) {
        self.until_sent_times(mark, method, 1).await;
    }

    /// Wait until a method request is sent that many times from the mark on
    pub async fn until_sent_times(&self, mark: usize, method: &str, times: usize) {
        let start = std::time::Instant::now();
        while count(&self.since(mark), method) < times {
            assert!(
                start.elapsed() < ANSWER_BOUND,
                "{method} not sent in {ANSWER_BOUND:?}: {:?}",
                self.since(mark)
            );
            tokio::time::sleep(POLL).await;
        }
    }

    /// Close the connection that sends the next method call on session,
    /// that request not passed on
    pub fn drop_on(&self, method: &str, session: &str) {
        self.drops
            .lock()
            .unwrap()
            .push((method.to_owned(), session.to_owned()));
    }

    /// Lose the next read of session and the one sent again after it
    pub fn lose_a_read(&self, session: &str) {
        self.drop_on("rtt.read", session);
        self.drop_on("rtt.read", session);
    }

    /// Set a params member of the next method call on session, the
    /// request logged as the server sent it
    pub fn rewrite_on(&self, method: &str, session: &str, member: &str, value: Value) {
        self.arm_rewrite(method, session, member, value, true);
    }

    /// opi-hub refuses the next pc read of session: the register name it
    /// gets is no string
    pub fn refuse_a_pc_read(&self, session: &str) {
        self.rewrite_on("debug.read_register", session, "name", Value::Null);
    }

    /// Set a top-level request member, such as `start_within_ms`, of the
    /// next method call on session, the request logged as the server sent it
    pub fn rewrite_request_on(&self, method: &str, session: &str, member: &str, value: Value) {
        self.arm_rewrite(method, session, member, value, false);
    }

    /// Arm one rewrite of the next method call on session
    fn arm_rewrite(
        &self,
        method: &str,
        session: &str,
        member: &str,
        value: Value,
        in_params: bool,
    ) {
        self.rewrites.lock().unwrap().push(Rewrite {
            method: method.to_owned(),
            session: session.to_owned(),
            member: member.to_owned(),
            value,
            in_params,
        });
    }

    /// From now on, every reply to a method call on session at address
    /// carries the result member as value, as a target that wrote it would
    pub fn answer_with(
        &self,
        method: &str,
        session: &str,
        address: Value,
        member: &str,
        value: Value,
    ) {
        self.answer_with_after(method, session, 0, address, member, value);
    }

    /// Answer as above once skip matching requests have passed
    pub fn answer_with_after(
        &self,
        method: &str,
        session: &str,
        skip: usize,
        address: Value,
        member: &str,
        value: Value,
    ) {
        self.answers.lock().unwrap().push(Answer {
            skip,
            method: method.to_owned(),
            session: session.to_owned(),
            address,
            member: member.to_owned(),
            value,
        });
    }

    /// Give the reads of session after the next stop these result members,
    /// one set for each read in turn, null cuts the connection at that read
    ///
    /// opi-hub's own `read_halt_seq` is taken out of all of them
    pub fn answer_after_stop(&self, session: &str, replies: &[Value]) {
        *self.after_stop.lock().unwrap() = Some(AfterStop {
            session: session.to_owned(),
            waited: false,
            stopped: false,
            replies: replies.iter().cloned().collect(),
        });
    }

    /// Arm an answer as `answer_with` does, in place of any armed answer
    /// to the same method, session and address
    pub fn answer_instead(
        &self,
        method: &str,
        session: &str,
        address: Value,
        member: &str,
        value: Value,
    ) {
        let mut answers = self.answers.lock().unwrap();
        answers.retain(|answer| {
            !(answer.method == method && answer.session == session && answer.address == address)
        });
        answers.push(Answer {
            skip: 0,
            method: method.to_owned(),
            session: session.to_owned(),
            address,
            member: member.to_owned(),
            value,
        });
    }

    /// Disarm every answer to method calls on session
    pub fn unanswer(&self, method: &str, session: &str) {
        self.answers
            .lock()
            .unwrap()
            .retain(|answer| !(answer.method == method && answer.session == session));
    }

    /// Close the relay connections that have sent a method call, as a
    /// network drop on them would, and keep the others open
    pub fn cut_where_sent(&self, method: &str) {
        for (sent, close) in self.senders.lock().unwrap().iter() {
            if sent == method {
                close.notify_one();
            }
        }
    }

    /// Close every open relay connection, as a dropped network does
    pub fn cut(&self) {
        self.pipes.lock().unwrap().abort_all();
    }

    /// Disarm every hold, replies already held keep their time
    pub fn release(&self) {
        self.holds.lock().unwrap().clear();
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        self.accept.abort_all();
        self.pipes.lock().unwrap().abort_all();
    }
}

/// Pipes of a relay whose both ends are not yet closed
fn still_open(pipes: &Mutex<JoinSet<()>>) -> usize {
    let mut pipes = pipes.lock().unwrap();
    while pipes.try_join_next().is_some() {}
    pipes.len()
}

/// What passed the relay, and when
type Seen = Arc<Mutex<Vec<(std::time::Instant, String)>>>;

/// Log of one relay connection into what the relay has seen
struct Passed {
    seen: Seen,
    methods: Mutex<HashMap<String, String>>, // Unanswered request id to its method
    last: Mutex<String>,                     // Method asked last
}

impl Passed {
    fn new(seen: &Seen) -> Self {
        Self {
            seen: Arc::clone(seen),
            methods: Mutex::default(),
            last: Mutex::default(),
        }
    }

    fn saw(&self, what: String) {
        let now = std::time::Instant::now();
        self.seen.lock().unwrap().push((now, what));
    }

    fn asked(&self, request: &Value, method: &str) {
        self.saw(format!("{method} asked"));
        let id = request["id"].to_string();
        self.methods.lock().unwrap().insert(id, method.to_owned());
        method.clone_into(&mut self.last.lock().unwrap());
    }

    fn answered(&self, message: &Message, held: bool) {
        if let Message::Text(text) = message
            && let Ok(reply) = serde_json::from_str::<Value>(text.as_str())
            && let Some(method) = self
                .methods
                .lock()
                .unwrap()
                .remove(&reply["id"].to_string())
        {
            let held = if held { ", held here" } else { "" };
            self.saw(format!("{method} answered{held}"));
        }
    }

    fn closed(&self) {
        self.saw(format!(
            "connection of {} closed",
            self.last.lock().unwrap()
        ));
    }
}

/// Forward whole frames both ways, replies to held requests sent late
async fn frame_pipe<S: AsyncRead + AsyncWrite + Unpin>(near: WebSocketStream<S>, pipe: FramePipe) {
    let Ok(far) = dial_hub_key(&pipe.hub.url, &pipe.hub.key_file).await else {
        return;
    };
    let close = Arc::new(tokio::sync::Notify::new());
    let closed = Arc::clone(&close);
    let (mut near_write, mut near_read) = near.split();
    let (mut far_write, mut far_read) = far.split();
    // Held request id to its delay
    let delays = Arc::new(Mutex::new(HashMap::<String, (Held, usize)>::new()));
    let marked = Arc::clone(&delays);
    // Answered request id to the result member and its value
    let answered = Arc::new(Mutex::new(HashMap::<String, Vec<(String, Value)>>::new()));
    let to_answer = Arc::clone(&answered);
    let notices = Arc::clone(&pipe.notices);
    let gate = pipe.gate.subscribe();
    let at_gate = Arc::clone(&pipe.at_gate);
    let log = &Passed::new(&pipe.seen);
    let up = async move {
        while let Some(Ok(mut message)) = near_read.next().await {
            if let Message::Text(text) = &message
                && let Ok(mut request) = serde_json::from_str::<Value>(text.as_str())
            {
                let sent = request["method"].as_str().map(str::to_owned);
                let params = request["params"].clone();
                let passes = pipe.arm_reply(&mut request, &mut message, &to_answer, &marked);
                // Told last: what a test arms on it is for later requests
                if let Some(method) = sent {
                    log.asked(&request, &method);
                    pipe.sent.lock().unwrap().push((method.clone(), params));
                    pipe.senders
                        .lock()
                        .unwrap()
                        .push((method, Arc::clone(&close)));
                }
                if !passes {
                    break;
                }
            }
            if far_write.send(message).await.is_err() {
                break;
            }
        }
        log.closed();
        let _ = far_write.close().await;
    };
    let (frames, mut due) = mpsc::unbounded_channel::<Message>();
    let down = async move {
        while let Some(Ok(mut message)) = far_read.next().await {
            if let Message::Text(text) = &message
                && let Ok(mut reply) = serde_json::from_str::<Value>(text.as_str())
                && let Some(members) = answered.lock().unwrap().remove(&reply["id"].to_string())
                && reply["result"].is_object()
            {
                for (member, value) in members {
                    reply["result"][member.as_str()] = value;
                }
                message = Message::Text(reply.to_string().into());
            }
            let delay =
                match &message {
                    Message::Text(text) => serde_json::from_str::<Value>(text.as_str())
                        .ok()
                        .and_then(|reply| match reply.get("id") {
                            Some(id) => delays.lock().unwrap().remove(&id.to_string()),
                            None => notices.lock().unwrap().map(|held| (Held::For(held), 0)),
                        }),
                    _ => None,
                };
            log.answered(&message, delay.is_some());
            if let Some((held, opened)) = delay {
                if matches!(held, Held::AtGate) {
                    at_gate.fetch_add(1, Ordering::SeqCst);
                }
                let frames = frames.clone();
                let mut gate = gate.clone();
                tokio::spawn(async move {
                    match held {
                        Held::For(delay) => tokio::time::sleep(delay).await,
                        Held::AtGate => {
                            let _ = gate.wait_for(|now| *now > opened).await;
                        }
                    }
                    let _ = frames.send(message);
                });
            } else if frames.send(message).is_err() {
                break;
            }
        }
    };
    let write = async move {
        while let Some(message) = due.recv().await {
            if near_write.send(message).await.is_err() {
                break;
            }
        }
    };
    tokio::select! {
        () = up => {}
        ((), ()) = async { tokio::join!(down, write) } => {}
        () = closed.notified() => {}
    }
}

/// Text never in the flood: digits, spaces, dots and newlines only
pub const NEVER: &str = "never printed";

/// Quiet wait that ends a read once the ticks are in
pub const IDLE_MS: u64 = 300;

/// Bytes of the raw test image
pub const IMAGE_BYTES: usize = 64;

/// Most bytes of the text a run to text waits for, as the server
pub const MAX_TEXT_BYTES: usize = 256;

/// Write the raw test image into the folder, its path
pub fn raw_image(folder: &Path) -> PathBuf {
    let path = folder.join("image.bin");
    std::fs::write(&path, [0x5a_u8; IMAGE_BYTES]).unwrap();
    path
}

/// Attach options of the other target over JTAG, held under reset
pub fn scenario_chip() -> Value {
    json!({"target": OTHER_TARGET, "transport": "jtag", "under_reset": true})
}

/// The base object with the members of extra added or replaced
pub fn merged(mut base: Value, extra: &Value) -> Value {
    if let (Some(base), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
        base.extend(extra.clone());
    }
    base
}

/// State and step of a text tool whose last status read was cut
pub const STATE_NOT_KNOWN: &str = "target state not known: opi_debug_stop_reason";

/// Call the tool with the reply after skip matching requests held long:
/// it answers not found, with the summary, inside the read end bound of the
/// whole call
pub async fn held_ends_on_time(
    mut rig: Rig,
    method: &str,
    skip: usize,
    tool: &str,
    arguments: Value,
    summary: &str,
) {
    rig.frames
        .hold_after(method, &rig.session, skip, HOLD_ALWAYS);
    let started = Instant::now();
    let mark = rig.frames.mark();
    let id = rig.mcp.send_call(tool, arguments).await;
    rig.frames.until_sent_times(mark, method, skip + 1).await;
    let result = rig.mcp.call_answer(id, tool).await;
    let whole = started.elapsed();
    assert!(!result.is_error(), "{}", result.0);
    assert_form(tool, &result);
    let reply = result.json();
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(reply["summary"], summary);
    // By design the answer reads the status once more, for at most 1 s, and
    // that read is held too; the wait starts one poll before its status read
    let (bound, halted) = if method == "session.status" {
        let more = Duration::from_millis(READ_FLOOR_MS).saturating_sub(HALT_POLL);
        (READ_END_BOUND + more, Value::Null)
    } else {
        (READ_END_BOUND, json!(false))
    };
    assert_eq!(reply.get("halted"), Some(&halted), "{reply}");
    let times = rig.frames.times(started);
    assert!(whole < bound, "{method}: {whole:?}{times}");
    rig.frames.release();
    assert!(rig.mcp.close().await.success());
}

/// Call until the answer is no busy refusal of this server
pub async fn once_free(mcp: &mut Mcp, tool: &str, arguments: Value) -> ToolResult {
    let start = Instant::now();
    loop {
        let result = mcp.call(tool, arguments.clone()).await;
        if !is_busy(&result) {
            return result;
        }
        assert!(start.elapsed() < ANSWER_BOUND, "{tool}: {}", result.0);
        tokio::time::sleep(POLL).await;
    }
}

/// Busy refusal text after the tool name
pub const BUSY_TEXT: &str =
    " is still running on this session; nothing was sent: call again when it has answered";

/// Whether the answer is a busy refusal of this server
pub fn is_busy(result: &ToolResult) -> bool {
    let failure = result.json();
    result.is_error()
        && failure["action"] == "retry_later"
        && failure["message"]
            .as_str()
            .is_some_and(|message| message.ends_with(BUSY_TEXT))
}

/// Target word reads as the new value once the fine phase read it
pub async fn word_moves_in_the_fine_phase(frames: &Frames, mark: usize, session: &str, word: &str) {
    frames.until_sent(mark, "debug.set_breakpoint").await;
    // One fine phase read sees the old word first
    let set = frames.mark();
    frames.until_sent(set, "debug.read_memory").await;
    frames.answer_with(
        "debug.read_memory",
        session,
        json!(WORD),
        "data",
        json!(word),
    );
}

/// Count of a method in the requests sent
pub fn count(sent: &[String], method: &str) -> usize {
    sent.iter().filter(|sent| *sent == method).count()
}

/// RTT opi-hub with a worker log, server through a frame relay, attached
pub struct Rig {
    pub _dir: TempDir,
    pub log: PathBuf,
    pub _hub: HubServerTask,
    pub frames: Frames,
    pub mcp: Mcp,
    pub session: String,
}

pub async fn rtt_rig(args: &[&str]) -> Rig {
    rtt_rig_reading(args, &[]).await
}

/// RTT rig whose server reads files inside the folders
pub async fn rtt_rig_reading(args: &[&str], folders: &[&Path]) -> Rig {
    rtt_rig_ticking(args, folders, STATUS_POLL_INTERVAL).await
}

/// RTT rig as above whose opi-hub polls status every tick
pub async fn rtt_rig_ticking(args: &[&str], folders: &[&Path], tick: Duration) -> Rig {
    let mut rig = rtt_rig_launched(args, tick, |url| launch_reading(url, folders)).await;
    rig.session = attached(&mut rig.mcp, json!({})).await;
    rig
}

/// Server on url that reads files inside the folders, if any
fn launch_reading(url: &str, folders: &[&Path]) -> Mcp {
    if folders.is_empty() {
        Mcp::at(url)
    } else {
        Mcp::reading(url, folders)
    }
}

/// RTT rig as above with no session attached, session left empty
pub async fn rtt_rig_unattached(args: &[&str], folders: &[&Path]) -> Rig {
    rtt_rig_launched(args, STATUS_POLL_INTERVAL, |url| {
        launch_reading(url, folders)
    })
    .await
}

/// RTT rig, attached, whose server reads the folders and takes each
/// pair after --accept-failed-checks
pub async fn rtt_rig_accepting(args: &[&str], folders: &[&Path], pairs: &[&str]) -> Rig {
    let mut rig = rtt_rig_launched(args, STATUS_POLL_INTERVAL, |url| {
        Mcp::accepting(url, folders, pairs)
    })
    .await;
    rig.session = attached(&mut rig.mcp, json!({})).await;
    rig
}

/// RTT rig with the server launch starts on the relay URL, no session
async fn rtt_rig_launched(args: &[&str], tick: Duration, launch: impl FnOnce(&str) -> Mcp) -> Rig {
    let (dir, log, hub) = logged_rtt_hub_ticking(args, tick).await;
    let (hub, frames, mcp) = relay_bench(hub, launch).await;
    Rig {
        _dir: dir,
        log,
        _hub: hub,
        frames,
        mcp,
        session: String::new(),
    }
}

/// Second client on the RTT text of session, subscribed, once one of its
/// reads from `from` is done
pub async fn rtt_observer(
    url: &str,
    session: &str,
    from: RttFromWord,
    done: impl Fn(&RttText) -> bool,
) -> Client {
    let session_id = session.parse().unwrap();
    let observer = client(url, "observer").await;
    let subscribe = RttSubscribeParams {
        session_id,
        channel: 0,
        control_block: None,
    };
    observer.call::<RttSubscribe>(subscribe).await.unwrap();
    let start = Instant::now();
    loop {
        let read = RttReadParams {
            session_id,
            channel: 0,
            from: RttFrom::Word(from),
            max_bytes: RttReadLimit::new(1024).unwrap(),
            wait_ms: RttWaitMs::default(),
            idle_ms: None,
            raw: false,
        };
        let read = observer.call::<RttRead>(read).await.unwrap();
        if done(&read) {
            return observer;
        }
        assert!(start.elapsed() < ANSWER_BOUND, "{read:?}");
        tokio::time::sleep(POLL).await;
    }
}

/// Unsubscribe and close the observer, so it keeps no text coming
pub async fn leave_rtt(observer: Client, session: &str) {
    let params = RttUnsubscribeParams {
        session_id: session.parse().unwrap(),
        channel: 0,
    };
    observer.call::<RttUnsubscribe>(params).await.unwrap();
    observer.close().await;
}

/// Wait until opi-hub says that it read all text before the halt
pub async fn until_all_text_read(url: &str, session: &str) {
    let all_read = |read: &RttText| read.read_halt_seq.is_some();
    let observer = rtt_observer(url, session, RttFromWord::Latest, all_read).await;
    leave_rtt(observer, session).await;
}

/// Wait until worker log holds count named commands
pub async fn until_logged(log: &Path, command: &str, count: usize) {
    let start = std::time::Instant::now();
    while commands(log, command) < count {
        assert!(
            start.elapsed() < ANSWER_BOUND,
            "{command} not logged {count} times in {ANSWER_BOUND:?}: {:?}",
            log_lines(log)
        );
        tokio::time::sleep(POLL).await;
    }
}

/// Attach to scripted probe with options, returns the answer
pub async fn attach(mcp: &mut Mcp, options: Value) -> Value {
    let arguments = merged(json!({"probe": PROBE, "target": TARGET}), &options);
    mcp.ok("opi_session_attach", arguments).await
}

/// Attach answers on two probes, the first short, the second whole
pub async fn short_and_whole_attach(mcp: &mut Mcp) -> (Value, Value) {
    let short = attach(mcp, json!({"probe": "scripted-probe-0"})).await;
    let whole = attach(mcp, json!({"probe": "scripted-probe-1", "detail": true})).await;
    (short, whole)
}

/// The pair that allows the scripted probe as TARGET
pub fn pair() -> String {
    format!("{PROBE}={TARGET}")
}

/// The receipt the server offers for the scripted session
pub fn receipt() -> Value {
    json!({"target": TARGET, "checks": ["regions_overlap"], "probe": PROBE})
}

/// Call id of a memory write that holds the pick lock until `open_gate`
pub async fn pick_gated_by_a_write(rig: &mut Rig) -> i64 {
    rig.frames.gate_once("session.attach", "");
    let (_, writing) = send_into_the_hold(rig, "opi_memory_write", write(), "session.attach").await;
    writing
}

/// `opi_memory_write` arguments of one word at RAM, no session named
pub fn write() -> Value {
    json!({"address": RAM, "data": "a1b2c3d4"})
}

/// `write()` on a session, with the receipt when given
pub fn write_on(session: Value, receipt: Option<Value>) -> Value {
    let mut arguments = write();
    arguments["session_id"] = session;
    if let Some(receipt) = receipt {
        arguments["accept_failed_checks"] = receipt;
    }
    arguments
}

/// Raw image `opi_flash_program` or `opi_flash_verify` on a session with an optional receipt
pub fn flash_on(session: Value, image: &Path, receipt: Option<Value>) -> Value {
    let mut arguments = json!({"path": image, "format": "raw", "base_address": FLASH});
    arguments["session_id"] = session;
    if let Some(receipt) = receipt {
        arguments["accept_failed_checks"] = receipt;
    }
    arguments
}

/// A receipt refused by the server, nothing sent past the guard
pub fn assert_receipt_refused(result: &ToolResult) {
    assert_argument_refused(result, "accept_failed_checks");
}

/// A call refused on the named argument, to fix and send again
pub fn assert_argument_refused(result: &ToolResult, argument: &str) {
    assert!(result.is_error(), "{}", result.0);
    let refusal = result.json();
    assert_eq!(refusal["argument"], argument, "{refusal}");
    assert_eq!(refusal["action"], "fix_request", "{refusal}");
}

/// Drops the named members of an answer
pub fn without(answer: &mut Value, members: &[&str]) {
    if let Some(fields) = answer.as_object_mut() {
        for member in members {
            fields.remove(*member);
        }
    }
}

/// Output of the server run to its exit, stdin closed
pub fn exit_of(args: &[&str]) -> Output {
    Command::new(SERVER)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// Attach to scripted probe with options, returns session id
pub async fn attached(mcp: &mut Mcp, options: Value) -> String {
    attached_id(&attach(mcp, options).await).to_owned()
}

/// Session id of an attach answer
pub fn attached_id(attached: &Value) -> &str {
    attached["status"]["session_id"]
        .as_str()
        .unwrap_or_else(|| panic!("no session id: {attached}"))
}

/// Event is result of operation kind
pub fn is_result_of(event: &Value, kind: &str) -> bool {
    event["method"] == "session.operation"
        && event["params"]["phase"] == "result"
        && event["params"]["operation"]["kind"] == kind
}

/// Flash the raw image in folder at FLASH, wait for its result
///
///   return: events read up to the result and summed lost count
pub async fn flash_events(mcp: &mut Mcp, session: &str, folder: &Path) -> (Vec<Value>, u64) {
    let image = raw_image(folder);
    let answer = mcp
        .ok("opi_flash_program", flash_on(json!(session), &image, None))
        .await;
    assert!(answer.is_object(), "{answer}");
    let flash_result = |event: &Value| is_result_of(event, "flash.program");
    let (events, lost) = mcp.events_until(flash_result).await;
    assert!(
        events.iter().any(flash_result),
        "no flash.program result: lost {lost}, {events:?}"
    );
    (events, lost)
}

/// Read the kept tick text once, so later reads wait at the cursor
pub async fn drained(mcp: &mut Mcp, session: &str) -> Value {
    let answer = mcp
        .ok(
            "opi_rtt_read",
            json!({"session_id": session, "timeout_ms": 2000, "idle_ms": IDLE_MS}),
        )
        .await;
    assert_eq!(answer["text"], TICKS, "{answer}");
    answer
}

/// Tool call refused naming argument and problem, nothing connected
pub async fn refused(mcp: &mut Mcp, tool: &str, arguments: Value, name: &str, problem: &str) {
    let result = mcp.call(tool, arguments.clone()).await;
    assert!(result.is_error(), "{arguments}: {}", result.0);
    assert_eq!(result.json()["argument"], name, "{arguments}: {}", result.0);
    assert!(result.text().contains(problem), "{arguments}: {}", result.0);
    assert!(!result.text().contains("cannot connect"), "{}", result.0);
}

/// Loopback URL with no listener
pub fn dead_url() -> String {
    let (listener, url) = stall::stalled_url();
    drop(listener);
    record(&url, test_keys());
    url
}

/// Loopback URL whose listener is held and never accepted, its URL
/// recorded with a valid key
pub fn stalled_url() -> (std::net::TcpListener, String) {
    let (listener, url) = stall::stalled_url();
    record(&url, test_keys());
    (listener, url)
}

/// Loopback URL whose server upgrades each connection, then never answers
pub async fn silent_url() -> String {
    let (stand_in, url) = recorded_stand_in().await;
    tokio::spawn(async move {
        // Kept open: a dropped socket would close the connection
        let mut held = Vec::new();
        loop {
            if let Ok(socket) = stand_in.accept().await {
                held.push(socket);
            }
        }
    });
    url
}

/// Valid arguments for one of the four polled tools
pub fn polled_arguments(tool: &str, session: &str, timeout_ms: u64) -> Value {
    match tool {
        "opi_debug_wait_halt" => json!({"session_id": session, "timeout_ms": timeout_ms}),
        "opi_debug_run_until" => json!({
            "session_id": session,
            "address": RAM,
            "until": {"address": RAM, "at_least": 1},
            "timeout_ms": timeout_ms
        }),
        "opi_debug_run_to" => {
            json!({"session_id": session, "address": FLASH, "timeout_ms": timeout_ms})
        }
        "opi_debug_run_to_text" => {
            json!({"session_id": session, "text": "ready", "timeout_ms": timeout_ms})
        }
        other => panic!("{other} is not a polled tool"),
    }
}

/// RTT rig with no session attached, and the hub URL
///
/// Server connected, rig session left empty
pub async fn unpicked(folders: &[&Path]) -> (Rig, String) {
    let mut rig = rtt_rig_unattached(&["rtt"], folders).await;
    rig.mcp.ok("opi_session_list", json!({})).await;
    let Rig { _hub: hub, .. } = &rig;
    let hub_url = url(hub);
    (rig, hub_url)
}

/// Picking rig as below whose server reads no folder
pub async fn picking(tool: &str) -> (Rig, String) {
    picking_in(tool, &[]).await
}

/// Unpicked rig for the pick of the tool, and the hub URL
///
/// A read tool finds one free probe, so its pick would attach
/// A change tool finds one unowned session, so its pick would acquire it
pub async fn picking_in(tool: &str, folders: &[&Path]) -> (Rig, String) {
    let (mut rig, hub_url) = unpicked(folders).await;
    if !READ_TOOLS.contains(&tool) {
        rig.session = id(unowned_session(&hub_url).await);
    }
    (rig, hub_url)
}

/// No-session arguments of a polled or plain tool or `opi_rtt_read`
///
/// The caller sets the path of a `opi_flash_program`
pub fn unnamed(tool: &str, timeout_ms: u64) -> Value {
    let mut call = match tool {
        "opi_rtt_read" => json!({"timeout_ms": timeout_ms}),
        "opi_debug_halt" | "opi_debug_stop_reason" => json!({}),
        "opi_register_read" => json!({"name": "pc"}),
        "opi_memory_read" => json!({"address": RAM, "length": 4}),
        "opi_memory_write" => write(),
        "opi_flash_program" => json!({"format": "raw", "base_address": FLASH}),
        "opi_breakpoint_set" => json!({"address": FLASH}),
        polled => polled_arguments(polled, "", timeout_ms),
    };
    call.as_object_mut().unwrap().remove("session_id");
    call
}

/// Pick ended at the read end as a timeout error, with no text
pub fn assert_pick_timed_out(result: &ToolResult, elapsed: Duration, times: &str) {
    assert!(
        elapsed >= Duration::from_millis(READ_FLOOR_MS),
        "{elapsed:?}"
    );
    assert!(elapsed < READ_END_BOUND, "{elapsed:?}{times}");
    let error = result.json();
    assert!(result.is_error(), "{error}");
    assert_eq!(error["action"], "retry_later", "{error}");
    assert_eq!(error["timeout_ms"], SHORT_WAIT_MS, "{error}");
    assert!(error.get("text").is_none(), "{error}");
}

/// A pick on a held session list is cut at the read end of the call
///
/// Nothing sent after the list: no attach, acquire or later call
pub async fn pick_cut_at_the_read_end(tool: &str) {
    let (mut rig, _) = picking(tool).await;
    rig.frames.hold_once("session.list", "", HOLD_ALWAYS);
    let mark = rig.frames.mark();
    let started = Instant::now();
    let result = rig.mcp.call(tool, unnamed(tool, SHORT_WAIT_MS)).await;
    let elapsed = started.elapsed();
    assert_pick_timed_out(&result, elapsed, &rig.frames.times(started));
    assert!(result.json().get("note").is_none(), "{}", result.0);
    assert_eq!(rig.frames.since(mark), ["session.list"]);
    rig.frames.release();
    assert!(rig.mcp.close().await.success());
}

/// A cancel in a pick on a held session list sends nothing after it,
/// and the next read is on time
pub async fn pick_cancel_sends_nothing(tool: &str) {
    let images = tempfile::tempdir().unwrap();
    let image = raw_image(images.path());
    let (rig, hub_url) = picking_in(tool, &[images.path()]).await;
    let mut arguments = unnamed(tool, LONG_WAIT_MS);
    if tool == "opi_flash_program" {
        arguments["path"] = json!(image);
    }
    cancel_in_a_held_pick(rig, &hub_url, tool, arguments, "session.list").await;
}

/// A cancel in a held pick sends nothing and the next read is on time
pub async fn cancel_in_a_held_pick(
    mut rig: Rig,
    hub_url: &str,
    tool: &str,
    arguments: Value,
    method: &str,
) {
    rig.frames.gate_once(method, "");
    let waiting = cancel_in_the_hold(&mut rig, tool, arguments, method).await;
    // Probe still free for a read tool, attach it from another client
    let other = client(hub_url, "other").await;
    if rig.session.is_empty() {
        rig.session = id(scripted_session(&other).await.id());
    }
    next_read_on_time_and_no_answer(&mut rig, tool, waiting, std::time::Instant::now()).await;
    other.close().await;
    assert!(rig.mcp.close().await.success());
}

/// Cancel in held first subscribe sends nothing
pub async fn connect_cancel_sends_nothing(tool: &str, arguments: Value) {
    let mut rig = rtt_rig_unattached(&["rtt"], &[]).await;
    let Rig { _hub: hub, .. } = &rig;
    let hub_url = url(hub);
    let mut arguments = arguments;
    if tool != "opi_session_attach" {
        rig.session = id(unowned_session(&hub_url).await);
        arguments["session_id"] = json!(rig.session);
    }
    cancel_in_a_held_pick(rig, &hub_url, tool, arguments, "session.subscribe").await;
}

/// Arguments of a text read that names block A
pub fn block_a_read() -> Value {
    json!({"control_block": BLOCK_A, "timeout_ms": 2000, "idle_ms": 300})
}

/// Text read once with block A, its answer
pub async fn read_block_a(rig: &mut Rig) -> Value {
    let arguments = merged(json!({"session_id": rig.session}), &block_a_read());
    rig.mcp.ok("opi_rtt_read", arguments).await
}

/// Text read once with block A, then unsubscribes held, its answer
pub async fn block_a_then_held_unsubscribe(rig: &mut Rig) -> Value {
    let first = read_block_a(rig).await;
    rig.frames
        .hold("rtt.unsubscribe", &rig.session, HOLD_ALWAYS);
    first
}

/// Send a call, wait until its held method is sent: the mark, call id
pub async fn send_into_the_hold(
    rig: &mut Rig,
    tool: &str,
    arguments: Value,
    method: &str,
) -> (usize, i64) {
    let mark = rig.frames.mark();
    let id = rig.mcp.send_call(tool, arguments).await;
    rig.frames.until_sent(mark, method).await;
    (mark, id)
}

/// Cancel a call whose method is held at the gate, its call id
///
/// Nothing sent past the hold, nothing flashed
pub async fn cancel_in_the_hold(rig: &mut Rig, tool: &str, arguments: Value, method: &str) -> i64 {
    let (mark, waiting) = send_into_the_hold(rig, tool, arguments, method).await;
    cancel_already_held(rig, waiting).await;
    let all = rig.frames.since(mark);
    assert_ne!(count(&all, method), 0, "{all:?}");
    waiting
}

/// Cancel a call held at the gate, then open it: nothing sent, nothing flashed
pub async fn cancel_already_held(rig: &mut Rig, waiting: i64) {
    let after = rig.frames.mark();
    rig.mcp.cancel(waiting).await;
    // Answered now, so a call that missed the cancel sends more
    rig.frames.open_gate();
    tokio::time::sleep(QUIET).await;
    let sent = rig.frames.since(after);
    assert!(sent.is_empty(), "sent after the cancel: {sent:?}");
    assert_eq!(commands(&rig.log, "flash_program"), 0);
}

/// Send a call and hold the status it reads after its halt: the mark, call id
pub async fn send_into_the_status_after_the_halt(
    mcp: &mut Mcp,
    frames: &Frames,
    session: &str,
    (tool, arguments): (&str, Value),
    hold: Duration,
) -> (usize, i64) {
    // The halt is answered once the status after it is held
    frames.gate_once("debug.halt", session);
    let mark = frames.mark();
    let id = mcp.send_call(tool, arguments).await;
    frames.until_sent(mark, "debug.halt").await;
    let polled = count(&frames.since(mark), "session.status");
    frames.hold_once("session.status", session, hold);
    frames.open_gate();
    until_statuses(frames, mark, polled + 1).await;
    (mark, id)
}

/// Cancel in that status read ends the call at once, nothing set or run
pub async fn cancel_in_the_status_after_the_halt(
    mcp: &mut Mcp,
    frames: &Frames,
    session: &str,
    tool: &str,
    arguments: Value,
) {
    let (_, id) =
        send_into_the_status_after_the_halt(mcp, frames, session, (tool, arguments), HOLD_LONG)
            .await;
    let after = frames.mark();
    let cancelled = Instant::now();
    mcp.cancel(id).await;
    // The session is busy until the cancelled call ends
    let next = once_free(mcp, "opi_debug_halt", json!({"session_id": session})).await;
    let elapsed = cancelled.elapsed();
    assert!(!next.is_error(), "{}", next.0);
    assert!(
        elapsed < Duration::from_millis(READ_FLOOR_MS),
        "{elapsed:?}"
    );
    unanswered(mcp, id, tool).await;
    let sent = frames.since(after);
    for method in ["debug.set_breakpoint", "debug.run"] {
        assert_eq!(count(&sent, method), 0, "{sent:?}");
    }
}

/// Next read reply, on time and not busy, with the cancelled call silent
pub async fn next_read_on_time_and_no_answer(
    rig: &mut Rig,
    tool: &str,
    waiting: i64,
    started: std::time::Instant,
) -> Value {
    let next = rig
        .mcp
        .ok(
            "opi_rtt_read",
            json!({"session_id": rig.session, "timeout_ms": SHORT_WAIT_MS, "idle_ms": 50}),
        )
        .await;
    let elapsed = started.elapsed();
    let times = rig.frames.times(started);
    assert!(
        elapsed < TIMEOUT_END_BOUND,
        "next read took {elapsed:?}{times}"
    );
    assert!(next.get("busy").is_none(), "{next}");
    unanswered(&mut rig.mcp, waiting, tool).await;
    next
}

/// No answer to a cancelled call, MCP drops it
pub async fn unanswered(mcp: &mut Mcp, id: i64, tool: &str) {
    if let Ok(answer) = tokio::time::timeout(QUIET, mcp.call_answer(id, tool)).await {
        panic!("cancelled call answered: {}", answer.0);
    }
}

/// Value of --hub in server arguments, either spelling
fn hub_argument<'a>(args: &[&'a str]) -> Option<&'a str> {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if *arg == "--hub" {
            return args.next().copied();
        }
        if let Some(hub) = arg.strip_prefix("--hub=") {
            return Some(hub);
        }
    }
    None
}

/// Built server on piped stdio with scripted MCP client
#[derive(Debug)]
pub struct Mcp {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::UnboundedReceiver<String>,
    /// Every server stdout line
    seen: Arc<Mutex<Vec<String>>>,
    /// Answers read while awaiting another id
    held: Vec<Value>,
    next_id: i64,
    /// Every server stderr line, when captured
    errors: Option<Arc<Mutex<Vec<String>>>>,
    /// Empty run folder of a URL with none recorded, lives with the child
    _run_dir: Option<TempDir>,
}

impl Mcp {
    /// Run server with hub URL
    pub fn at(url: &str) -> Self {
        Self::start(&["--hub", url], &[])
    }

    /// Run server with hub URL, its stderr lines kept
    pub fn capturing(url: &str) -> Self {
        Self::launch(&["--hub", url], &[], true)
    }

    /// Run server with hub URL, reading files only inside the folders
    pub fn reading(url: &str, folders: &[&Path]) -> Self {
        let args = reading_args(url, folders);
        Self::launch(
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
            &[],
            false,
        )
    }

    /// Run server with hub URL and folders, taking each pair after
    /// --accept-failed-checks
    pub fn accepting(url: &str, folders: &[&Path], pairs: &[&str]) -> Self {
        let mut args = reading_args(url, folders);
        for pair in pairs {
            args.push("--accept-failed-checks".to_owned());
            args.push((*pair).to_owned());
        }
        Self::launch(
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
            &[],
            false,
        )
    }

    /// Run server with hub URL and folders, its stderr lines kept
    pub fn capturing_reading(url: &str, folders: &[&Path]) -> Self {
        let args = reading_args(url, folders);
        Self::launch(
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
            &[],
            true,
        )
    }

    /// Server stderr lines so far, when captured
    pub fn stderr_lines(&self) -> Vec<String> {
        self.errors
            .as_ref()
            .expect("stderr is captured")
            .lock()
            .unwrap()
            .clone()
    }

    /// Server stderr lines once done holds for them, or at the bound
    pub async fn stderr_until(&self, done: impl Fn(&[String]) -> bool) -> Vec<String> {
        let deadline = Instant::now() + STDERR_BOUND;
        loop {
            let lines = self.stderr_lines();
            if done(&lines) || Instant::now() > deadline {
                return lines;
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Run server with args and env and no other OPI variables
    pub fn start(args: &[&str], env: &[(&str, OsString)]) -> Self {
        Self::launch(args, env, false)
    }

    /// Run server with args and env, its stderr lines kept when capture
    pub fn launch(args: &[&str], env: &[(&str, OsString)], capture: bool) -> Self {
        let mut command = tokio::process::Command::new(SERVER);
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if capture {
                Stdio::piped()
            } else {
                Stdio::inherit()
            })
            .kill_on_drop(true);
        for name in REMOVED {
            command.env_remove(name);
        }
        for (name, value) in env {
            command.env(name, value);
        }
        let mut empty_run_dir = None;
        if !env.iter().any(|(name, _)| *name == "OPI_HUB_DATA_DIR")
            && let Some(hub) = hub_argument(args)
        {
            let run_dir = run_dir_of(hub).unwrap_or_else(|| {
                let empty = tempfile::tempdir().unwrap();
                let path = empty.path().to_owned();
                empty_run_dir = Some(empty);
                path
            });
            command.env("OPI_HUB_DATA_DIR", run_dir);
        }
        let mut child = command.spawn().expect("opi-mcp starts");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (sender, lines) = mpsc::unbounded_channel();
        let record = Arc::clone(&seen);
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                record.lock().unwrap().push(line.clone());
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let errors = child.stderr.take().map(|stderr| {
            let errors = Arc::new(Mutex::new(Vec::new()));
            let record = Arc::clone(&errors);
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    record.lock().unwrap().push(line);
                }
            });
            errors
        });
        Self {
            child,
            stdin,
            lines,
            seen,
            held: Vec::new(),
            next_id: 1,
            errors,
            _run_dir: empty_run_dir,
        }
    }

    /// Write message as one line
    pub async fn send(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().expect("stdin is open");
        let mut line = serde_json::to_vec(message).unwrap();
        line.push(b'\n');
        stdin.write_all(&line).await.unwrap();
        stdin.flush().await.unwrap();
    }

    /// Cancel request sent as id with notifications/cancelled,
    /// and wait until the server has taken it
    pub async fn cancel(&mut self, id: i64) {
        self.send(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {"requestId": id},
        }))
        .await;
        // Messages are taken in order, so the cancel before the answer
        self.request("ping", json!({})).await;
    }

    /// Send request and return response, skip notifications
    pub async fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.send_request(method, params).await;
        self.answer(id, method).await
    }

    /// Send request without waiting, returns id
    pub async fn send_request(&mut self, method: &str, params: Value) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        id
    }

    /// Response to request id, skip notifications, keep other answers
    pub async fn answer(&mut self, id: i64, method: &str) -> Value {
        if let Some(at) = self.held.iter().position(|held| held["id"] == json!(id)) {
            return self.held.swap_remove(at);
        }
        loop {
            let line = tokio::time::timeout(ANSWER_BOUND, self.lines.recv())
                .await
                .unwrap_or_else(|_| panic!("no answer to {method} in {ANSWER_BOUND:?}"))
                .unwrap_or_else(|| panic!("opi-mcp closed stdout before answering {method}"));
            let message: Value = serde_json::from_str(&line)
                .unwrap_or_else(|error| panic!("stdout line is not JSON ({error}): {line}"));
            if message["id"] == json!(id) {
                return message;
            }
            if message.get("id").is_some() {
                self.held.push(message);
            }
        }
    }

    /// Initialize at protocol 2025-06-18, returns initialize result
    pub async fn initialize(&mut self) -> Value {
        let response = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "scripted-agent", "version": "0.0.0"},
                }),
            )
            .await;
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
        response["result"].clone()
    }

    /// Listed tools
    pub async fn tools(&mut self) -> Vec<Value> {
        let response = self.request("tools/list", json!({})).await;
        response["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("tools/list has no tools: {response}"))
            .clone()
    }

    /// Call tool, returns whole response
    pub async fn call_raw(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
            .await
    }

    /// Send tool call without waiting, returns id
    pub async fn send_call(&mut self, name: &str, arguments: Value) -> i64 {
        self.send_request("tools/call", json!({"name": name, "arguments": arguments}))
            .await
    }

    /// Result of tool call sent as id, must be a result
    pub async fn call_answer(&mut self, id: i64, name: &str) -> ToolResult {
        let response = self.answer(id, name).await;
        let result = response
            .get("result")
            .unwrap_or_else(|| panic!("{name} answered no result: {response}"));
        let result = ToolResult(result.clone());
        if result.is_error() {
            assert_error_form(name, &result);
        }
        assert_new_names(name, &result.json());
        result
    }

    /// Call tool that must return a result
    pub async fn call(&mut self, name: &str, arguments: Value) -> ToolResult {
        let response = self.call_raw(name, arguments).await;
        let result = response
            .get("result")
            .unwrap_or_else(|| panic!("{name} answered no result: {response}"));
        let result = ToolResult(result.clone());
        if result.is_error() {
            assert_error_form(name, &result);
        }
        assert_new_names(name, &result.json());
        result
    }

    /// Call tool that must succeed in the form of its tool, returns JSON
    pub async fn ok(&mut self, name: &str, arguments: Value) -> Value {
        let result = self.call(name, arguments).await;
        assert!(!result.is_error(), "{name} failed: {}", result.0);
        assert_form(name, &result);
        result.json()
    }

    /// Read feed until awaited event or lost count, bounded
    ///
    ///   return: events read and summed lost count
    pub async fn events_until(&mut self, awaited: impl Fn(&Value) -> bool) -> (Vec<Value>, u64) {
        let start = std::time::Instant::now();
        let (mut events, mut lost) = (Vec::new(), 0);
        loop {
            let feed = self.ok("opi_events_read", json!({})).await;
            assert_eq!(feed["lost_unknown"], false, "{feed}");
            lost += feed["lost"].as_u64().unwrap();
            let read = feed["events"].as_array().unwrap();
            let seen = read.iter().any(&awaited);
            events.extend(read.iter().cloned());
            if seen || lost > 0 {
                return (events, lost);
            }
            assert!(
                start.elapsed() < ANSWER_BOUND,
                "awaited event not in the feed in {ANSWER_BOUND:?}; lost {lost}, {events:?}"
            );
            tokio::time::sleep(POLL).await;
        }
    }

    /// Close stdin and wait for exit, bounded
    pub async fn close(mut self) -> ExitStatus {
        drop(self.stdin.take());
        tokio::time::timeout(EXIT_BOUND, self.child.wait())
            .await
            .unwrap_or_else(|_| {
                panic!("opi-mcp did not end within {EXIT_BOUND:?} of stdin closing")
            })
            .unwrap()
    }

    /// Stdout lines so far
    pub fn stdout_lines(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

/// Listed tool of the name, panics naming the listed ones
pub fn tool_named<'a>(tools: &'a [Value], name: &str) -> &'a Value {
    let name_of = |tool: &'a Value| &tool["name"];
    tools
        .iter()
        .find(|tool| name_of(tool) == name)
        .unwrap_or_else(|| {
            let names: Vec<_> = tools.iter().map(name_of).collect();
            panic!("{name} is not listed: {names:?}")
        })
}

/// Tool call result
#[derive(Debug, Clone)]
pub struct ToolResult(pub Value);

impl ToolResult {
    pub fn is_error(&self) -> bool {
        self.0["isError"] == true
    }

    /// Text content
    pub fn text(&self) -> String {
        self.0["content"]
            .as_array()
            .and_then(|content| content.first())
            .and_then(|block| block["text"].as_str())
            .unwrap_or_else(|| panic!("no text content: {}", self.0))
            .to_owned()
    }

    /// Text content as JSON
    pub fn json(&self) -> Value {
        let text = self.text();
        serde_json::from_str(&text).unwrap_or_else(|error| panic!("not JSON ({error}): {text}"))
    }
}

/// Session id as tools take it
pub fn id(session: SessionId) -> String {
    session.to_string()
}

/// opi-hub behind a frame relay, MCP through the relay
pub async fn held_bench(args: &[&str]) -> (HubServerTask, Frames, Mcp) {
    held_bench_with(args, Mcp::at).await
}

/// Bench as above, the server started by launch with the relay URL
pub async fn held_bench_with(
    args: &[&str],
    launch: impl FnOnce(&str) -> Mcp,
) -> (HubServerTask, Frames, Mcp) {
    relay_bench(hub(args).await, launch).await
}

/// Relay to hub, the server started by launch with the relay URL
pub async fn relay_bench(
    hub: HubServerTask,
    launch: impl FnOnce(&str) -> Mcp,
) -> (HubServerTask, Frames, Mcp) {
    let frames = Frames::to(&hub).await;
    let mut mcp = launch(&frames.url());
    mcp.initialize().await;
    (hub, frames, mcp)
}

/// Session status from session list
pub async fn status(mcp: &mut Mcp, session: SessionId) -> Value {
    let list = mcp.ok("opi_session_list", json!({})).await;
    list["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|status| status["session_id"] == id(session))
        .cloned()
        .unwrap_or_else(|| panic!("{session} is not listed: {list}"))
}

/// Result of a call without params, read by a client never attached
pub async fn reference_read<C: Call<Params = ()>>(url: &str) -> Value {
    let reference = client(url, "reference").await;
    serde_json::to_value(reference.call::<C>(()).await.unwrap()).unwrap()
}

/// Session status a client that never attached reads
pub async fn session_status_of(url: &str, session: &str) -> Value {
    let reference = client(url, "reference").await;
    let status = reference
        .session(session.parse().unwrap())
        .status()
        .await
        .unwrap();
    serde_json::to_value(status).unwrap()
}

/// Named members of an object, null and missing ones left out
fn kept(whole: &Value, names: &[&str]) -> Value {
    let members = names
        .iter()
        .filter(|name| !whole[**name].is_null())
        .map(|name| ((*name).to_owned(), whole[*name].clone()))
        .collect();
    Value::Object(members)
}

/// Named members of a member object, or null when it is null
fn kept_in(whole: &Value, member: &str, names: &[&str]) -> Value {
    if whole[member].is_null() {
        Value::Null
    } else {
        kept(&whole[member], names)
    }
}

/// Short session from a whole hub session status
pub fn short_session(whole: &Value) -> Value {
    let mut short = kept(
        whole,
        &[
            "session_id",
            "run_state",
            "stop_reason",
            "detached_reason",
            "gdb_address",
            "flash_uncertain_since_ms",
        ],
    );
    let nested = [
        (
            "controller",
            kept_in(whole, "controller", &["role", "client_id"]),
        ),
        (
            "target",
            kept_in(whole, "target", &["probe_rs_target", "identity_warning"]),
        ),
        ("probe", kept_in(whole, "probe", &["selector"])),
    ];
    for (name, value) in nested {
        if !value.is_null() {
            short[name] = value;
        }
    }
    short
}

/// Short opi-hub status from a whole one
pub fn short_hub(whole: &Value) -> Value {
    kept(
        whole,
        &["api_version", "hub_version", "endpoint", "logging"],
    )
}

/// Short probe list from a whole one
pub fn short_probes(whole: &Value) -> Value {
    let probes: Vec<Value> = whole["probes"]
        .as_array()
        .unwrap_or_else(|| panic!("no probes: {whole}"))
        .iter()
        .map(|probe| {
            kept(
                probe,
                &[
                    "selector",
                    "serial",
                    "kind",
                    "session_id",
                    "attaching",
                    "access",
                ],
            )
        })
        .collect();
    json!({"probes": probes})
}

/// Short session list from a whole one
pub fn short_sessions(whole: &Value) -> Value {
    let sessions: Vec<Value> = whole["sessions"]
        .as_array()
        .unwrap_or_else(|| panic!("no sessions: {whole}"))
        .iter()
        .map(short_session)
        .collect();
    json!({"sessions": sessions})
}

/// Wait until session has no controller
pub async fn until_unheld(mcp: &mut Mcp, session: SessionId) {
    let start = Instant::now();
    loop {
        let status = status(mcp, session).await;
        if status["controller"].is_null() {
            return;
        }
        assert!(
            start.elapsed() < ANSWER_BOUND,
            "{session} still held after {ANSWER_BOUND:?}: {status}"
        );
        tokio::time::sleep(POLL).await;
    }
}

/// Wait until the session reads recovering, fail if not listed
pub async fn until_recovering(mcp: &mut Mcp, session: SessionId) {
    until_run_state(mcp, session, "recovering").await;
}

/// Session status once it reads the run state, fail if not listed
pub async fn until_run_state(mcp: &mut Mcp, session: SessionId, run_state: &str) -> Value {
    let start = Instant::now();
    loop {
        let status = status(mcp, session).await;
        if status["run_state"] == run_state {
            return status;
        }
        assert!(
            start.elapsed() < ANSWER_BOUND,
            "{session} never {run_state} in {ANSWER_BOUND:?}: {status}"
        );
        tokio::time::sleep(POLL).await;
    }
}

/// Another client opens a session whose read loses the worker
///
///   return: opener and session id
///
/// The hub runs a crashing scenario
pub async fn lose_worker_at(url: &str) -> (Client, SessionId) {
    let opener = client(url, "opener").await;
    let session = scripted_session(&opener).await;
    let id = session.id();
    let _ = session.read_memory(RAM, 4, None).await;
    (opener, id)
}

/// Shape of JSON values: member names and types, no values
///
/// Member some objects lack: name ends in ?
/// Scalar types at one place: sorted, joined with |
/// Array: one shape of all its elements, [] when none seen
/// Object or array beside another type: a one-of list
pub fn shape(values: &[Value]) -> Value {
    #[derive(Default)]
    struct Shape {
        scalars: std::collections::BTreeSet<&'static str>,
        /// Member shapes, true when some object lacked the member
        object: Option<std::collections::BTreeMap<String, (Shape, bool)>>,
        /// An array was seen here
        array: bool,
        /// Shape of all array elements, None when no element was seen
        elements: Option<Box<Shape>>,
    }

    fn add(shape: &mut Shape, value: &Value) {
        match value {
            Value::Array(items) => {
                shape.array = true;
                for item in items {
                    add(shape.elements.get_or_insert_with(Box::default), item);
                }
            }
            Value::Object(members) => {
                let first = shape.object.is_none();
                let known = shape.object.get_or_insert_with(Default::default);
                for (name, (_, optional)) in known.iter_mut() {
                    if !members.contains_key(name) {
                        *optional = true;
                    }
                }
                for (name, member) in members {
                    let entry = known
                        .entry(name.clone())
                        .or_insert_with(|| (Shape::default(), !first));
                    add(&mut entry.0, member);
                }
            }
            scalar => {
                shape.scalars.insert(type_name(scalar));
            }
        }
    }

    fn render(shape: &Shape) -> Value {
        let mut kinds = Vec::new();
        if !shape.scalars.is_empty() {
            let names: Vec<&str> = shape.scalars.iter().copied().collect();
            kinds.push(Value::String(names.join("|")));
        }
        if let Some(members) = &shape.object {
            let rendered = members
                .iter()
                .map(|(name, (member, optional))| {
                    let name = if *optional {
                        format!("{name}?")
                    } else {
                        name.clone()
                    };
                    (name, render(member))
                })
                .collect();
            kinds.push(Value::Object(rendered));
        }
        if shape.array {
            kinds.push(Value::Array(
                shape
                    .elements
                    .iter()
                    .map(|element| render(element))
                    .collect(),
            ));
        }
        match kinds.len() {
            1 => kinds.remove(0),
            _ => serde_json::json!({ "one of": kinds }),
        }
    }

    let mut merged = Shape::default();
    for value in values {
        add(&mut merged, value);
    }
    render(&merged)
}

/// main, the startup handler aliases and an object over a handler
pub fn firmware() -> Vec<u8> {
    let function = (STB_GLOBAL << 4) | STT_FUNC;
    TestElf::new()
        .symbol("main", MAIN, MAIN_SIZE, function, TEXT)
        .symbol("HardFault_Handler", HANDLER, HANDLER_SIZE, function, TEXT)
        .symbol("Default_Handler", HANDLER, HANDLER_SIZE, function, TEXT)
        .symbol("BusFault_Handler", HANDLER, HANDLER_SIZE, function, TEXT)
        .symbol(
            "vector_copy",
            HANDLER - 1,
            HANDLER_SIZE,
            (STB_GLOBAL << 4) | STT_OBJECT,
            TEXT,
        )
        .bytes()
}

/// ELF outside the read folder, initialized server on a dead hub
///
/// Returns read folder, outside folder, ELF path and server
pub async fn outside_elf() -> (TempDir, TempDir, String, Mcp) {
    let allowed = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let elf = outside.path().join("firmware.elf");
    std::fs::write(&elf, firmware()).unwrap();
    let elf = elf.to_str().unwrap().to_owned();
    let mut mcp = Mcp::reading(&dead_url(), &[allowed.path()]);
    mcp.initialize().await;
    (allowed, outside, elf, mcp)
}

/// opi-hub with a worker command log, MCP reading the ELF folder
pub struct ElfBench {
    pub hub: HubServerTask,
    pub _dir: TempDir,
    pub log: PathBuf,
    pub elf: String,
    pub mcp: Mcp,
}

pub async fn elf_bench(args: &[&str]) -> ElfBench {
    elf_bench_with(args, 0).await
}

pub async fn elf_bench_with(args: &[&str], max_restarts: u32) -> ElfBench {
    let (dir, log, hub) = logged_hub(args, max_restarts).await;
    let mcp_url = url(&hub);
    ElfBench::build(dir, log, hub, &mcp_url).await
}

impl ElfBench {
    async fn build(dir: TempDir, log: PathBuf, hub: HubServerTask, mcp_url: &str) -> Self {
        let elf = dir.path().join("firmware.elf");
        std::fs::write(&elf, firmware()).unwrap();
        let mut mcp = Mcp::reading(mcp_url, &[dir.path()]);
        mcp.initialize().await;
        Self {
            hub,
            elf: elf.to_str().unwrap().to_owned(),
            _dir: dir,
            log,
            mcp,
        }
    }

    /// Bench on args, a session the server controls with pc written
    pub async fn at_pc(args: &[&str], pc: u64) -> (Self, String) {
        let mut bench = elf_bench(args).await;
        let session = session_with_pc(&url(&bench.hub), pc).await.to_string();
        bench
            .mcp
            .ok("opi_session_acquire", json!({"session_id": session}))
            .await;
        (bench, session)
    }

    /// Bench with the MCP through a frame relay
    pub async fn held(args: &[&str]) -> (Self, Frames) {
        let (dir, log, hub) = logged_hub(args, 0).await;
        let frames = Frames::to(&hub).await;
        let bench = Self::build(dir, log, hub, &frames.url()).await;
        (bench, frames)
    }

    /// Bench attached and halted by `opi_debug_halt`
    pub async fn halted(mut self) -> (Self, String) {
        let session = attached(&mut self.mcp, json!({})).await;
        self.mcp
            .ok("opi_debug_halt", json!({"session_id": session}))
            .await;
        (self, session)
    }

    /// Held bench on `BREAKPOINTS`, attached and halted
    pub async fn held_halted() -> (Self, Frames, String) {
        let (bench, frames) = Self::held(&BREAKPOINTS).await;
        let (bench, session) = bench.halted().await;
        (bench, frames, session)
    }

    /// Bench whose session lost its worker, with the opener and session id
    pub async fn detached() -> (Self, Client, String) {
        // No restart budget, so the lost worker leaves the session detached
        elf_bench_with(&CRASHES, 0).await.lose_worker().await
    }

    /// Another client opens a session whose read loses the worker
    ///
    /// Needs a bench on `CRASHES` with no restart budget
    pub async fn lose_worker(self) -> (Self, Client, String) {
        let (opener, session) = lose_worker_at(&url(&self.hub)).await;
        (self, opener, session.to_string())
    }

    /// Bench with a session attached under reset and run into lock-up
    pub async fn locked_up() -> (Self, String) {
        elf_bench(&LOCKS).await.lock_up().await
    }

    /// Attach under reset and run into lock-up, the bench on `LOCKS`
    pub async fn lock_up(mut self) -> (Self, String) {
        let session = attached(&mut self.mcp, json!({"under_reset": true})).await;
        self.mcp
            .ok("opi_debug_run", json!({"session_id": session}))
            .await;
        (self, session)
    }
}

/// Halt the core and take every breakpoint unit of the scripted worker
///
/// Returns opi-hub's refusal of one more breakpoint, at the address
pub async fn take_every_breakpoint(mcp: &mut Mcp, session: &str, address: Value) -> Value {
    mcp.ok("opi_debug_halt", json!({"session_id": session}))
        .await;
    for unit in 0..BREAKPOINT_UNITS {
        let taken = FLASH + 0x800 + unit * 4;
        mcp.ok(
            "opi_breakpoint_set",
            json!({"session_id": session, "address": taken}),
        )
        .await;
    }
    let refused = refused_breakpoint(mcp, session, address).await;
    assert_eq!(
        refused["data"]["code"], "breakpoint_units_exhausted",
        "{refused}"
    );
    refused
}

/// Wait until count status reads have gone to opi-hub since the mark
pub async fn until_statuses(frames: &Frames, mark: usize, wanted: usize) {
    let started = Instant::now();
    while count(&frames.since(mark), "session.status") < wanted {
        assert!(started.elapsed() < ANSWER_BOUND, "{:?}", frames.since(mark));
        tokio::time::sleep(HALT_POLL / 10).await;
    }
}

/// opi-hub's refusal of a breakpoint at the address
pub async fn refused_breakpoint(mcp: &mut Mcp, session: &str, address: Value) -> Value {
    let refused = mcp
        .call(
            "opi_breakpoint_set",
            json!({"session_id": session, "address": address}),
        )
        .await;
    assert!(refused.is_error(), "{}", refused.0);
    refused.json()
}

/// The error is the plain refusal of the breakpoint and names the core
pub fn assert_refusal_with_core(error: &Value, plain: &Value, core: &str) {
    let message = plain["message"].as_str().unwrap();
    assert_eq!(error["message"], format!("{message}; {core}"), "{error}");
    for member in ["reason", "action", "target_state_uncertain", "next_step"] {
        assert_eq!(error[member], plain[member], "{member}: {error}");
    }
    assert!(error["next_step"].is_string(), "{error}");
    assert!(error.get("note").is_none(), "{error}");
}

/// Calls the tool until its summary starts with the prefix
pub async fn call_until(mcp: &mut Mcp, tool: &str, arguments: Value, prefix: &str) -> Value {
    let start = Instant::now();
    loop {
        let reply = mcp.ok(tool, arguments.clone()).await;
        if reply["summary"]
            .as_str()
            .is_some_and(|summary| summary.starts_with(prefix))
        {
            return reply;
        }
        assert!(start.elapsed() < ANSWER_BOUND, "never {prefix}: {reply}");
        tokio::time::sleep(POLL).await;
    }
}
