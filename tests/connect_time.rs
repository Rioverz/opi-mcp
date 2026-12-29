//! The hub connect a read needs has its own time, outside the read's cut

mod common;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use common::{
    ANSWER_BOUND, Frames, HOLD_LONG, Mcp, NEVER, READ_FLOOR_MS, Relay, SLOW_HOST, TICKS, attached,
    count, flash_on, leave_rtt, raw_image, record, rtt_hub, rtt_observer, run_dir_of, unanswered,
    url,
};
use opi_client::Client;
use opi_hub::HubServerTask;
use opi_protocol::{RttFromWord, RttText};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::Instant;

/// Hold on each new connection, above the read cut and below the connect bound
const SLOW_CONNECT: Duration = Duration::from_millis(1600);
/// Read cut of every call here
const CUT_MS: u64 = 500;
/// Scheduling and answer margin past a measured end
const MARGIN: Duration = Duration::from_secs(1);
/// Pause between looks at the door
const DOOR_POLL: Duration = Duration::from_millis(5);
/// Semihosting console script and its first stream
const CONSOLE: [&str; 1] = ["semihosting-console"];
const STDOUT: &str = "WRITE0 text\nokto stdout\n";

/// TCP door before a relay: each connection's bytes wait the set hold
/// before they go on, so the TLS handshake waits that long
struct HeldDoor {
    url: String,
    hold_ms: Arc<AtomicU64>,
    /// Connections accepted so far
    accepted: Arc<AtomicUsize>,
    /// The hub behind the door is gone: held, then closed
    gone: Arc<AtomicBool>,
    accept: JoinHandle<()>,
}

impl HeldDoor {
    async fn to(url: &str) -> Self {
        let authority = url
            .trim_start_matches("wss://")
            .split('/')
            .next()
            .unwrap()
            .to_owned();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let door = listener.local_addr().unwrap().to_string();
        let held_url = url.replacen(&authority, &door, 1);
        record(&held_url, &run_dir_of(url).unwrap());
        let hold_ms = Arc::new(AtomicU64::new(0));
        let hold = Arc::clone(&hold_ms);
        let gone = Arc::new(AtomicBool::new(false));
        let closed = Arc::clone(&gone);
        let accepted = Arc::new(AtomicUsize::new(0));
        let arrived = Arc::clone(&accepted);
        let accept = tokio::spawn(async move {
            while let Ok((mut near, _)) = listener.accept().await {
                let wait = Duration::from_millis(hold.load(Ordering::SeqCst));
                arrived.fetch_add(1, Ordering::SeqCst);
                let authority = authority.clone();
                let closed = Arc::clone(&closed);
                tokio::spawn(async move {
                    tokio::time::sleep(wait).await;
                    if closed.load(Ordering::SeqCst) {
                        return;
                    }
                    if let Ok(mut far) = TcpStream::connect(&authority).await {
                        let _ = tokio::io::copy_bidirectional(&mut near, &mut far).await;
                    }
                });
            }
        });
        Self {
            url: held_url,
            hold_ms,
            accepted,
            gone,
            accept,
        }
    }

    fn hold(&self, wait: Duration) {
        let millis = u64::try_from(wait.as_millis()).unwrap();
        self.hold_ms.store(millis, Ordering::SeqCst);
    }

    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }

    /// Wait until a connection past the first `before` is in its hold
    async fn until_held(&self, before: usize) {
        let started = Instant::now();
        while self.accepted() <= before {
            assert!(started.elapsed() < ANSWER_BOUND, "no connect at the door");
            tokio::time::sleep(DOOR_POLL).await;
        }
    }
}

