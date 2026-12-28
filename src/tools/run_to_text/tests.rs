use std::sync::{Arc, Mutex};
use std::time::Duration;

use opi_protocol::{
    RPC_API_VERSION, RttFrom, RttFromWord, RttStopped, RttSubscribed, RttText, SessionStatus,
};
use serde_json::{Value, json};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{End, Floor, Found, MAX_TEXT_BYTES, Poll, RunToText, Search, read_start, reader};
use crate::hub::Hub;
use crate::tests::{negotiated, serve, stub_listener};
use crate::tools::tests::{UNKNOWN_SESSION, session_status};
use crate::tools::{rtt, spec};

/// Most bytes of an answer in these tests
const BYTES: usize = 16;

fn reply(text: &str, next: u64, epoch: u64, lost: u64) -> RttText {
    rtt::reply(text, next, lost, epoch, RttStopped::Timeout)
}

/// Search fed the start read, empty, ring end at offset 100
fn searching(needle: &str, max_bytes: usize) -> Search {
    let mut search = Search::new(needle.to_owned(), max_bytes);
    assert_eq!(search.add(&reply("", 100, 1, 0), None), None);
    search
}

#[test]
fn a_text_split_across_two_replies_is_found() {
    let mut search = searching("ready", BYTES);
    assert_eq!(search.add(&reply("boot re", 107, 1, 0), Some(100)), None);
    let found = search
        .add(&reply("ady\nmore", 115, 1, 0), Some(107))
        .unwrap();
    assert_eq!(
        found,
        Found {
            text: "boot ready\n".to_owned(),
            skipped: 0,
            next: 111,
        }
    );
}

#[test]
fn the_end_moves_past_the_newline_only_when_it_is_in_hand() {
    let mut search = searching("ready", BYTES);
    let found = search
        .add(&reply("ready, go", 109, 1, 0), Some(100))
        .unwrap();
    assert_eq!(found.text, "ready");
    assert_eq!(found.next, 105);
    let mut search = searching("ready", BYTES);
    let found = search
        .add(&reply("ready, go\nx", 111, 1, 0), Some(100))
        .unwrap();
    assert_eq!(found.text, "ready, go\n");
    assert_eq!(found.next, 110);
}

#[test]
fn a_search_from_an_offset_cuts_at_the_line_in_its_first_read() {
    let (_, start) = read_start(None, RttFrom::Offset(100));
    let mut search = Search::new("ready".to_owned(), BYTES);
    let found = search
        .add(&reply("boot ready\nmore\n", 116, 1, 0), start)
        .unwrap();
    assert_eq!(
        found,
        Found {
            text: "boot ready\n".to_owned(),
            skipped: 0,
            next: 111,
        }
    );
}

#[test]
fn only_the_newest_max_bytes_come_back_and_skipped_counts_the_rest() {
    let mut search = searching("PASS", BYTES);
    // 40 bytes with no match, the held text trimmed to the newest 16
    let filler = "0123456789".repeat(4);
    assert_eq!(search.add(&reply(&filler, 140, 1, 0), Some(100)), None);
    let found = search
        .add(&reply("abcd PASS\n", 150, 1, 0), Some(140))
        .unwrap();
    assert_eq!(found.text, "456789abcd PASS\n");
    assert_eq!(found.text.len(), BYTES);
    assert_eq!(found.skipped, 34);
    assert_eq!(found.next, 150);
}

#[test]
fn next_is_the_reply_end_for_a_lossy_reply_and_for_the_start_read() {
    let mut search = searching("ready", BYTES);
    // Two target bytes became one replacement char of three bytes
    let lossy = "ready\u{FFFD}\nmore";
    let found = search.add(&reply(lossy, 112, 1, 0), Some(100)).unwrap();
    assert_eq!(found.text, lossy);
    assert_eq!(found.next, 112);
    let mut search = Search::new("ready".to_owned(), BYTES);
    let found = search.add(&reply("ready\nmore", 110, 1, 0), None).unwrap();
    assert_eq!(found.text, "ready\nmore");
    assert_eq!(found.next, 110);
}

#[test]
fn an_epoch_change_or_a_gap_is_never_matched_across() {
    let mut search = searching("ready", BYTES);
    assert_eq!(search.add(&reply("rea", 103, 1, 0), Some(100)), None);
    assert_eq!(search.add(&reply("dy", 105, 2, 0), Some(103)), None);
    assert_eq!(search.dropped, 3);
    let mut search = searching("ready", BYTES);
    assert_eq!(search.add(&reply("rea", 103, 1, 0), Some(100)), None);
    assert_eq!(search.add(&reply("dy", 110, 1, 5), Some(103)), None);
    assert_eq!(search.lost, 5);
    let found = search.add(&reply(" ready", 116, 1, 0), Some(110)).unwrap();
    assert_eq!(found.text, "dy ready");
    assert_eq!(found.skipped, 3);
}

