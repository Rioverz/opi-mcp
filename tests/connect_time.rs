//! The hub connect a read needs has its own time, outside the read's cut

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use common::{Mcp, Relay, TICKS, attached, record, rtt_hub, run_dir_of};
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
/// Semihosting console script and its first stream
const CONSOLE: [&str; 1] = ["semihosting-console"];
const STDOUT: &str = "WRITE0 text\nokto stdout\n";

/// TCP door before a relay: each connection's bytes wait the set hold
/// before they go on, so the TLS handshake waits that long
struct HeldDoor {
    url: String,
    hold_ms: Arc<AtomicU64>,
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
        let accept = tokio::spawn(async move {
            while let Ok((mut near, _)) = listener.accept().await {
                let wait = Duration::from_millis(hold.load(Ordering::SeqCst));
                let authority = authority.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(wait).await;
                    if let Ok(mut far) = TcpStream::connect(&authority).await {
                        let _ = tokio::io::copy_bidirectional(&mut near, &mut far).await;
                    }
                });
            }
        });
        Self {
            url: held_url,
            hold_ms,
            accept,
        }
    }

    fn hold(&self, wait: Duration) {
        let millis = u64::try_from(wait.as_millis()).unwrap();
        self.hold_ms.store(millis, Ordering::SeqCst);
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

// rtt_read on a named session: its own connection's slow handshake is
// not counted in the 500 ms cut, so the kept text comes back
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_rtt_read_gets_its_text_after_a_connect_slower_than_its_cut() {
    let hub = rtt_hub(&["rtt"]).await;
    let relay = Relay::to(&hub).await;
    let door = HeldDoor::to(&relay.url()).await;
    let mut mcp = server(&door.url).await;
    let session = attached(&mut mcp, json!({})).await;
    door.hold(SLOW_CONNECT);
    let arguments = json!({"session_id": session, "timeout_ms": CUT_MS});
    let (answer, took) = timed_ok(&mut mcp, "opi_rtt_read", arguments).await;
    assert_eq!(answer["text"], TICKS, "{answer}");
    after_the_hold(took, 1, &answer);
    assert!(mcp.close().await.success());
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

// A connect that never completes ends at the connect bound plus the read
// floor (3 s), whatever the cut, with and without a session, both tools
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connect_that_never_completes_ends_at_its_own_bound() {
    // CONNECT_BOUND (2 s) plus READ_FLOOR (1 s)
    const CONNECT_END: Duration = Duration::from_secs(3);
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
                took >= CONNECT_END.saturating_sub(EARLY),
                "{tool} {named}: {took:?} {failure}"
            );
            assert!(
                took < CONNECT_END + MARGIN,
                "{tool} {named}: {took:?} {failure}"
            );
            // The read cut answer: nothing was sent, try again later
            assert_eq!(
                failure["action"], "retry_later",
                "{tool} {named}: {failure}"
            );
        }
    }
    assert!(mcp.close().await.success());
}
