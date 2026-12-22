//! One session from attach to detach through the MCP tools

mod common;

use common::{Mcp, PROBE, TARGET, attached, drained, flash_events, rtt_hub, status, url};
use serde_json::json;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_attaches_flashes_reads_rtt_steps_and_detaches_on_one_session() {
    let hub = rtt_hub(&["rtt"]).await;
    let dir = tempfile::tempdir().unwrap();
    let mut mcp = Mcp::reading(&url(&hub), &[dir.path()]);
    mcp.initialize().await;

    let session = attached(
        &mut mcp,
        json!({"probe": PROBE, "target": TARGET, "transport": "jtag"}),
    )
    .await;

    flash_events(&mut mcp, &session, dir.path()).await;

    // The just-flashed session still gives the kept RTT text
    drained(&mut mcp, &session).await;

    mcp.ok("opi_debug_halt", json!({"session_id": session}))
        .await;
    mcp.ok(
        "opi_debug_run",
        json!({"session_id": session, "step": true}),
    )
    .await;
    let stepped = status(&mut mcp, session.parse().unwrap()).await;
    assert_eq!(stepped["run_state"], "halted", "{stepped}");
    assert_eq!(stepped["stop_reason"], "step", "{stepped}");

    mcp.ok("opi_session_detach", json!({"session_id": session}))
        .await;
    let listed = mcp.ok("opi_session_list", json!({})).await;
    assert_eq!(listed["sessions"], json!([]), "{listed}");
    assert!(mcp.close().await.success());
    hub.shutdown().await;
}