#[test]
fn a_trim_never_cuts_a_char() {
    let mut search = searching("ok", 3);
    // Each é is two bytes, 3 bytes back from the end is inside one
    assert_eq!(search.add(&reply("aéé", 105, 1, 0), Some(100)), None);
    let (text, skipped) = search.kept();
    assert_eq!(text, "é");
    assert_eq!(skipped, 3);
    let found = search.add(&reply("éok", 110, 1, 0), Some(105)).unwrap();
    assert_eq!(found.text, "ok");
    assert_eq!(found.skipped, 7);
}

#[test]
fn the_description_states_the_text_limit() {
    let spec = spec("opi_debug_run_to_text").unwrap();
    assert!(
        spec.description
            .contains(&format!("1 to {MAX_TEXT_BYTES} bytes"))
    );
}

#[test]
fn the_description_says_a_found_halts_unless_halt_is_false() {
    let spec = spec("opi_debug_run_to_text").unwrap();
    assert!(spec.description.contains("Found: halts the core"));
    assert!(spec.description.contains("halt_ms (halt false: runs on)"));
    assert!(!spec.description.contains("keeps running"));
}

#[test]
fn text_below_the_floor_is_never_searched_and_counts_as_skipped() {
    let mut search = Search::new("tick 1".to_owned(), BYTES);
    search.floor(2);
    assert_eq!(search.add(&reply("tick 0\ntick 1\n", 14, 1, 0), None), None);
    let found = search
        .add(&reply("tick 0\ntick 1\n", 28, 2, 0), Some(14))
        .unwrap();
    assert_eq!(
        found,
        Found {
            text: "tick 0\ntick 1\n".to_owned(),
            skipped: 14,
            next: 28,
        }
    );
}

#[test]
fn a_needle_split_across_the_floor_is_not_found() {
    let mut search = Search::new("ready".to_owned(), BYTES);
    search.floor(2);
    assert_eq!(search.add(&reply("boot re", 7, 1, 0), None), None);
    assert_eq!(search.add(&reply("ady\n", 11, 2, 0), Some(7)), None);
    assert_eq!(search.kept(), ("ady\n".to_owned(), 7));
}

/// Read end far past the deadline, so only the deadline can end the wait
const READ_END: Duration = Duration::from_secs(10);

/// Deadline far enough ahead that the first status is asked before it
const STATUS_DEADLINE: Duration = Duration::from_secs(2);

/// Status answer this long past the deadline: the call's ends move on by
/// the time of its connects, a few ms here
const STATUS_LATE: Duration = Duration::from_secs(1);

/// What the stub opi-hub was sent: method, hub wait of a read, arrival
type Sent = Arc<Mutex<Vec<(String, Value, Instant)>>>;

/// Status of a core halted at a breakpoint
fn at_breakpoint() -> SessionStatus {
    let mut status = serde_json::to_value(session_status(
        UNKNOWN_SESSION,
        "halted",
        None,
        &Value::Null,
    ))
    .unwrap();
    status["stop_reason"] = "breakpoint".into();
    serde_json::from_value(status).unwrap()
}

/// Stub opi-hub whose reads never say that all text is read
///
/// A status asked after a read is answered as a breakpoint halt, not
/// before `held_to` when given
async fn reads_never_whole(held_to: Option<Instant>) -> (Hub, Sent) {
    let sent: Sent = Arc::default();
    let (listener, endpoint) = stub_listener().await;
    let seen = Arc::clone(&sent);
    tokio::spawn(async move {
        while let Ok(socket) = listener.accept().await {
            let seen = Arc::clone(&seen);
            tokio::spawn(serve(socket, move |request| {
                let method = request["method"].as_str().unwrap_or_default();
                let wait = request["params"]["wait_ms"].clone();
                let read_before = {
                    let mut seen = seen.lock().unwrap();
                    let read_before = seen.iter().any(|(sent, ..)| sent == "rtt.read");
                    seen.push((method.to_owned(), wait, Instant::now()));
                    read_before
                };
                match method {
                    "hub.negotiate" => Some(negotiated()),
                    "hub.status" => Some(json!({"api_version": RPC_API_VERSION,
                        "hub_version": "0.9.0", "pid": 1, "uptime_ms": 1,
                        "endpoint": "wss://127.0.0.1:1", "discovery_path": "endpoint.json",
                        "log_dir": "logs"})),
                    "session.subscribe" => Some(json!({"event_seq": 0,
                        "generated_at_ms": 0, "sessions": []})),
                    "rtt.subscribe" => {
                        let subscribed = RttSubscribed {
                            channel: 0,
                            channels: Vec::new(),
                            epoch: 1,
                            down_channels: None,
                        };
                        Some(serde_json::to_value(subscribed).unwrap())
                    }
                    "rtt.read" => {
                        let text = rtt::reply("tick\n", 5, 0, 1, RttStopped::Timeout);
                        Some(serde_json::to_value(text).unwrap())
                    }
                    // The client asks one status before its first subscribe
                    "session.status" if !read_before => {
                        let status = session_status(UNKNOWN_SESSION, "halted", None, &Value::Null);
                        Some(serde_json::to_value(status).unwrap())
                    }
                    "session.status" => {
                        if let Some(held_to) = held_to {
                            std::thread::sleep(held_to.saturating_duration_since(Instant::now()));
                        }
                        Some(serde_json::to_value(at_breakpoint()).unwrap())
                    }
                    _ => panic!("the stub opi-hub has no answer for {request}"),
                }
            }));
        }
    });
    (Hub::new(endpoint), sent)
}

