//! Read-only eval: its shape, its fixture and answers derived from real tool calls

mod common;

use std::path::{Path, PathBuf};

use common::{Mcp, READ_TOOLS, eval_calls, golden_bytes, hub, sample_elf, url};
use serde_json::Value;

const EVAL_XML: &str = "evals/read-only.xml";
const SAMPLE_ELF: &str = "evals/sample.elf";
const PAIRS: usize = 10;
const ELF_SYMBOLS: &str = "opi_elf_symbols";
const TARGET_LIST: &str = "opi_target_list";

fn crate_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

/// Text between open and close at the start of rest, and what follows
fn element<'a>(rest: &'a str, tag: &str) -> (&'a str, &'a str) {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let rest = rest.trim_start();
    let inner = rest
        .strip_prefix(&open)
        .unwrap_or_else(|| panic!("expected {open} at: {rest:.60}"));
    let end = inner
        .find(&close)
        .unwrap_or_else(|| panic!("no {close} after: {inner:.60}"));
    (&inner[..end], &inner[end + close.len()..])
}

/// Question and answer of every pair, with the data contract checked
fn pairs(xml: &str) -> Vec<(String, String)> {
    let mut rest = xml.trim_start();
    // Comments only before the evaluation
    while let Some(comment) = rest.strip_prefix("<!--") {
        let end = comment.find("-->").expect("unclosed comment");
        rest = comment[end + 3..].trim_start();
    }
    let (body, tail) = element(rest, "evaluation");
    assert_eq!(tail.trim(), "", "text after </evaluation>");
    let mut found = Vec::new();
    let mut body = body.trim_start();
    while !body.is_empty() {
        let (pair, after) = element(body, "qa_pair");
        let (question, pair_rest) = element(pair, "question");
        let (answer, pair_rest) = element(pair_rest, "answer");
        assert_eq!(pair_rest.trim(), "", "other text in a pair: {pair}");
        for text in [question, answer] {
            assert!(!text.trim().is_empty(), "empty element in: {pair}");
            assert!(
                !text.contains('<') && !text.contains('&'),
                "markup, entity or CDATA in: {text}"
            );
        }
        found.push((question.trim().to_owned(), answer.trim().to_owned()));
        body = after.trim_start();
    }
    found
}

#[test]
fn the_eval_holds_ten_pairs_of_one_question_and_one_answer() {
    let xml = std::fs::read_to_string(crate_path(EVAL_XML)).unwrap();
    assert_eq!(pairs(&xml).len(), PAIRS);
}

#[test]
fn the_contract_reader_refuses_what_the_contract_forbids() {
    let good = "<!-- c -->\n<evaluation><qa_pair><question>q</question><answer>a</answer></qa_pair></evaluation>";
    assert_eq!(pairs(good), vec![("q".to_owned(), "a".to_owned())]);
    for bad in [
        "<evaluation><qa_pair><question>q</question></qa_pair></evaluation>",
        "<evaluation><qa_pair><question> </question><answer>a</answer></qa_pair></evaluation>",
        "<evaluation><qa_pair><question>q</question><answer>a &amp; b</answer></qa_pair></evaluation>",
        "<evaluation><qa_pair><question>q</question><answer>a</answer><note/></qa_pair></evaluation>",
        "<evaluation><!-- c --><qa_pair><question>q</question><answer>a</answer></qa_pair></evaluation>",
    ] {
        assert!(std::panic::catch_unwind(|| pairs(bad)).is_err(), "{bad}");
    }
}

#[test]
fn every_eval_call_is_a_read_tool_and_names_the_given_elf() {
    let elf = "given.elf";
    let calls = eval_calls(elf);
    assert_eq!(calls.len(), PAIRS);
    for call in calls.iter().flatten() {
        assert!(READ_TOOLS.contains(&call.tool), "{}", call.tool);
        match call.tool {
            ELF_SYMBOLS => assert_eq!(call.arguments["elf"], elf, "{}", call.arguments),
            TARGET_LIST => assert!(call.arguments["query"].is_string(), "{}", call.arguments),
            other => panic!("tool {other} outside the eval's two"),
        }
    }
}

#[test]
fn the_sample_elf_is_the_builders_output() {
    golden_bytes(SAMPLE_ELF, &sample_elf().bytes());
}

