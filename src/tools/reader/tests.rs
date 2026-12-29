use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use opi_protocol::{
    MAX_RTT_READ_BYTES, RttFrom, RttFromWord, RttReadLimit, RttStopped, RttSubscribed, RttWaitMs,
};
use serde_json::{Value, json};

use super::*;
use crate::accept::Allowed;
use crate::reads::ReadFolders;
use crate::tests::{negotiated, serve, stub_listener};
use crate::tools::rtt::{UNKNOWN_STOP, reply};
use crate::tools::tests::{UNKNOWN_SESSION, session_status};

#[path = "../../../tests/common/wait.rs"]
mod wait;

use wait::{CLOSE_BOUND, until_closed};

/// Read end of each read, where a held read is cut
const CUT_AFTER: Duration = Duration::from_millis(200);

/// What the stub opi-hub saw
#[derive(Debug, Default)]
struct Seen {
    connections: AtomicUsize,
    subscribes: AtomicUsize,
    ended: AtomicUsize,
    // While set, an rtt.read gets no answer
    hold: AtomicBool,
    // While set, an rtt.read answers a stop word no build knows
    unknown_stop: AtomicBool,
}

impl Seen {
    /// Connections opened and rtt.subscribe requests
    fn opened(&self) -> (usize, usize) {
        (
            self.connections.load(Ordering::SeqCst),
            self.subscribes.load(Ordering::SeqCst),
        )
    }

    fn ended(&self) -> usize {
        self.ended.load(Ordering::SeqCst)
    }
}

/// Stub hub that answers on any number of connections and counts them
async fn stub_hub() -> (Arc<Seen>, Hub) {
    let seen = Arc::new(Seen::default());
    let (listener, endpoint) = stub_listener().await;
    let counted = Arc::clone(&seen);
    tokio::spawn(async move {
        loop {
            let Ok(socket) = listener.accept().await else {
                continue;
            };
            counted.connections.fetch_add(1, Ordering::SeqCst);
            let seen = Arc::clone(&counted);
            tokio::spawn(async move {
                serve(socket, |request| answer(&seen, request)).await;
                seen.ended.fetch_add(1, Ordering::SeqCst);
            });
        }
    });
    (seen, Hub::new(endpoint))
}

/// Stub hub answer per request (none for a held read or an unsubscribe)
fn answer(seen: &Seen, request: &Value) -> Option<Value> {
    match request["method"].as_str() {
        Some("hub.negotiate") => Some(negotiated()),
        Some("rtt.subscribe") => {
            seen.subscribes.fetch_add(1, Ordering::SeqCst);
            let subscribed = RttSubscribed {
                channel: 0,
                channels: Vec::new(),
                epoch: 1,
                down_channels: None,
            };
            Some(serde_json::to_value(subscribed).unwrap())
        }
        Some("rtt.unsubscribe") => None,
        Some("rtt.read") if seen.hold.load(Ordering::SeqCst) => None,
        Some("rtt.read") if seen.unknown_stop.load(Ordering::SeqCst) => {
            let mut text =
                serde_json::to_value(reply("tick\n", 5, 0, 1, RttStopped::Timeout)).unwrap();
            text["stopped"] = UNKNOWN_STOP.into();
            Some(text)
        }
        Some("rtt.read") => {
            let text = reply("tick\n", 5, 0, 1, RttStopped::Timeout);
            Some(serde_json::to_value(text).unwrap())
        }
        // The status read the client makes before a first subscribe
        Some("session.status") => {
            let session = request["params"]["session_id"].as_str().unwrap();
            let status = session_status(session, "halted", None, &Value::Null);
            Some(serde_json::to_value(status).unwrap())
        }
        _ => panic!("the stub Hub has no answer for {request}"),
    }
}

fn session() -> SessionId {
    UNKNOWN_SESSION.parse().unwrap()
}

/// Reader of channel 0 held now
async fn opened(reader: &RttReader) -> RttReading<'_> {
    let end = Instant::now() + CUT_AFTER;
    let cancel = CancellationToken::new();
    let Opened::Held(reading) = open(reader, end, end, None, &cancel).await else {
        panic!("a free reader with no block did not open");
    };
    reading
}

async fn read(reading: &mut RttReading<'_>, hub: &Hub, then: Connection) -> Result<(), Failure> {
    let params = RttReadParams {
        session_id: session(),
        channel: 0,
        from: RttFrom::Word(RttFromWord::Oldest),
        max_bytes: RttReadLimit::new(MAX_RTT_READ_BYTES).unwrap(),
        wait_ms: RttWaitMs::default(),
        idle_ms: None,
        raw: false,
    };
    let end = Instant::now() + CUT_AFTER;
    let mut cut = Cut {
        at: end,
        deadline: end,
        timeout_ms: poll::millis(CUT_AFTER),
        then,
    };
    match reading
        .read(hub, params, &mut cut, &CancellationToken::new())
        .await
    {
        Ok(Some(_)) => Ok(()),
        Ok(None) => panic!("an uncancelled read answered cancelled"),
        Err(failure) => Err(failure),
    }
}

/// Wait until the stub hub saw this many connections end
async fn ended_within(seen: &Seen, ended: usize) {
    until_closed(|| seen.ended() >= ended).await;
    assert!(
        seen.ended() >= ended,
        "{} of {ended} connections ended in {CLOSE_BOUND:?}",
        seen.ended()
    );
}

