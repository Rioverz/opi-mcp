//! MCP handshake and tool list

mod common;

use common::{DESTRUCTIVE_TOOLS, Mcp, READ_TOOLS, TOOLS, dead_url, golden, tool_named};
use serde_json::{Value, json};
use std::path::Path;

/// Golden of the default tool list, from the crate root
const TOOLS_GOLDEN: &str = "tests/golden/tools.json";

/// JSON-RPC method not found
const METHOD_NOT_FOUND: i64 = -32601;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_handshake_answers_the_clients_version_and_names_opi_mcp_with_tools() {
    // No opi-hub, handshake and list never connect
    let mut mcp = Mcp::at(&dead_url());
    let info = mcp.initialize().await;
    assert_eq!(info["protocolVersion"], "2025-06-18", "{info}");
    assert_eq!(info["serverInfo"]["name"], "opi-mcp", "{info}");
    assert!(info["capabilities"]["tools"].is_object(), "{info}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prompt_and_resource_lists_are_method_not_found_and_tools_still_answer() {
    // Only tools are advertised, rmcp refuses the other lists
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;
    for method in ["prompts/list", "resources/list"] {
        let response = mcp.request(method, json!({})).await;
        assert_eq!(response["error"]["code"], METHOD_NOT_FOUND, "{response}");
        assert!(response.get("result").is_none(), "{response}");
    }
    assert_eq!(mcp.tools().await.len(), TOOLS.len());
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_list_holds_exactly_the_tools_each_with_an_object_schema() {
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;
    let tools = mcp.tools().await;
    let mut names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    let mut expected = TOOLS.to_vec();
    expected.sort_unstable();
    assert_eq!(names, expected);
    for tool in &tools {
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
    }
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_tool_says_whether_it_only_reads_and_whether_it_may_destroy() {
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;
    let tools = mcp.tools().await;
    for name in TOOLS {
        let tool = tool_named(&tools, name);
        let hints = &tool["annotations"];
        if READ_TOOLS.contains(&name) {
            assert_eq!(hints["readOnlyHint"], true, "{name}: {hints}");
        } else {
            // Set explicitly, missing destructive hint reads as true
            assert_eq!(hints["readOnlyHint"], false, "{name}: {hints}");
            let destructive = DESTRUCTIVE_TOOLS.contains(&name);
            assert_eq!(
                hints["destructiveHint"],
                json!(destructive),
                "{name}: {hints}"
            );
        }
    }
    let acquire = tool_named(&tools, "session_acquire");
    assert_eq!(
        acquire["annotations"]["destructiveHint"],
        Value::Bool(false),
        "{acquire}"
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_attach_schema_names_the_two_transports() {
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;
    let tools = mcp.tools().await;
    let attach = tool_named(&tools, "session_attach");
    let transport = &attach["inputSchema"]["properties"]["transport"];
    assert_eq!(transport["type"], "string", "{transport}");
    assert_eq!(transport["enum"], json!(["swd", "jtag"]), "{transport}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_rtt_read_schema_bounds_its_numbers_and_needs_a_timeout() {
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;
    let tools = mcp.tools().await;
    let read = tool_named(&tools, "rtt_read");
    let schema = &read["inputSchema"];
    let properties = &schema["properties"];
    for (name, minimum, maximum) in [
        ("timeout_ms", json!(1), json!(60_000)),
        ("max_bytes", json!(1), json!(65_536)),
    ] {
        assert_eq!(properties[name]["minimum"], minimum, "{name}: {schema}");
        assert_eq!(properties[name]["maximum"], maximum, "{name}: {schema}");
    }
    assert_eq!(properties["idle_ms"]["minimum"], 1, "{schema}");
    assert_eq!(properties["channel"]["default"], 0, "{schema}");
    let required = schema["required"].as_array().unwrap();
    assert!(!required.contains(&json!("session_id")), "{schema}");
    assert!(required.contains(&json!("timeout_ms")), "{schema}");
    assert!(!required.contains(&json!("channel")), "{schema}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_tool_schema_refuses_members_it_does_not_declare() {
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;
    let tools = mcp.tools().await;
    assert_eq!(tools.len(), TOOLS.len());
    for tool in &tools {
        let schema = &tool["inputSchema"];
        assert_eq!(schema["additionalProperties"], false, "{tool}");
    }
    let run_until = tool_named(&tools, "debug_run_until");
    let until = &run_until["inputSchema"]["properties"]["until"];
    assert_eq!(until["additionalProperties"], false, "{until}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_served_tool_list_matches_the_golden() {
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;
    let tools = Value::from(mcp.tools().await);
    golden(
        TOOLS_GOLDEN,
        &(serde_json::to_string_pretty(&tools).unwrap() + "\n"),
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_only_mode_lists_only_the_read_tools_as_the_golden_has_them() {
    let golden =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(TOOLS_GOLDEN)).unwrap();
    let golden: Vec<Value> = serde_json::from_str(&golden).unwrap();
    let reads: Vec<Value> = golden
        .into_iter()
        .filter(|tool| tool["annotations"]["readOnlyHint"] == true)
        .collect();
    let mut mcp = Mcp::start(&["--hub", &dead_url(), "--read-only"], &[]);
    mcp.initialize().await;
    let tools = mcp.tools().await;
    assert_eq!(tools, reads);
    assert!(mcp.close().await.success());
}
