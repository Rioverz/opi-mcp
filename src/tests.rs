use std::path::PathBuf;

use futures_util::{SinkExt, StreamExt};
use opi_hub::TlsStandIn;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

use super::*;
use crate::tools::tests::{UNKNOWN_SESSION, properties};

fn parsed(args: &[&str]) -> Result<Args, String> {
    parse(args.iter().map(|arg| (*arg).to_owned()))
}

fn run(hub: Option<&str>, allow_read: &[&str]) -> Args {
    run_accepting(hub, allow_read, &[])
}

fn run_accepting(hub: Option<&str>, allow_read: &[&str], accept: &[(&str, &str)]) -> Args {
    Args::Run {
        hub: hub.map(str::to_owned),
        allow_read: allow_read.iter().map(PathBuf::from).collect(),
        accept: accept
            .iter()
            .map(|(probe, chip)| Pair {
                probe: (*probe).to_owned(),
                chip: (*chip).to_owned(),
            })
            .collect(),
        read_only: false,
    }
}

#[test]
fn the_hub_flag_takes_a_url_in_either_spelling() {
    assert_eq!(parsed(&[]), Ok(run(None, &[])));
    assert_eq!(
        parsed(&["--hub", "wss://127.0.0.1:1"]),
        Ok(run(Some("wss://127.0.0.1:1"), &[]))
    );
    assert_eq!(
        parsed(&["--hub=wss://127.0.0.1:1"]),
        Ok(run(Some("wss://127.0.0.1:1"), &[]))
    );
    assert_eq!(parsed(&["--help"]), Ok(Args::Help));
}

#[test]
fn a_blank_hub_flag_is_a_usage_error_in_either_spelling() {
    for args in [
        &["--hub", ""][..],
        &["--hub", "  "],
        &["--hub="],
        &["--hub=  "],
        &["--hub", "\t"],
    ] {
        assert_eq!(parsed(args), Err(HUB_NEEDS_URL.to_owned()), "{args:?}");
    }
}

#[test]
fn a_hub_url_is_kept_as_given_spaces_included() {
    assert_eq!(
        parsed(&["--hub", " wss://127.0.0.1:1 "]),
        Ok(run(Some(" wss://127.0.0.1:1 "), &[]))
    );
    assert_eq!(
        parsed(&["--hub= wss://127.0.0.1:1"]),
        Ok(run(Some(" wss://127.0.0.1:1"), &[]))
    );
}

#[test]
fn anything_else_is_a_usage_error() {
    assert!(parsed(&["--hub"]).is_err());
    assert!(parsed(&["--port", "1"]).is_err());
}

#[test]
fn the_allow_read_flag_takes_a_folder_in_either_spelling_and_repeats_in_order() {
    assert_eq!(parsed(&["--allow-read", "a"]), Ok(run(None, &["a"])));
    assert_eq!(parsed(&["--allow-read=a"]), Ok(run(None, &["a"])));
    assert_eq!(
        parsed(&[
            "--allow-read",
            "a",
            "--hub",
            "wss://127.0.0.1:1",
            "--allow-read=b",
            "--allow-read",
            "c",
        ]),
        Ok(run(Some("wss://127.0.0.1:1"), &["a", "b", "c"]))
    );
}

#[test]
fn a_bare_allow_read_is_a_usage_error() {
    assert!(parsed(&["--allow-read"]).is_err());
    assert!(parsed(&["--hub", "wss://127.0.0.1:1", "--allow-read"]).is_err());
}

#[test]
fn the_accept_flag_takes_a_pair_in_either_spelling_and_repeats_in_order() {
    assert_eq!(
        parsed(&["--accept-failed-checks", "a=b"]),
        Ok(run_accepting(None, &[], &[("a", "b")]))
    );
    assert_eq!(
        parsed(&["--accept-failed-checks=a=b"]),
        Ok(run_accepting(None, &[], &[("a", "b")]))
    );
    assert_eq!(
        parsed(&[
            "--accept-failed-checks",
            "a=b",
            "--allow-read",
            "f",
            "--accept-failed-checks=x=y=STM32F072RB",
        ]),
        Ok(run_accepting(
            None,
            &["f"],
            &[("a", "b"), ("x=y", "STM32F072RB")]
        ))
    );
}

