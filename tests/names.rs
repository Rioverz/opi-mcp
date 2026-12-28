//! Tool names: all have the prefix, an old name only names its new one

mod common;

use std::collections::BTreeSet;

use common::{Mcp, READ_TOOLS, Relay, TOOLS, dead_url, exit_of, hub, old_names_in};
use serde_json::{Value, json};

/// Tool names of 0.9.0, before the prefix
const OLD_NAMES: [&str; 25] = common::OLD_NAMES;
/// Tools added after 0.9.0, named with the prefix from the start
const NEW_TOOLS: [&str; 3] = [
    "opi_debug_stack_trace",
    "opi_flash_verify",
    "opi_semihosting_read",
];
/// Names that never were a tool, some close to one
const NEVER_A_TOOL: [&str; 9] = [
    "no_such_tool",
    "",
    "memory",
    "memory_reads",
    "Memory_read",
    "target_halt",
    "opi_",
    "opi_no_such_tool",
    "opi_opi_memory_read",
];

/// Names the server lists
async fn listed(mcp: &mut Mcp) -> Vec<String> {
    mcp.tools()
        .await
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect()
}

/// Call must be the unknown-tool error with this text and nothing more
async fn assert_no_tool(mcp: &mut Mcp, name: &str, text: &str) {
    let answer = mcp.call_raw(name, json!({})).await;
    assert_eq!(
        answer["error"],
        json!({"code": -32602, "message": text}),
        "{name}: {answer}"
    );
    assert!(answer.get("result").is_none(), "{name}: {answer}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_list_is_each_old_name_once_with_the_prefix() {
    let mut expected: BTreeSet<String> =
        OLD_NAMES.iter().map(|name| format!("opi_{name}")).collect();
    assert_eq!(expected.len(), 25);
    expected.extend(NEW_TOOLS.map(str::to_owned));
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;
    let names = listed(&mut mcp).await;
    assert_eq!(names.len(), 28, "{names:?}");
    assert_eq!(names.iter().cloned().collect::<BTreeSet<_>>(), expected);
    assert!(mcp.close().await.success());

    let mut mcp = Mcp::start(&["--hub", &dead_url(), "--read-only"], &[]);
    mcp.initialize().await;
    let names = listed(&mut mcp).await;
    assert_eq!(names.len(), READ_TOOLS.len(), "{names:?}");
    assert!(
        names.iter().all(|name| expected.contains(name)),
        "{names:?}"
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_name_answers_its_new_name_and_runs_nothing() {
    let hub = hub(&["success"]).await;
    let relay = Relay::to(&hub).await;
    for mode in [&["--read-only"][..], &[]] {
        let url = relay.url();
        let mut mcp = Mcp::start(&[&["--hub", &url], mode].concat(), &[]);
        mcp.initialize().await;
        for name in OLD_NAMES {
            let text = format!("no tool named {name}; it is now opi_{name}");
            assert_no_tool(&mut mcp, name, &text).await;
        }
        assert_eq!(relay.accepted(), 0, "an old name connected to the Hub");
        assert!(mcp.close().await.success());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_name_that_never_was_a_tool_answers_as_before() {
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;
    for name in NEVER_A_TOOL {
        assert_no_tool(&mut mcp, name, &format!("no tool named {name}")).await;
    }
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_text_of_the_tool_list_and_the_help_names_tools_as_listed() {
    let mut mcp = Mcp::at(&dead_url());
    let hello = mcp.initialize().await;
    let tools = mcp.tools().await;
    assert!(mcp.close().await.success());
    let help = exit_of(&["--help"]);
    let help = String::from_utf8([help.stdout, help.stderr].concat()).unwrap();

    let list = Value::from(tools).to_string();
    for (text, named) in [(&list, 10), (&help, 1), (&hello.to_string(), 0)] {
        assert_eq!(old_names_in(text), Vec::<&str>::new(), "{text}");
        let hits = TOOLS.iter().filter(|name| text.contains(**name)).count();
        assert!(hits >= named, "{hits} tools named: {text}");
    }
}

/// The scan the texts are held to
#[test]
fn the_scan_finds_an_old_name_only_as_a_whole_word() {
    assert_eq!(old_names_in("call memory_read, then"), ["memory_read"]);
    assert_eq!(old_names_in("debug_run_to_text"), ["debug_run_to_text"]);
    assert!(old_names_in("opi_memory_read; memory_reads; xdebug_run").is_empty());
}