impl Drop for HeldDoor {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

/// Server on url with an initialized client
async fn server(url: &str) -> Mcp {
    let mut mcp = Mcp::at(url);
    mcp.initialize().await;
    mcp
}

/// A call that must succeed and the time it took
async fn timed_ok(mcp: &mut Mcp, tool: &str, arguments: Value) -> (Value, Duration) {
    let started = Instant::now();
    let answer = mcp.ok(tool, arguments).await;
    (answer, started.elapsed())
}

/// The answer came after the held connect, and within one cut past it
fn after_the_hold(took: Duration, holds: u32, answer: &Value) {
    assert!(took >= SLOW_CONNECT, "{took:?} {answer}");
    let bound = SLOW_CONNECT * holds + Duration::from_millis(CUT_MS) + MARGIN;
    assert!(took < bound, "{took:?} past {bound:?} {answer}");
}

/// The failure is of the connect, not of a read or the RAM search
fn assert_connect_failed(failure: &Value) {
    let message = failure["message"].as_str().unwrap();
    assert!(
        message.starts_with("cannot connect to opi-hub"),
        "{failure}"
    );
    assert!(failure.get("note").is_none(), "{failure}");
    assert!(failure.get("text").is_none(), "{failure}");
}

/// Server with an attached session, behind a door and a frame relay
struct Bench {
    _hub: HubServerTask,
    hub_url: String,
    frames: Frames,
    door: HeldDoor,
    mcp: Mcp,
    session: Value,
}

impl Bench {
    async fn new() -> Self {
        Self::served(&["rtt"], Mcp::at).await
    }

    /// Bench on a script, with the server `launch` starts on the door
    async fn served(script: &[&str], launch: impl FnOnce(&str) -> Mcp) -> Self {
        let hub = rtt_hub(script).await;
        let frames = Frames::to(&hub).await;
        let door = HeldDoor::to(&frames.url()).await;
        let mut mcp = launch(&door.url);
        mcp.initialize().await;
        let session = json!(attached(&mut mcp, json!({})).await);
        Self {
            hub_url: url(&hub),
            _hub: hub,
            frames,
            door,
            mcp,
            session,
        }
    }

    fn until_never(&self, timeout_ms: u64) -> Value {
        json!({"session_id": self.session, "text": NEVER, "timeout_ms": timeout_ms})
    }