#[test]
fn a_pair_without_both_sides_is_a_usage_error() {
    assert!(parsed(&["--accept-failed-checks"]).is_err());
    for value in ["ab", "=b", "a="] {
        assert!(
            parsed(&["--accept-failed-checks", value]).is_err(),
            "{value}"
        );
        assert!(
            parsed(&[&format!("--accept-failed-checks={value}")]).is_err(),
            "{value}"
        );
    }
}

const SPLIT_TEXT: &[u8] = include_bytes!("../tests/fixtures/rtt-replies-split-text.jsonl");

fn settings(text: &str, max_bytes: usize, floor: Option<u64>, start: Option<u64>) -> String {
    json!({"text": text, "max_bytes": max_bytes, "floor": floor, "start": start}).to_string()
}

// Attached reply line that stopped on timeout
fn reply(text: &str, next: u64, lost: u64, epoch: u64) -> String {
    let reply = tools::reply(text, next, lost, epoch, opi_protocol::RttStopped::Timeout);
    serde_json::to_string(&reply).expect("a reply serializes")
}

fn input(lines: &[String]) -> Vec<u8> {
    lines.join("\n").into_bytes()
}

#[test]
fn fuzz_entry_gathers_and_finds_text_split_over_two_replies() {
    let read = rtt_replies_for_fuzzing(SPLIT_TEXT);
    assert_eq!(read.replies, 3);
    assert_eq!(read.skipped_lines, 0);
    assert_eq!(read.gathered, "boot\ninit done\nopi: ready\nidle\n");
    assert_eq!(read.gather_skipped, 0);
    assert!(read.found);
    assert_eq!(read.answer, "boot\ninit done\nopi: ready\n");
}

#[test]
fn fuzz_entry_counts_a_line_that_is_no_reply() {
    let mut bytes = SPLIT_TEXT.to_vec();
    bytes.extend_from_slice(b"{\"not\":\"a reply\"}\n");
    let plain = rtt_replies_for_fuzzing(SPLIT_TEXT);
    assert_eq!(
        rtt_replies_for_fuzzing(&bytes),
        RttRepliesRead {
            skipped_lines: 1,
            ..plain
        }
    );
}