#[test]
fn golden_bytes_refuses_other_bytes_and_a_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("kept.bin");
    std::fs::write(&file, b"kept").unwrap();
    let path = file.to_str().unwrap().to_owned();
    golden_bytes(&path, b"kept");

    let blessing = std::env::var_os("OPI_BLESS").is_some();
    // Same length, one byte differs
    let same_length = std::panic::catch_unwind(|| golden_bytes(&path, b"kepT"));
    assert_eq!(same_length.is_err(), !blessing, "same-length bytes");
    if blessing {
        std::fs::write(&file, b"kept").unwrap();
    }
    let other = std::panic::catch_unwind(|| golden_bytes(&path, b"other"));
    if blessing {
        assert!(other.is_ok());
        assert_eq!(std::fs::read(&file).unwrap(), b"other");
    } else {
        assert!(other.is_err(), "other bytes passed");
        assert_eq!(std::fs::read(&file).unwrap(), b"kept");
        let missing = dir.path().join("missing.bin");
        let missing = missing.to_str().unwrap().to_owned();
        assert!(std::panic::catch_unwind(|| golden_bytes(&missing, b"x")).is_err());
    }
}

/// The one symbol of an `opi_elf_symbols` result
fn symbol(result: &Value) -> &Value {
    let symbols = result["symbols"]
        .as_array()
        .unwrap_or_else(|| panic!("{result}"));
    assert_eq!(symbols.len(), 1, "{result}");
    &symbols[0]
}

fn hex(value: &Value) -> u64 {
    let text = value
        .as_str()
        .unwrap_or_else(|| panic!("not text: {value}"));
    u64::from_str_radix(text.strip_prefix("0x").unwrap(), 16).unwrap()
}

fn size(result: &Value) -> u64 {
    symbol(result)["size"].as_u64().unwrap()
}

fn start(result: &Value) -> u64 {
    hex(&symbol(result)["address"])
}

fn end(result: &Value) -> u64 {
    start(result) + size(result)
}

fn name(result: &Value) -> String {
    symbol(result)["name"].as_str().unwrap().to_owned()
}

/// The address argument of an address call, checked against what it should be
fn asked_at(call: &common::EvalCall, address: u64) {
    assert_eq!(
        hex(&call.arguments["address"]),
        address,
        "{}",
        call.arguments
    );
}

/// Field of the row named target in a `opi_target_list` page
fn row_field(page: &Value, target: &str, field: &str) -> String {
    let row = page["targets"]
        .as_array()
        .unwrap_or_else(|| panic!("{page}"))
        .iter()
        .find(|row| row["target"] == target)
        .unwrap_or_else(|| panic!("no row {target}: {page}"));
    row[field].as_str().unwrap().to_owned()
}

/// The one value both targets give for field
fn shared(calls: &[common::EvalCall], results: &[Value], field: &str) -> String {
    let values: Vec<String> = calls
        .iter()
        .zip(results)
        .map(|(call, page)| row_field(page, call.arguments["query"].as_str().unwrap(), field))
        .collect();
    assert_eq!(values.len(), 2);
    assert_eq!(values[0], values[1], "{field}");
    values[0].clone()
}

/// The answer to pair n, worked out from its call results as the question states
fn derive(n: usize, calls: &[common::EvalCall], r: &[Value]) -> String {
    match n {
        0 => (size(&r[0]) - size(&r[1])).to_string(),
        2 => {
            asked_at(&calls[1], end(&r[0]));
            assert_eq!(start(&r[1]), end(&r[0]), "{}", r[1]);
            assert_eq!(symbol(&r[1])["kind"], "function", "{}", r[1]);
            name(&r[1])
        }
        3 => (start(&r[1]) - start(&r[0])).to_string(),
        // Questions 2 and 5: the symbol that holds the byte after an end
        1 | 4 => {
            asked_at(&calls[1], end(&r[0]));
            name(&r[1])
        }
        5 => r
            .iter()
            .max_by_key(|result| size(result))
            .map(name)
            .unwrap(),
        6 => r.iter().map(size).sum::<u64>().to_string(),
        7 => {
            let functions: Vec<&Value> = r
                .iter()
                .map(symbol)
                .filter(|s| s["kind"] == "function")
                .collect();
            assert_eq!(functions.len(), 1, "{r:?}");
            functions[0]["address"].as_str().unwrap().to_owned()
        }
        8 => shared(calls, r, "family"),
        9 => shared(calls, r, "provenance"),
        _ => panic!("no pair {n}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_answer_follows_from_its_tool_calls() {
    let xml = std::fs::read_to_string(crate_path(EVAL_XML)).unwrap();
    let expected = pairs(&xml);
    let folder = crate_path("evals");
    let elf = crate_path(SAMPLE_ELF);
    let calls = eval_calls(elf.to_str().unwrap());
    assert_eq!(calls.len(), expected.len());

    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::reading(&url(&hub), &[folder.as_path()]);
    mcp.initialize().await;
    for (n, (pair, (question, answer))) in calls.iter().zip(&expected).enumerate() {
        let mut results = Vec::new();
        for call in pair {
            results.push(mcp.ok(call.tool, call.arguments.clone()).await);
        }
        let derived = derive(n, pair, &results);
        assert_eq!(&derived, answer, "pair {}: {question}", n + 1);
    }
    assert!(mcp.close().await.success());
}
