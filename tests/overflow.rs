//! Overflow notice, resubscribe, count gap, keep later events

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use common::{ANSWER_BOUND, Mcp, POLL, fixture, negotiated, recorded_stand_in};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

/// First snapshot sequence, gap starts after it
const FIRST_SEQ: u64 = 6;
/// Second snapshot sequence, last lost event
const SECOND_SEQ: u64 = 4_200;

/// Scripted opi-hub counters
#[derive(Debug, Default)]
struct Seen {
    connections: AtomicUsize,
    subscribes: AtomicUsize,
}

async fn send<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut WebSocketStream<S>, frame: &Value) {
    socket.send(Message::text(frame.to_string())).await.unwrap();
}

/// Next request, skip control frames, None at socket end
async fn request<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
) -> Option<Value> {
    while let Some(Ok(message)) = socket.next().await {
        if let Message::Text(text) = message {
            return Some(serde_json::from_str(text.as_str()).unwrap());
        }
    }
    None
}

/// Subscribe result with snapshot at event sequence
fn snapshot(event_seq: u64) -> Value {
    let mut snapshot = fixture("res_session_subscribe_snapshot")["result"].clone();
    snapshot["event_seq"] = event_seq.into();
    snapshot
}

/// Target recovered notice at event sequence
fn recovered(event_seq: u64) -> Value {
    let snapshot = fixture("res_session_subscribe_snapshot");
    let session = snapshot["result"]["sessions"][0]["status"]["session_id"]
        .as_str()
        .unwrap();
    json!({"jsonrpc": "2.0", "method": "session.target_recovered",
           "params": {"event_seq": event_seq, "session_id": session,
                      "target_epoch": 2, "reason": "target_lost"}})
}

/// One-connection scripted hub, overflow notice then event 4201
async fn scripted_hub(seen: Arc<Seen>) -> String {
    let (stand_in, url) = recorded_stand_in().await;
    tokio::spawn(async move {
        let mut socket = stand_in.accept().await.unwrap();
        // Accept only one connection so reconnect finds no hub or key
        drop(stand_in);
        seen.connections.fetch_add(1, Ordering::SeqCst);
        while let Some(request) = request(&mut socket).await {
            let id = &request["id"];
            if request["method"] == "hub.negotiate" {
                send(
                    &mut socket,
                    &json!({"jsonrpc": "2.0", "id": id, "result": negotiated()}),
                )
                .await;
            } else if request["method"] == "hub.status" {
                let result = fixture("res_hub_status")["result"].clone();
                send(
                    &mut socket,
                    &json!({"jsonrpc": "2.0", "id": id, "result": result}),
                )
                .await;
            } else if request["method"] == "session.subscribe" {
                let count = seen.subscribes.fetch_add(1, Ordering::SeqCst) + 1;
                let seq = if count == 1 { FIRST_SEQ } else { SECOND_SEQ };
                let reply = json!({"jsonrpc": "2.0", "id": id, "result": snapshot(seq)});
                send(&mut socket, &reply).await;
                if count == 1 {
                    send(&mut socket, &fixture("ntf_session_subscription_overflowed")).await;
                } else {
                    send(&mut socket, &recovered(SECOND_SEQ + 1)).await;
                }
            } else {
                panic!("the scripted Hub has no answer for {request}");
            }
        }
    });
    url
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_an_overflow_the_server_subscribes_again_counts_the_gap_and_keeps_the_next_event() {
    let seen = Arc::new(Seen::default());
    let mut mcp = Mcp::at(&scripted_hub(Arc::clone(&seen)).await);
    mcp.initialize().await;

    let start = Instant::now();
    let mut lost = 0;
    let events = loop {
        let feed = mcp.ok("opi_events_read", json!({})).await;
        lost += feed["lost"].as_u64().unwrap();
        let events = feed["events"].as_array().unwrap().clone();
        if !events.is_empty() {
            break events;
        }
        assert!(
            start.elapsed() < ANSWER_BOUND,
            "no event after the overflow in {ANSWER_BOUND:?}; lost {lost}, {} subscribes",
            seen.subscribes.load(Ordering::SeqCst)
        );
        tokio::time::sleep(POLL).await;
    };

    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(
        events[0]["method"], "session.target_recovered",
        "{events:?}"
    );
    assert_eq!(
        events[0]["params"]["event_seq"],
        SECOND_SEQ + 1,
        "{events:?}"
    );
    // Events 7 to 4200 lost, notice itself not kept
    assert_eq!(lost, SECOND_SEQ - FIRST_SEQ);
    assert_eq!(seen.subscribes.load(Ordering::SeqCst), 2);
    assert_eq!(seen.connections.load(Ordering::SeqCst), 1);
    assert!(mcp.close().await.success());
}

/// Events lost to the overflow may hide a flash, so a walk without elf
/// is refused; the scripted hub answers no walk, so nothing was sent
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_an_overflow_a_walk_without_an_elf_is_refused_unsent() {
    let seen = Arc::new(Seen::default());
    let mut mcp = Mcp::at(&scripted_hub(Arc::clone(&seen)).await);
    mcp.initialize().await;
    // The event after the overflow comes once the gap is counted
    let start = Instant::now();
    while mcp.ok("opi_events_read", json!({})).await["events"]
        .as_array()
        .unwrap()
        .is_empty()
    {
        assert!(
            start.elapsed() < ANSWER_BOUND,
            "no event after the overflow"
        );
        tokio::time::sleep(POLL).await;
    }

    let session = recovered(0)["params"]["session_id"].clone();
    let result = mcp
        .call("opi_debug_stack_trace", json!({"session_id": session}))
        .await;
    assert!(result.is_error(), "{}", result.0);
    let failure = result.json();
    let message = failure["message"].as_str().unwrap();
    assert!(
        message.starts_with("a flash by any client, or lost hub events"),
        "{failure}"
    );
    assert_eq!(seen.subscribes.load(Ordering::SeqCst), 2);
    assert!(mcp.close().await.success());
}