#[test]
fn fuzz_entry_stops_after_sixteen_lines() {
    // Lines read after the settings line
    const LINES_READ: usize = 16;
    let mut lines = vec![settings("a", 10, None, None)];
    lines.extend(vec![reply("a\n", 2, 0, 1); LINES_READ + 1]);
    lines.push(r#"{"not":"a reply"}"#.to_owned());
    let read = rtt_replies_for_fuzzing(&input(&lines));
    assert_eq!(read.replies, LINES_READ);
    assert_eq!(read.skipped_lines, 0);
}

#[test]
fn fuzz_entry_runs_nothing_for_settings_the_tools_refuse() {
    let refused = [
        settings("", 10, None, None),
        settings(&"a".repeat(257), 10, None, None),
        settings("a", 0, None, None),
        r#"{"text":"a","max_by"#.to_owned(),
        r#"{"text":"a","max_bytes":10,"floor":null,"start":null,"more":1}"#.to_owned(),
        r#"{"text":"a","max_bytes":10,"floor":null}"#.to_owned(),
    ];
    for line in refused {
        let bytes = input(&[line.clone(), reply("a\n", 2, 0, 1)]);
        assert_eq!(
            rtt_replies_for_fuzzing(&bytes),
            RttRepliesRead::default(),
            "{line}"
        );
    }
}

#[test]
fn fuzz_entry_returns_on_odd_input() {
    let start = settings("é", 4, None, Some(10));
    let deep = format!("{}{}", "[".repeat(200), "]".repeat(200));
    let inputs = [
        Vec::new(),
        vec![0xff, 0xfe, b'\n', 0x80],
        input(&[start.clone(), r#"{"text":"ab","next":"#.to_owned()]),
        input(&[start.clone(), deep]),
        input(&[start.clone(), "a".repeat(1 << 20)]),
        input(&[
            start.clone(),
            reply("ab", 5, 0, 3),
            reply("cd", 4, 9, 3),
            reply("ef", 2, 0, 1),
        ]),
        input(&[
            settings("x", 3, None, Some(0)),
            reply("éé", 4, 0, 1),
            reply("aéé", 9, 0, 1),
            reply("é", 11, 0, 1),
        ]),
    ];
    for bytes in inputs {
        rtt_replies_for_fuzzing(&bytes);
    }
}

#[test]
fn fuzz_entry_leaves_out_text_below_the_floor() {
    let bytes = input(&[
        settings("opi: ready", 4096, Some(2), Some(0)),
        reply("opi: ready\n", 11, 0, 1),
        reply("boot\n", 16, 0, 2),
    ]);
    let read = rtt_replies_for_fuzzing(&bytes);
    assert_eq!(read.gather_skipped, 11);
    assert_eq!(read.gathered, "boot\n");
    assert!(!read.found);
}

#[test]
fn fuzz_entry_gather_counts_each_reply_from_its_own_start() {
    let bytes = input(&[
        settings("x", 25, None, Some(0)),
        reply(&"a".repeat(10), 10, 0, 1),
        reply(&"b".repeat(10), 20, 0, 1),
        reply(&"c".repeat(10), 30, 0, 1),
    ]);
    assert_eq!(rtt_replies_for_fuzzing(&bytes).gathered.len(), 30);
}

#[test]
fn fuzz_entry_gather_counts_bytes_not_text_from_the_first_start() {
    let bytes = input(&[
        settings("x", 2, None, Some(0)),
        reply("\u{fffd}", 1, 0, 1),
        reply("ab", 3, 0, 1),
    ]);
    assert_eq!(rtt_replies_for_fuzzing(&bytes).gathered, "\u{fffd}ab");
}

#[test]
fn the_read_only_flag_counts_once_and_refuses_accepted_pairs() {
    let read_only = |allow_read: &[&str]| match run(None, allow_read) {
        Args::Run {
            hub,
            allow_read,
            accept,
            ..
        } => Args::Run {
            hub,
            allow_read,
            accept,
            read_only: true,
        },
        _ => unreachable!(),
    };
    assert_eq!(parsed(&["--read-only"]), Ok(read_only(&[])));
    assert_eq!(parsed(&["--read-only", "--read-only"]), Ok(read_only(&[])));
    assert_eq!(
        parsed(&["--allow-read", "fw", "--read-only"]),
        Ok(read_only(&["fw"]))
    );
    for args in [
        &["--read-only", "--accept-failed-checks", "probe=chip"][..],
        &["--accept-failed-checks=probe=chip", "--read-only"],
    ] {
        assert_eq!(parsed(args), Err(READ_ONLY_CONFLICT.to_owned()), "{args:?}");
    }
    assert!(READ_ONLY_CONFLICT.starts_with("--read-only refuses --accept-failed-checks"));
    assert_eq!(
        parsed(&["--read-only=yes"]),
        Err("unexpected argument \"--read-only=yes\"".to_owned())
    );
    assert!(USAGE.contains("[--read-only]"));
}

#[path = "../tests/common/negotiate.rs"]
mod negotiate;

pub(crate) use negotiate::negotiated;

/// TLS listener of a local stub opi-hub and the endpoint that reaches it
pub(crate) async fn stub_listener() -> (TlsStandIn, Endpoint) {
    let listener = TlsStandIn::bind().await.unwrap();
    let endpoint = Endpoint::Url {
        url: listener.at.url.clone(),
        run_dir: listener.at.key_file.parent().unwrap().to_owned(),
    };
    (listener, endpoint)
}

/// Endpoint at a URL with a valid key that no hub at that URL holds
pub(crate) fn unconnected_at(url: &str) -> Endpoint {
    Endpoint::Url {
        url: url.to_owned(),
        run_dir: crate::tools::tests::stall::test_keys().to_owned(),
    }
}

/// Answer requests of one stub hub connection until its socket ends
///
///   answer: reply per request, None leaves it unanswered
pub(crate) async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
    mut socket: WebSocketStream<S>,
    answer: impl Fn(&Value) -> Option<Value>,
) {
    while let Some(Ok(Message::Text(text))) = socket.next().await {
        let request: Value = serde_json::from_str(&text).unwrap();
        let Some(result) = answer(&request) else {
            continue;
        };
        let reply = json!({"jsonrpc": "2.0", "id": request["id"], "result": result});
        if socket.send(Message::text(reply.to_string())).await.is_err() {
            break;
        }
    }
}

#[test]
fn a_key_file_without_a_url_exits_2_with_the_usage_error() {
    let environment = BTreeMap::from([(
        opi_client::KEY_FILE_VARIABLE.to_owned(),
        OsString::from("access.key"),
    )]);
    let args = ["opi-mcp".to_owned()].into_iter();
    assert_eq!(crate::run(&environment, args), ExitCode::from(2));
}

#[test]
fn the_usage_names_wss_and_the_key_file() {
    assert!(USAGE.contains("[--hub <wss://host:port>]"), "{USAGE}");
    assert!(USAGE.contains(opi_client::KEY_FILE_VARIABLE), "{USAGE}");
    assert!(USAGE.contains("opi hub trust"), "{USAGE}");
    // Only the TLS scheme is named
    assert!(!USAGE.replace("wss://", "").contains("ws://"), "{USAGE}");
}

// Tool-call line with no arguments member
const HUB_STATUS_LINE: &str = r#"{"name":"opi_hub_status"}"#;

// One tool-call input line
fn tool_line(name: &str, arguments: &Value) -> String {
    json!({"name": name, "arguments": arguments}).to_string()
}

// Entry run on one tool-call line
fn one_call(name: &str, arguments: &Value) -> ToolCallsRead {
    tool_calls_for_fuzzing(&input(&[tool_line(name, arguments)]))
}

// Last result text holds the words
fn assert_text(read: &ToolCallsRead, words: &str, tool: &str) {
    assert!(read.last_text.contains(words), "{tool}: {}", read.last_text);
}

/// Result of `run` on its own thread, none if it outlasts `bound`
pub(crate) fn on_thread<T: Send + 'static>(
    bound: std::time::Duration,
    run: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (sent, got) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // After a timeout no one receives, so the send result is dropped
        let _ = sent.send(run());
    });
    got.recv_timeout(bound).ok()
}

