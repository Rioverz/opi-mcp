//! Full agent path, attach, memory, register, flash, events, detach

mod common;

use common::{Mcp, PROBE, RAM, TARGET, flash_events, hub, url};
use serde_json::{Value, json};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_attaches_writes_reads_flashes_sees_the_flash_and_detaches() {
    let hub = hub(&["success"]).await;
    let dir = tempfile::tempdir().unwrap();
    let mut mcp = Mcp::reading(&url(&hub), &[dir.path()]);
    mcp.initialize().await;

    let probes = mcp.ok("opi_probe_list", json!({})).await;
    assert!(
        probes["probes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|probe| probe["selector"] == PROBE),
        "{probes}"
    );

    let attached = mcp
        .ok(
            "opi_session_attach",
            json!({"probe": PROBE, "target": TARGET, "transport": "jtag"}),
        )
        .await;
    let session = attached["status"]["session_id"]
        .as_str()
        .unwrap_or_else(|| panic!("no session id: {attached}"))
        .to_owned();

    mcp.ok(
        "opi_memory_write",
        json!({"session_id": session, "address": RAM, "data": "a1b2c3d4"}),
    )
    .await;
    let block = mcp
        .ok(
            "opi_memory_read",
            json!({"session_id": session, "address": RAM, "length": 4}),
        )
        .await;
    assert_eq!(block["data"], "a1b2c3d4", "{block}");
    assert_eq!(block["address"], "0x20000000", "{block}");

    let register = mcp
        .ok(
            "opi_register_read",
            json!({"session_id": session, "name": "pc"}),
        )
        .await;
    assert_eq!(register["name"], "pc", "{register}");
    assert_eq!(register["value"], "0x00000000", "{register}");

    // Progress events precede flash result
    let (events, lost_count) = flash_events(&mut mcp, &session, dir.path()).await;
    assert!(
        events
            .iter()
            .any(|event| event["method"] == "flash.progress"
                && event["params"]["session_id"] == session),
        "no flash.progress: lost {lost_count}, {events:?}"
    );

    mcp.ok("opi_session_detach", json!({"session_id": session}))
        .await;
    let list = mcp.ok("opi_session_list", json!({})).await;
    assert_eq!(list["sessions"], json!([]), "{list}");

    let lines = mcp.stdout_lines();
    assert!(mcp.close().await.success());
    for line in lines {
        let message: Value = serde_json::from_str(&line)
            .unwrap_or_else(|error| panic!("stdout line is not JSON ({error}): {line}"));
        assert_eq!(message["jsonrpc"], "2.0", "{line}");
    }
}
