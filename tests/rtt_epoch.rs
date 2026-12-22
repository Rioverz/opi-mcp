//! One RTT answer never holds the text of two epochs or of both sides
//! of a gap

mod common;

use common::{TICKS, count, drained, rtt_rig};
use serde_json::{Value, json};
use std::time::Duration;

const TOOL: &str = "opi_rtt_read";
const READ: &str = "rtt.read";
/// Bytes of the tick text, one epoch
const EPOCH_BYTES: u64 = 21;
/// Bytes of one flood line
const LINE: usize = 64;
/// Longer than the hub ring of 128 KiB takes to fill
const HELD: Duration = Duration::from_secs(3);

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

/// The first hub read ends by its wait with text. Its reply is held
/// until the hub ring has dropped the bytes after that text
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gap_between_two_hub_reads_ends_the_call() {
    let mut rig = rtt_rig(&["rtt-flood", "--rtt-rate", "200000"]).await;
    let small = json!({"session_id": rig.session, "timeout_ms": 3000, "max_bytes": LINE});
    rig.mcp.ok(TOOL, small).await;

    rig.frames
        .rewrite_on(READ, &rig.session, "wait_ms", json!(200));
    rig.frames.hold_once(READ, &rig.session, HELD);
    let mark = rig.frames.mark();
    let long = json!({"session_id": rig.session, "from": "latest",
        "timeout_ms": 15_000, "max_bytes": 65_536});
    let mut answer = rig.mcp.ok(TOOL, long).await;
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
