//! One RTT answer never holds the text of two epochs or of both sides
//! of a gap

mod common;

use common::{Rig, TICKS, count, drained, rtt_observer, rtt_rig, url};
use opi_protocol::RttFromWord;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};

const TOOL: &str = "opi_rtt_read";
const READ: &str = "rtt.read";
/// Bytes of the tick text, one epoch
const EPOCH_BYTES: u64 = 21;
/// Bytes of one flood line
const LINE: usize = 64;
/// Bytes of the first hub read, far below what the call may take
const FIRST: usize = 16 * LINE;

/// The hub ends a read at an epoch change. A change between two reads of
/// one call ends neither, the relay makes it so by the stop word
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_epoch_change_between_two_hub_reads_ends_the_call() {
    let mut rig = rtt_rig(&["rtt"]).await;
    let first = drained(&mut rig.mcp, &rig.session).await;
    let named = json!({"session_id": rig.session});
    rig.mcp.ok("opi_debug_reset", named).await;
    // The new epoch has its text once a read gives it
    let again = json!({"session_id": rig.session, "timeout_ms": 3000, "idle_ms": 300});
    let mut fresh = rig.mcp.ok(TOOL, again.clone()).await;
    if fresh["stopped"] == "epoch" {
        fresh = rig.mcp.ok(TOOL, again).await;
    }
    assert_eq!(fresh["text"], TICKS, "{fresh}");
    assert_ne!(fresh["epoch"], first["epoch"], "{fresh}");

    let oldest = json!({"session_id": rig.session, "from": "oldest", "timeout_ms": 1500});
    let mut check = async |case: &str, reads: usize| {
        let mark = rig.frames.mark();
        let answer = rig.mcp.ok(TOOL, oldest.clone()).await;
        let sent = count(&rig.frames.since(mark), READ);
        assert!(sent >= reads, "{case}: {sent} hub reads");
        assert_eq!(answer["text"], TICKS, "{case}: {answer}");
        assert_eq!(answer["epoch"], first["epoch"], "{case}: {answer}");
        assert_eq!(answer["next"], EPOCH_BYTES, "{case}: {answer}");
        assert_eq!(answer["stopped"], "epoch", "{case}: {answer}");
    };
    check("the hub says epoch", 1).await;
    rig.frames
        .answer_with(READ, &rig.session, Value::Null, "stopped", json!("timeout"));
    check("the hub says timeout", 2).await;

    // The text left out is what the next call reads
    let next = json!({"session_id": rig.session, "from": "next", "timeout_ms": 1500});
    let answer = rig.mcp.ok(TOOL, next).await;
    assert_eq!(answer["text"], TICKS, "{answer}");
    assert_eq!(answer["epoch"], fresh["epoch"], "{answer}");
    assert_eq!(answer["lost"], 0, "{answer}");
    assert!(rig.mcp.close().await.success());
}

/// Flood line numbers of the text, cut lines left out
fn numbers(text: &str) -> Vec<u64> {
    text.lines()
        .filter(|line| line.len() == LINE - 1)
        .map(|line| line[..10].parse().unwrap())
        .collect()
}

/// The first hub read has text and says that its wait ended. Its reply is
/// held until the hub ring has dropped the bytes after that text
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gap_between_two_hub_reads_ends_the_call() {
    let mut rig = rtt_rig(&["rtt-flood", "--rtt-rate", "200000"]).await;
    let small = json!({"session_id": rig.session, "timeout_ms": 3000, "max_bytes": LINE});
    rig.mcp.ok(TOOL, small).await;

    rig.frames
        .rewrite_on(READ, &rig.session, "max_bytes", json!(FIRST));
    rig.frames
        .answer_with(READ, &rig.session, Value::Null, "stopped", json!("timeout"));
    rig.frames.gate_once(READ, &rig.session);
    let mark = rig.frames.mark();
    let long = json!({"session_id": rig.session, "from": "latest",
        "timeout_ms": 15_000, "max_bytes": 65_536});
    let reading = rig.mcp.send_call(TOOL, long).await;
    rig.frames.until_at_gate(1).await;
    let Rig { _hub: hub, .. } = &rig;
    let hub_url = url(hub);
    // End of the ring, not before the end of the first text
    let newest = AtomicU64::new(0);
    let _latest = rtt_observer(&hub_url, &rig.session, RttFromWord::Latest, |read| {
        newest.store(read.next, Ordering::SeqCst);
        true
    })
    .await;
    let _oldest = rtt_observer(&hub_url, &rig.session, RttFromWord::Oldest, |read| {
        read.next - read.text.len() as u64 > newest.load(Ordering::SeqCst)
    })
    .await;
    rig.frames.open_gate();
    let mut answer = rig.mcp.call_answer(reading, TOOL).await.json();
    let text = answer["text"].take();
    let lines = numbers(text.as_str().unwrap());
    let sent = count(&rig.frames.since(mark), READ);
    println!("{sent} hub reads, {} lines, {answer}", lines.len());
    assert!(sent >= 2, "{sent} hub reads: {answer}");
    assert!(!lines.is_empty(), "{answer}");
    let jump = lines.windows(2).find(|pair| pair[1] != pair[0] + 1);
    assert_eq!(jump, None, "text of both sides of a gap: {answer}");
    assert_eq!(answer["stopped"], "epoch", "{answer}");
    assert_eq!(answer["lost"], 0, "{answer}");

    // The next call reports the gap
    let next = json!({"session_id": rig.session, "from": "next",
        "timeout_ms": 3000, "max_bytes": LINE});
    let after = rig.mcp.ok(TOOL, next).await;
    assert!(after["lost"].as_u64() > Some(0), "{after}");
    assert_eq!(after["epoch"], answer["epoch"], "{after}");
    assert!(rig.mcp.close().await.success());
}