#[test]
fn fuzz_calls_carry_a_valid_call_to_the_hub_step() {
    let arguments = json!({"session_id": UNKNOWN_SESSION, "address": "0x20000000", "length": 4});
    let read = one_call("opi_memory_read", &arguments);
    assert_eq!(read.run, 1);
    assert_eq!(read.refused_arguments, 0);
    assert_eq!(read.other_errors, 1);
    assert_eq!(read.successes, 0);
    assert_text(&read, "cannot connect", "opi_memory_read");
    assert_text(&read, "opi-mcp-fuzz-no-hub", "opi_memory_read");
}

#[test]
fn fuzz_calls_classify_each_line() {
    let arguments = json!({"session_id": UNKNOWN_SESSION, "address": "nope", "length": 4});
    let read = one_call("opi_memory_read", &arguments);
    assert_eq!(read.run, 1);
    assert_eq!(read.refused_arguments, 1);
    assert_eq!(read.last_argument, "address");

    let lines = [
        tool_line("opi_memory_read", &arguments),
        HUB_STATUS_LINE.to_owned(),
    ];
    let read = tool_calls_for_fuzzing(&input(&lines));
    assert_eq!(read.refused_arguments, 1);
    assert_eq!(read.other_errors, 1);
    assert_eq!(read.last_argument, "address");
    assert_text(&read, "cannot connect", "opi_hub_status");

    let lines = [
        r#"{"name":"no_such_tool"}"#,
        "",
        "not json",
        r#"["opi_hub_status"]"#,
        r#"{"arguments":{}}"#,
        r#"{"name":7}"#,
        r#"{"name":"opi_hub_status","arguments":[]}"#,
        r#"{"name":"opi_hub_status","id":1}"#,
    ]
    .map(str::to_owned);
    let read = tool_calls_for_fuzzing(&input(&lines));
    assert_eq!(read.run, 2);
    assert_eq!(read.unknown, 1);
    assert_eq!(read.skipped, 6);
    assert_eq!(read.other_errors, 1);

    let mut bytes = b"\xff\n".to_vec();
    bytes.extend_from_slice(HUB_STATUS_LINE.as_bytes());
    assert_eq!(tool_calls_for_fuzzing(&bytes), ToolCallsRead::default());
}