/// Hub waits of the reads sent after the first request of method that
/// follows a read
fn waits_after(sent: &Sent, method: &str) -> (Instant, Vec<Value>) {
    let sent = sent.lock().unwrap();
    let read = sent
        .iter()
        .position(|(sent, ..)| sent == "rtt.read")
        .unwrap();
    let at = read
        + sent[read..]
            .iter()
            .position(|(sent, ..)| sent == method)
            .unwrap();
    let waits = sent[at..]
        .iter()
        .filter(|(sent, ..)| sent == "rtt.read")
        .map(|(_, wait, _)| wait.clone())
        .collect();
    (sent[at].2, waits)
}

/// A halt told after the deadline gets one read and no wait
#[tokio::test]
async fn a_halt_told_past_the_deadline_is_not_waited_on() {
    let (hub, sent) = reads_never_whole(None).await;
    let cancel = CancellationToken::new();
    let deadline = Instant::now();
    let poll = Poll::ending(deadline, deadline + READ_END, READ_END, &cancel);
    let session = UNKNOWN_SESSION.parse().unwrap();
    let call = RunToText::new(&hub, poll, session, 0, None, 0, &cancel);
    let reader = hub.rtt_reader(session, 0);
    let reader::Opened::Held(mut reading) =
        reader::open(&reader, deadline, deadline + READ_END, None, &cancel).await
    else {
        panic!("a free reader with no block did not open");
    };
    let mut search = Search::new("never printed".to_owned(), MAX_TEXT_BYTES);
    let latest = RttFrom::Word(RttFromWord::Latest);
    let seen = Instant::now();
    assert!(seen >= deadline);
    let end = call
        .read_stopped(&mut reading, &mut search, latest, at_breakpoint(), seen)
        .await;
    assert!(matches!(&end, Ok(End::Stopped(stopped)) if *stopped == at_breakpoint()));
    let waits: Vec<Value> = sent
        .lock()
        .unwrap()
        .iter()
        .filter(|(sent, ..)| sent == "rtt.read")
        .map(|(_, wait, _)| wait.clone())
        .collect();
    assert_eq!(waits, [Value::from(0)]);
    assert!(search.halt_text_unread);
}

/// A status asked before the deadline and answered after it gives the
/// stop, then one read and no wait
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_halt_answered_past_the_deadline_gives_the_stop_after_one_read() {
    let deadline = Instant::now() + STATUS_DEADLINE;
    let (hub, sent) = reads_never_whole(Some(deadline + STATUS_LATE)).await;
    let cancel = CancellationToken::new();
    let poll = Poll::ending(deadline, deadline + READ_END, STATUS_DEADLINE, &cancel);
    let session = UNKNOWN_SESSION.parse().unwrap();
    let call = RunToText::new(&hub, poll, session, 0, None, 0, &cancel);
    let reader = hub.rtt_reader(session, 0);
    let reader::Opened::Held(mut reading) =
        reader::open(&reader, deadline, deadline + READ_END, None, &cancel).await
    else {
        panic!("a free reader with no block did not open");
    };
    let mut search = Search::new("never printed".to_owned(), MAX_TEXT_BYTES);
    let latest = RttFrom::Word(RttFromWord::Latest);
    let end = call
        .wait_running(&mut reading, &mut search, latest, Floor::None)
        .await;
    assert!(Instant::now() >= deadline + STATUS_LATE);
    assert!(matches!(&end, Ok(End::Stopped(stopped)) if *stopped == at_breakpoint()));
    let (asked, waits) = waits_after(&sent, "session.status");
    assert!(asked < deadline);
    assert_eq!(waits, [Value::from(0)]);
    assert!(search.halt_text_unread);
}