#[tokio::test]
async fn a_reading_dropped_without_its_end_is_closed_at_the_next_open() {
    let (seen, hub) = stub_hub().await;
    let reader = hub.rtt_reader(session(), 0);
    let mut reading = opened(&reader).await;
    read(&mut reading, &hub, Connection::Keep).await.unwrap();
    assert_eq!(seen.opened(), (1, 1));
    drop(reading);
    let mut reading = opened(&reader).await;
    read(&mut reading, &hub, Connection::Keep).await.unwrap();
    assert_eq!(seen.opened(), (2, 2));
    ended_within(&seen, 1).await;
    // Closed once, an ended reading leaves the connection to the next open
    reading.end(&hub).await;
    let mut reading = opened(&reader).await;
    read(&mut reading, &hub, Connection::Keep).await.unwrap();
    assert_eq!(seen.opened(), (2, 2));
    reading.end(&hub).await;
}

#[tokio::test]
async fn an_open_whose_unsubscribe_gets_no_answer_is_cut_and_closes_the_connection() {
    let (seen, hub) = stub_hub().await;
    let reader = hub.rtt_reader(session(), 0);
    let mut reading = opened(&reader).await;
    read(&mut reading, &hub, Connection::Keep).await.unwrap();
    reading.end(&hub).await;
    let end = Instant::now() + CUT_AFTER;
    let cancel = CancellationToken::new();
    let block = Some(0x2400_0000);
    let cut = open(&reader, end, end, block, &cancel).await;
    assert!(matches!(cut, Opened::Cut));
    ended_within(&seen, 1).await;
}

#[tokio::test]
async fn an_ended_reading_keeps_its_connection_for_the_next_open() {
    let (seen, hub) = stub_hub().await;
    let reader = hub.rtt_reader(session(), 0);
    let mut reading = opened(&reader).await;
    read(&mut reading, &hub, Connection::Keep).await.unwrap();
    reading.end(&hub).await;
    let mut reading = opened(&reader).await;
    read(&mut reading, &hub, Connection::Keep).await.unwrap();
    assert_eq!(seen.opened(), (1, 1));
    assert_eq!(seen.ended(), 0);
    reading.end(&hub).await;
}

#[tokio::test]
async fn a_read_cut_with_close_closes_and_with_keep_keeps() {
    for (then, opened_after, ended) in [
        (Connection::Close, (2, 2), 1),
        (Connection::Keep, (1, 1), 0),
    ] {
        let (seen, hub) = stub_hub().await;
        let reader = hub.rtt_reader(session(), 0);
        let mut reading = opened(&reader).await;
        read(&mut reading, &hub, then).await.unwrap();
        seen.hold.store(true, Ordering::SeqCst);
        let cut = read(&mut reading, &hub, then).await;
        assert!(matches!(cut, Err(Failure::TimedOut { .. })), "{cut:?}");
        seen.hold.store(false, Ordering::SeqCst);
        read(&mut reading, &hub, then).await.unwrap();
        assert_eq!(seen.opened(), opened_after, "{then:?}");
        ended_within(&seen, ended).await;
        assert_eq!(seen.ended(), ended, "{then:?}");
        reading.end(&hub).await;
    }
}

#[tokio::test]
async fn an_ended_reading_of_a_forgotten_reader_closes_its_connection() {
    let (seen, hub) = stub_hub().await;
    let reader = hub.rtt_reader(session(), 0);
    let mut reading = opened(&reader).await;
    read(&mut reading, &hub, Connection::Keep).await.unwrap();
    hub.forget_rtt(session()).await;
    assert!(reading.client.is_some(), "the forget closed a held reading");
    reading.end(&hub).await;
    ended_within(&seen, 1).await;
}

#[tokio::test]
async fn a_forgotten_session_keeps_no_semihosting_offset() {
    let (_seen, hub) = stub_hub().await;
    *hub.console_next(session()).lock().await = Some(7);
    hub.forget_rtt(session()).await;
    assert_eq!(*hub.console_next(session()).lock().await, None);
    *hub.console_next(session()).lock().await = Some(7);
    hub.forget_console(session());
    assert_eq!(*hub.console_next(session()).lock().await, None);
}

#[tokio::test]
async fn an_rtt_read_answers_a_stop_word_it_does_not_know_with_its_text() {
    let (seen, hub) = stub_hub().await;
    seen.unknown_stop.store(true, Ordering::SeqCst);
    let folders = ReadFolders::resolve(&[]).unwrap();
    let arguments = json!({"session_id": UNKNOWN_SESSION, "timeout_ms": poll::millis(CUT_AFTER)});
    let result = crate::tools::call(
        &hub,
        &folders,
        &Allowed::default(),
        "opi_rtt_read",
        arguments.as_object().unwrap().clone(),
        &CancellationToken::new(),
        &crate::progress::Progress::off(),
    )
    .await
    .unwrap();
    let text = &result.content[0].as_text().unwrap().text;
    assert_ne!(result.is_error, Some(true), "{text}");
    let answer: Value = serde_json::from_str(text).unwrap();
    assert_eq!(answer["text"], "tick\n", "{answer}");
    assert_eq!(answer["stopped"], UNKNOWN_STOP, "{answer}");
}