#[test]
fn fuzz_calls_reach_every_tool() {
    let tools = tools::list();
    for tool in &tools {
        let name = tool.name.as_ref();
        let lines = [
            tool_line(name, &json!({})),
            tool_line(name, &json!({"bogus": 1})),
        ];
        let read = tool_calls_for_fuzzing(&input(&lines));
        assert_eq!(read.run, 2, "{name}");
        assert_eq!(read.unknown, 0, "{name}");
        assert_eq!(read.successes, 0, "{name}");
        assert_eq!(read.refused_arguments + read.other_errors, 2, "{name}");
    }
}

#[test]
fn fuzz_calls_stop_after_sixteen_lines() {
    // Lines one input runs
    const LINES_RUN: usize = 16;
    let lines = vec![HUB_STATUS_LINE.to_owned(); LINES_RUN + 1];
    let read = tool_calls_for_fuzzing(&input(&lines));
    assert_eq!(read.run, LINES_RUN);
    assert_eq!(read.skipped, 0);
    assert_eq!(read.other_errors, LINES_RUN);
}

#[test]
fn fuzz_calls_read_no_file() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
    let calls = [
        (
            "opi_flash_program",
            json!({"session_id": UNKNOWN_SESSION, "path": path, "format": "elf"}),
            "path",
        ),
        (
            "opi_elf_symbols",
            json!({"name": "main", "elf": path}),
            "elf",
        ),
    ];
    let folders = reads::ReadFolders::resolve(&[]).expect("no folders resolve");
    let not_allowed = reads::ReadError::NotAllowed {
        folders: folders.describe(),
    }
    .to_string();
    for (tool, arguments, argument) in calls {
        let read = one_call(tool, &arguments);
        assert_eq!(read.refused_arguments, 1, "{tool}: {}", read.last_text);
        assert_eq!(read.last_argument, argument, "{tool}");
        let result: Value = serde_json::from_str(&read.last_text).expect("a result is JSON");
        let message = result["message"].as_str().unwrap_or_default();
        assert!(message.contains(&not_allowed), "{tool}: {message}");
    }
}

#[test]
fn fuzz_calls_to_waiting_tools_end_at_the_hub_step() {
    let calls = [
        ("opi_debug_wait_halt", json!({})),
        (
            "opi_debug_run_until",
            json!({"address": "0x08000000", "until": {"address": "0x20000000", "at_least": 1}}),
        ),
        ("opi_debug_run_to", json!({"address": "0x08000000"})),
        ("opi_debug_run_to_text", json!({"text": "ready"})),
        ("opi_rtt_read", json!({})),
    ];
    for (tool, mut arguments) in calls {
        arguments["session_id"] = json!(UNKNOWN_SESSION);
        arguments["timeout_ms"] = properties(tool)["timeout_ms"]["maximum"].clone();
        let bytes = input(&[tool_line(tool, &arguments)]);
        let read = on_thread(opi_protocol::CONNECT_BOUND, move || {
            tool_calls_for_fuzzing(&bytes)
        })
        .unwrap_or_else(|| panic!("{tool}: no result in a connect bound"));
        assert_eq!(read.other_errors, 1, "{tool}: {}", read.last_text);
        assert_text(&read, "cannot connect", tool);
    }
}