    fn read(&self) -> Value {
        json!({"session_id": self.session, "timeout_ms": CUT_MS})
    }
}

// The reader is held from an earlier read, then the hub goes away
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_reader_whose_hub_is_gone_answers_the_connect_failure() {
    let mut bench = Bench::new().await;
    let session = bench.session.as_str().unwrap().to_owned();
    let observer = text_kept(&bench.hub_url, &session).await;
    let arguments = bench.read();
    let first = bench.mcp.ok("opi_rtt_read", arguments.clone()).await;
    assert_eq!(first["text"], TICKS, "{first}");
    leave_rtt(observer, &session).await;
    bench.door.gone.store(true, Ordering::SeqCst);
    bench.door.hold(SLOW_CONNECT);
    bench.frames.cut();
    let started = Instant::now();
    let result = bench.mcp.call("opi_rtt_read", arguments).await;
    let failure = result.json();
    assert!(result.is_error(), "{failure}");
    after_the_hold(started.elapsed(), 1, &failure);
    assert_connect_failed(&failure);
    assert!(bench.mcp.close().await.success());
}

/// Second reader of the session, once opi-hub has the printed text: the
/// next call finds it there, however short its window
async fn text_kept(hub_url: &str, session: &str) -> Client {
    let has_text = |read: &RttText| read.text == TICKS;
    rtt_observer(hub_url, session, RttFromWord::Oldest, has_text).await
}

/// Send an RTT read that took the text and now waits in its second read
//   its first reply is told as ended by its wait, so the call reads on
async fn waiting_with_text(bench: &mut Bench, timeout_ms: u64) -> i64 {
    let session = bench.session.as_str().unwrap().to_owned();
    let observer = text_kept(&bench.hub_url, &session).await;
    let timed_out = json!("timeout");
    bench
        .frames
        .answer_with("rtt.read", &session, Value::Null, "stopped", timed_out);
    let mark = bench.frames.mark();
    let arguments = json!({"session_id": session, "timeout_ms": timeout_ms, "idle_ms": 100});
    let call = bench.mcp.send_call("opi_rtt_read", arguments).await;
    bench.frames.until_sent_times(mark, "rtt.read", 2).await;
    leave_rtt(observer, &session).await;
    call
}

/// The answer has the text and, for a failed end, its message; the next
/// call reads on behind the text
async fn answers_the_text(bench: &mut Bench, call: i64, ended_by: Option<&str>) {
    let result = bench.mcp.call_answer(call, "opi_rtt_read").await;
    let answer = result.json();
    assert!(!result.is_error(), "{answer}");
    assert_eq!(answer["text"], TICKS, "{answer}");
    match ended_by {
        Some(part) => {
            let message = answer["ended_by"].as_str().unwrap_or_default();
            assert!(message.contains(part), "{part}: {answer}");
        }
        None => assert!(answer["ended_by"].is_null(), "{answer}"),
    }
    bench.door.gone.store(false, Ordering::SeqCst);
    bench.frames.release();
    // The scripted target prints its text again to a new subscription
    let printed = if ended_by.is_some() { TICKS } else { "" };
    let read_on = answer["next"].as_u64().unwrap() + u64::try_from(printed.len()).unwrap();
    let session = bench.session.as_str().unwrap().to_owned();
    // opi-hub has that text before the next call, whose window is short
    let has_text = |read: &RttText| read.next >= read_on;
    let observer = rtt_observer(&bench.hub_url, &session, RttFromWord::Latest, has_text).await;
    let arguments = bench.read();
    let next = bench.mcp.ok("opi_rtt_read", arguments).await;
    leave_rtt(observer, &session).await;
    assert_eq!(next["text"], printed, "{next}");
    assert_eq!(next["lost"], 0, "{next}");
    assert_eq!(next["next"], read_on, "{next}");
}

/// Timeout of a read that is ended by something else before it
const LONG_READ_MS: u64 = 5000;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reconnect_that_fails_after_text_was_taken_answers_the_text() {
    let mut bench = Bench::new().await;
    let call = waiting_with_text(&mut bench, LONG_READ_MS).await;
    bench.door.gone.store(true, Ordering::SeqCst);
    bench.frames.cut();
    answers_the_text(&mut bench, call, Some("cannot connect to opi-hub")).await;
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subscribe_refused_after_text_was_taken_answers_the_text() {
    /// Channel the target does not have
    const NO_CHANNEL: u32 = 99;
    let mut bench = Bench::new().await;
    let call = waiting_with_text(&mut bench, LONG_READ_MS).await;
    let session = bench.session.as_str().unwrap().to_owned();
    bench
        .frames
        .rewrite_on("rtt.subscribe", &session, "channel", json!(NO_CHANNEL));
    bench.frames.cut();
    answers_the_text(&mut bench, call, Some("channel")).await;
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subscribe_cut_after_text_was_taken_answers_the_text() {
    const TIMEOUT_MS: u64 = 1500;
    let mut bench = Bench::new().await;
    let call = waiting_with_text(&mut bench, TIMEOUT_MS).await;
    let session = bench.session.as_str().unwrap().to_owned();
    bench.frames.hold("rtt.subscribe", &session, HOLD_LONG);
    bench.frames.cut();
    answers_the_text(&mut bench, call, Some(&TIMEOUT_MS.to_string())).await;
    assert!(bench.mcp.close().await.success());
}

// The window goes on while the reader connects again, and ends in that time
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_reconnect_after_text_was_taken_does_not_move_the_window() {
    let mut bench = Bench::new().await;
    let call = waiting_with_text(&mut bench, CUT_MS).await;
    bench.door.hold(SLOW_CONNECT);
    bench.frames.cut();
    answers_the_text(&mut bench, call, Some("the connection to opi-hub was lost")).await;
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_end_of_the_window_after_text_was_taken_names_no_failure() {
    let mut bench = Bench::new().await;
    let call = waiting_with_text(&mut bench, CUT_MS).await;
    answers_the_text(&mut bench, call, None).await;
    assert!(bench.mcp.close().await.success());
}

// The second read is held past the timeout and dropped inside its floor
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drop_after_the_window_answers_the_text_and_connects_no_more() {
    let mut bench = Bench::new().await;
    let session = bench.session.as_str().unwrap().to_owned();
    bench.frames.hold_after("rtt.read", &session, 1, HOLD_LONG);
    let call = waiting_with_text(&mut bench, CUT_MS).await;
    tokio::time::sleep(Duration::from_millis(CUT_MS + READ_FLOOR_MS / 2)).await;
    let before = bench.door.accepted();
    bench.frames.cut();
    let answered = bench.mcp.call_answer(call, "opi_rtt_read").await;
    let answer = answered.json();
    assert!(!answered.is_error(), "{answer}");
    assert_eq!(answer["text"], TICKS, "{answer}");
    assert!(answer["ended_by"].is_string(), "{answer}");
    assert_eq!(bench.door.accepted(), before, "{answer}");
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_to_text_that_loses_the_hub_answers_the_text_it_read() {
    // Start read, then reads that took flood lines
    const READS: usize = 4;
    let mut bench = Bench::served(&["rtt-flood"], Mcp::at).await;
    // Each read after the start brings a line, whatever opi-hub has by then
    let session = bench.session.as_str().unwrap().to_owned();
    let line = json!("a line\n");
    bench
        .frames
        .answer_with_after("rtt.read", &session, 1, Value::Null, "text", line);
    let mark = bench.frames.mark();
    let arguments = bench.until_never(LONG_READ_MS);
    let call = bench
        .mcp
        .send_call("opi_debug_run_to_text", arguments)
        .await;
    bench.frames.until_sent_times(mark, "rtt.read", READS).await;
    bench.door.gone.store(true, Ordering::SeqCst);
    bench.frames.cut();
    let result = bench.mcp.call_answer(call, "opi_debug_run_to_text").await;
    let answer = result.json();
    assert!(!result.is_error(), "{answer}");
    assert_eq!(answer["found"], false, "{answer}");
    assert_ne!(answer["text"], "", "{answer}");
    assert!(answer["halted"].is_null(), "{answer}");
    let ended_by = answer["ended_by"].as_str().unwrap_or_default();
    assert!(ended_by.contains("cannot connect to opi-hub"), "{answer}");
    let summary = answer["summary"].as_str().unwrap();
    assert!(
        summary.contains(" not seen: the connection to opi-hub was lost after "),
        "{answer}"
    );
    assert!(
        summary.ends_with(" ms; target state not known: opi_debug_stop_reason"),
        "{answer}"
    );
    assert!(bench.mcp.close().await.success());
}

// The hub goes between two reads for the last lines of a halted target
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hub_lost_after_the_halt_answers_the_text_and_the_halt() {
    let script = ["rtt-flood", "--self-halt", "breakpoint"];
    let mut bench = Bench::served(&script, Mcp::at).await;
    let session = bench.session.as_str().unwrap().to_owned();
    bench
        .frames
        .answer_after_stop(&session, &[json!({"text": "last line\n"}), Value::Null]);
    // The target runs once the door is closed
    bench.frames.gate_once("debug.run", &session);
    let mark = bench.frames.mark();
    let arguments = bench.until_never(LONG_READ_MS);
    let call = bench
        .mcp
        .send_call("opi_debug_run_to_text", arguments)
        .await;
    bench.frames.until_sent_times(mark, "debug.run", 1).await;
    bench.door.gone.store(true, Ordering::SeqCst);
    bench.frames.open_gate();
    let result = bench.mcp.call_answer(call, "opi_debug_run_to_text").await;
    let answer = result.json();
    assert!(!result.is_error(), "{answer}");
    // The text of the read after the halt
    let text = answer["text"].as_str().unwrap();
    assert!(text.ends_with("last line\n"), "{answer}");
    assert_eq!(answer["halted"], true, "{answer}");
    let ended_by = answer["ended_by"].as_str().unwrap_or_default();
    assert!(ended_by.contains("cannot connect to opi-hub"), "{answer}");
    let summary = answer["summary"].as_str().unwrap();
    let halted = "; target halted: opi_debug_stop_reason says why";
    assert!(summary.ends_with(halted), "{answer}");
    assert!(bench.mcp.close().await.success());
}

// The session stays reachable, only the read's own connect finds no hub
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_to_text_whose_first_connect_finds_no_hub_answers_the_connect_failure() {
    let mut bench = Bench::new().await;
    bench.door.gone.store(true, Ordering::SeqCst);
    bench.door.hold(SLOW_CONNECT);
    let arguments = bench.until_never(CUT_MS);
    let started = Instant::now();
    let result = bench.mcp.call("opi_debug_run_to_text", arguments).await;
    let failure = result.json();
    assert!(result.is_error(), "{failure}");
    after_the_hold(started.elapsed(), 1, &failure);
    assert_connect_failed(&failure);
    assert!(bench.mcp.close().await.success());
}

// The timeout starts after the connect, and a read of this tool with a timeout
// above the read floor is cut at that timeout. So a hub that then goes silent
// cannot hold the call past the connect and the timeout
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_to_text_after_a_slow_connect_to_a_silent_hub_ends_on_time() {
    // Far above the slow connect, so the read is sent
    const TIMEOUT_MS: u64 = 5000;
    // Past the end of the call, wherever in the window the read is sent
    const HELD: Duration = Duration::from_secs(10);
    let mut bench = Bench::new().await;
    bench.door.hold(SLOW_CONNECT);
    let session = bench.session.as_str().unwrap().to_owned();
    bench.frames.hold("rtt.read", &session, HELD);
    let mark = bench.frames.mark();
    let arguments = bench.until_never(TIMEOUT_MS);
    let started = Instant::now();
    let result = bench.mcp.call("opi_debug_run_to_text", arguments).await;
    let took = started.elapsed();
    assert_eq!(count(&bench.frames.since(mark), "rtt.read"), 1);
    let end = SLOW_CONNECT + Duration::from_millis(TIMEOUT_MS) + SLOW_HOST;
    assert!(took < end, "{took:?} past {end:?}: {}", result.0);
    bench.frames.release();
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_halted_start_after_a_slow_connect_is_run_and_read() {
    let mut bench = Bench::new().await;
    let halt = json!({"session_id": bench.session});
    bench.mcp.ok("opi_debug_halt", halt).await;
    bench.door.hold(SLOW_CONNECT);
    let mark = bench.frames.mark();
    let arguments = bench.until_never(CUT_MS);
    let reply = bench.mcp.ok("opi_debug_run_to_text", arguments).await;
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(reply["halted"], false, "{reply}");
    let state = "target running: opi_rtt_read for more, opi_debug_halt to stop";
    let summary = format!("\"{NEVER}\" not seen after {CUT_MS} ms; {state}");
    assert_eq!(reply["summary"], summary, "{reply}");
    let sent = bench.frames.since(mark);
    assert_eq!(count(&sent, "debug.run"), 1);
    // The start read and one after the run
    assert!(count(&sent, "rtt.read") >= 2, "{sent:?}");
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_start_after_a_slow_connect_is_read() {
    let mut bench = Bench::new().await;
    bench.door.hold(SLOW_CONNECT);
    let mark = bench.frames.mark();
    let arguments = bench.until_never(CUT_MS);
    let reply = bench.mcp.ok("opi_debug_run_to_text", arguments).await;
    assert_eq!(reply["found"], false, "{reply}");
    assert_eq!(reply["halted"], false, "{reply}");
    let sent = bench.frames.since(mark);
    assert_eq!(count(&sent, "debug.run"), 0);
    // The start read and one that waits
    assert!(count(&sent, "rtt.read") >= 2, "{sent:?}");
    assert!(bench.mcp.close().await.success());
}

// The held connection drops before this call's first answer
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_reconnect_before_any_answer_is_outside_the_cut() {
    let mut bench = Bench::new().await;
    let mut arguments = bench.read();
    let session = bench.session.as_str().unwrap().to_owned();
    // It also keeps the text while the server's reader is away
    let observer = text_kept(&bench.hub_url, &session).await;
    let first = bench.mcp.ok("opi_rtt_read", arguments.clone()).await;
    assert_eq!(first["text"], TICKS, "{first}");
    bench.frames.drop_on("rtt.read", &session);
    bench.door.hold(SLOW_CONNECT);
    arguments["from"] = json!("oldest");
    let (answer, took) = timed_ok(&mut bench.mcp, "opi_rtt_read", arguments).await;
    assert_eq!(answer["text"], TICKS, "{answer}");
    after_the_hold(took, 1, &answer);
    leave_rtt(observer, &session).await;
    assert!(bench.mcp.close().await.success());
}

/// Bench whose server may read a small image, and the flash arguments
async fn flash_bench(folder: &Path) -> (Bench, Value) {
    let image = raw_image(folder);
    let bench = Bench::served(&["rtt"], |url| Mcp::reading(url, &[folder])).await;
    let mut arguments = flash_on(bench.session.clone(), &image, None);
    arguments["timeout_ms"] = json!(CUT_MS);
    (bench, arguments)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flash_and_run_after_a_slow_connect_gives_the_text() {
    let folder = tempfile::tempdir().unwrap();
    let (mut bench, arguments) = flash_bench(folder.path()).await;
    bench.door.hold(SLOW_CONNECT);
    let answer = bench.mcp.ok("opi_flash_and_run", arguments).await;
    assert!(
        answer["text"].as_str().unwrap().starts_with("tick 0\n"),
        "{answer}"
    );
    assert!(bench.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flash_and_run_whose_reader_finds_no_hub_flashes_nothing() {
    let folder = tempfile::tempdir().unwrap();
    let (mut bench, arguments) = flash_bench(folder.path()).await;
    bench.door.gone.store(true, Ordering::SeqCst);
    let mark = bench.frames.mark();
    let result = bench.mcp.call("opi_flash_and_run", arguments).await;
    assert!(result.is_error(), "{}", result.0);
    assert_connect_failed(&result.json());
    let sent = bench.frames.since(mark);
    assert!(
        !sent
            .iter()
            .any(|method| method.starts_with("flash.") || method.starts_with("upload.")),
        "{sent:?}"
    );
    assert!(bench.mcp.close().await.success());
}

// A connect still going would hold the reader from the next read
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_ends_a_held_connect_at_once() {
    const TOOL: &str = "opi_rtt_read";
    let mut bench = Bench::new().await;
    let session = bench.session.as_str().unwrap().to_owned();
    let observer = text_kept(&bench.hub_url, &session).await;
    bench.door.hold(HOLD_LONG);
    let arguments = bench.read();
    let before = bench.door.accepted();
    let waiting = bench.mcp.send_call(TOOL, arguments.clone()).await;
    bench.door.until_held(before).await;
    bench.mcp.cancel(waiting).await;
    bench.door.hold(Duration::ZERO);
    let (answer, took) = timed_ok(&mut bench.mcp, TOOL, arguments).await;
    assert_eq!(answer["text"], TICKS, "{answer}");
    assert!(took < MARGIN, "{took:?}");
    unanswered(&mut bench.mcp, waiting, TOOL).await;
    leave_rtt(observer, &session).await;
    assert!(bench.mcp.close().await.success());
}

// rtt_read on a named session: its own connection's slow handshake is
// not counted in the 500 ms cut, so the kept text comes back
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_rtt_read_gets_its_text_after_a_connect_slower_than_its_cut() {
    let hub = rtt_hub(&["rtt"]).await;
    let relay = Relay::to(&hub).await;
    let door = HeldDoor::to(&relay.url()).await;
    let mut mcp = server(&door.url).await;
    let session = attached(&mut mcp, json!({})).await;
    let observer = text_kept(&url(&hub), &session).await;
    door.hold(SLOW_CONNECT);
    let arguments = json!({"session_id": session, "timeout_ms": CUT_MS});
    let (answer, took) = timed_ok(&mut mcp, "opi_rtt_read", arguments).await;
    assert_eq!(answer["text"], TICKS, "{answer}");
    after_the_hold(took, 1, &answer);
    leave_rtt(observer, &session).await;
    assert!(mcp.close().await.success());
}

// The first read of the call ends long before its timeout, so the call
// reads again though the connect alone took longer than the timeout
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_rtt_read_after_a_connect_slower_than_its_timeout_reads_on() {
    // Under the slow connect
    const TIMEOUT_MS: u64 = 1500;
    let mut bench = Bench::new().await;
    let session = bench.session.as_str().unwrap().to_owned();
    let timed_out = json!("timeout");
    bench
        .frames
        .answer_with("rtt.read", &session, Value::Null, "stopped", timed_out);
    let mark = bench.frames.mark();
    bench.door.hold(SLOW_CONNECT);
    let arguments = json!({"session_id": session, "timeout_ms": TIMEOUT_MS, "idle_ms": 100});
    let answer = bench.mcp.ok("opi_rtt_read", arguments).await;
    assert_eq!(answer["text"], TICKS, "{answer}");
    assert!(count(&bench.frames.since(mark), "rtt.read") >= 2);
    assert!(bench.mcp.close().await.success());
}

// rtt_read with no session: the pick's connect and the read's own
// connect are both outside the cut
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_rtt_read_with_no_session_gets_its_text_after_slow_connects() {
    let hub = rtt_hub(&["rtt"]).await;
    let relay = Relay::to(&hub).await;
    let door = HeldDoor::to(&relay.url()).await;
    door.hold(SLOW_CONNECT);
    let mut mcp = server(&door.url).await;
    let arguments = json!({"timeout_ms": CUT_MS});
    let (answer, took) = timed_ok(&mut mcp, "opi_rtt_read", arguments).await;
    assert_eq!(answer["text"], TICKS, "{answer}");
    after_the_hold(took, 2, &answer);
    assert!(mcp.close().await.success());
}

// semihosting_read on a named session: its connect is outside the cut
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_semihosting_read_gets_its_text_after_a_connect_slower_than_its_cut() {
    let hub = rtt_hub(&CONSOLE).await;
    let relay = Relay::to(&hub).await;
    let door = HeldDoor::to(&relay.url()).await;
    let mut mcp = server(&door.url).await;
    let session = attached(&mut mcp, json!({"semihosting": true})).await;
    door.hold(SLOW_CONNECT);
    let arguments = json!({"session_id": session, "timeout_ms": CUT_MS});
    let (answer, took) = timed_ok(&mut mcp, "opi_semihosting_read", arguments).await;
    assert_eq!(answer["text"], STDOUT, "{answer}");
    after_the_hold(took, 1, &answer);
    assert!(mcp.close().await.success());
}

// semihosting_read with no session: the pick's connect and the read's
// own connect are both outside the cut; it picks the one open session
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_semihosting_read_with_no_session_gets_its_text_after_slow_connects() {
    let hub = rtt_hub(&CONSOLE).await;
    let relay = Relay::to(&hub).await;
    let mut opener = server(&relay.url()).await;
    attached(&mut opener, json!({"semihosting": true})).await;
    let door = HeldDoor::to(&relay.url()).await;
    door.hold(SLOW_CONNECT);
    let mut mcp = server(&door.url).await;
    let arguments = json!({"timeout_ms": CUT_MS});
    let (answer, took) = timed_ok(&mut mcp, "opi_semihosting_read", arguments).await;
    assert_eq!(answer["text"], STDOUT, "{answer}");
    after_the_hold(took, 2, &answer);
    assert!(mcp.close().await.success());
    assert!(opener.close().await.success());
}

/// Listener whose accept queue is full: one more connect never completes
#[cfg(unix)]
async fn full_listener() -> (tokio::net::TcpListener, Vec<tokio::net::TcpStream>) {
    // Queue of one, never accepted
    const BACKLOG: u32 = 1;
    // Queued connects tried before one must stay pending
    const MOST_QUEUED: usize = 64;
    const PENDING: Duration = Duration::from_millis(300);
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let listener = socket.listen(BACKLOG).unwrap();
    let address = listener.local_addr().unwrap();
    let mut queued = Vec::new();
    for _ in 0..MOST_QUEUED {
        match tokio::time::timeout(PENDING, TcpStream::connect(address)).await {
            Ok(stream) => queued.push(stream.unwrap()),
            Err(_) => return (listener, queued),
        }
    }
    panic!("{MOST_QUEUED} connects completed on a backlog of {BACKLOG}");
}

// A connect that never completes ends at the bound of the hub client,
// whatever the cut, with and without a session, both tools
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connect_that_never_completes_ends_at_its_own_bound() {
    // The client's bound on the TCP connect, then on TLS and upgrade
    const TCP_END: Duration = Duration::from_secs(5);
    const UPGRADE_END: Duration = Duration::from_secs(2);
    // An end this much before the bound is another, shorter bound
    const EARLY: Duration = Duration::from_millis(200);
    let hub = rtt_hub(&["rtt"]).await;
    let real = common::url(&hub);
    let session = common::id(common::unowned_session(&real).await);
    let (listener, _queued) = full_listener().await;
    let authority = real.trim_start_matches("wss://").split('/').next().unwrap();
    let stuck = real.replacen(authority, &listener.local_addr().unwrap().to_string(), 1);
    record(&stuck, &run_dir_of(&real).unwrap());
    let mut mcp = server(&stuck).await;
    for tool in ["opi_rtt_read", "opi_semihosting_read"] {
        for named in [true, false] {
            let mut arguments = json!({"timeout_ms": CUT_MS});
            if named {
                arguments["session_id"] = json!(session);
            }
            let started = Instant::now();
            let result = mcp.call(tool, arguments).await;
            let took = started.elapsed();
            assert!(result.is_error(), "{tool} {named}: {}", result.0);
            let failure = result.json();
            assert!(
                took >= TCP_END.saturating_sub(EARLY),
                "{tool} {named}: {took:?} {failure}"
            );
            assert!(
                took < TCP_END + UPGRADE_END + MARGIN,
                "{tool} {named}: {took:?} {failure}"
            );
            assert_eq!(failure["action"], "fix_setup", "{tool} {named}: {failure}");
            assert_connect_failed(&failure);
        }
    }
    assert!(mcp.close().await.success());
}
