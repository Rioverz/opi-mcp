//! Typed success answers: `outputSchema` and `structuredContent` of the
//! fixed-shape tools, text only for the others

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use common::{
    BP, BREAKPOINTS, HELD_READ_MS, Mcp, OutputSchema, RAM, SHORT_WAIT_MS, TARGET, TOOLS,
    TYPED_TOOLS, UNKNOWN, assert_error_form_of, assert_form_of, attached, cancel_in_the_hold,
    dead_url, firmware, flash_on, hub, merged, output_schemas, raw_image, rtt_rig_reading,
    rtt_rig_unattached, unanswered, url, write_on,
};
use serde_json::{Value, json};

/// Members of the done-command answer
const ACK: [&str; 2] = ["ok: boolean", "operation_id: integer"];

/// Members of the done-command answer that names the board
const BOARD_ACK: [&str; 7] = [
    "board.identity_warning?: string",
    "board.probe?: string",
    "board.serial?: string",
    "board.target?: string",
    "board: object",
    "ok: boolean",
    "operation_id: integer",
];

/// Members of a flash or compare result
const FLASHED: [&str; 13] = [
    "affected_address: null|string",
    "affected_region: null|string",
    "board.identity_warning?: string",
    "board.probe?: string",
    "board.serial?: string",
    "board.target?: string",
    "board: object",
    "bytes_written?: integer",
    "erased?: boolean",
    "operation_id: integer",
    "outcome: string",
    "warnings?: array",
    "warnings[]: string",
];

/// Every member of each typed tool, from the code that writes it
///
/// ? for one the answer may leave out, null for one it writes as null
const MEMBERS: [(&str, &[&str]); 17] = [
    (
        "opi_target_list",
        &[
            "next_offset?: integer",
            "offset: integer",
            "targets: array",
            "targets[].family: string",
            "targets[].provenance: string",
            "targets[].target: string",
            "targets[]: object",
            "total: integer",
        ],
    ),
    (
        "opi_session_acquire",
        &[
            "client_id: null|string",
            "connection_id: integer",
            "kind?: string",
            "role: string",
        ],
    ),
    (
        "opi_session_detach",
        &[
            "initial_state: string",
            "ok: boolean",
            "operation_id: integer",
            "outcome: string",
            "reason?: string",
            "resulting_state: string",
            "target_state_uncertain: boolean",
        ],
    ),
    ("opi_debug_halt", &ACK),
    ("opi_debug_run", &ACK),
    ("opi_debug_reset", &BOARD_ACK),
    (
        "opi_register_read",
        &["available: boolean", "name: string", "value: string"],
    ),
    (
        "opi_memory_read",
        &[
            "address: string",
            "data: string",
            "truncated: boolean",
            "words: array",
            "words[]: string",
        ],
    ),
    ("opi_memory_write", &BOARD_ACK),
    ("opi_flash_program", &FLASHED),
    ("opi_flash_verify", &FLASHED),
    (
        "opi_events_read",
        &[
            "events: array",
            "events[].method: string",
            "events[].params: any",
            "events[]: object",
            "lost: integer",
            "lost_unknown: boolean",
        ],
    ),
    ("opi_breakpoint_set", &ACK),
    ("opi_breakpoint_clear", &ACK),
    (
        "opi_rtt_read",
        &[
            "attached: boolean|null",
            "busy?: boolean",
            "ended_by?: null|string",
            "epoch: integer|null",
            "lost: integer",
            "next: integer|null",
            "stopped: null|string",
            "text: string",
        ],
    ),
    (
        "opi_debug_stack_trace",
        &[
            "ended_on_error: boolean",
            "frames: array",
            "frames[].function: string",
            "frames[].inlined: boolean",
            "frames[].location.column?: integer",
            "frames[].location.file: string",
            "frames[].location.line?: integer",
            "frames[].location?: object",
            "frames[].pc: string",
            "frames[]: object",
            "loaded: boolean",
            "truncated: boolean",
        ],
    ),
    (
        "opi_semihosting_read",
        &[
            "exit.exit_status?: integer",
            "exit.reason?: integer",
            "exit.subcode?: integer",
            "exit.success: boolean",
            "exit?: object",
            "lost: integer",
            "next: integer",
            "stopped: string",
            "stream: string",
            "text: string",
            "unsupported: integer",
        ],
    ),
];

type Schemas = BTreeMap<String, Option<OutputSchema>>;

/// Output schemas a server lists, no opi-hub needed
async fn served() -> Schemas {
    let mut mcp = Mcp::at(&dead_url());
    mcp.initialize().await;
    let tools = mcp.tools().await;
    assert!(mcp.close().await.success());
    output_schemas(&tools)
}

/// Schema of a typed tool
fn schema_of<'a>(schemas: &'a Schemas, tool: &str) -> &'a OutputSchema {
    schemas[tool]
        .as_ref()
        .unwrap_or_else(|| panic!("{tool} has no outputSchema"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exactly_the_fixed_shape_tools_have_an_output_schema() {
    let schemas = served().await;
    assert_eq!(schemas.len(), TOOLS.len());
    let typed: BTreeSet<&str> = schemas
        .iter()
        .filter(|(_, schema)| schema.is_some())
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(typed, BTreeSet::from(TYPED_TOOLS));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_output_schema_has_the_members_types_and_marks_of_the_code() {
    let schemas = served().await;
    assert_eq!(BTreeMap::from(MEMBERS).len(), TYPED_TOOLS.len());
    let error = schema_of(&schemas, "opi_target_list").error();
    for (tool, members) in MEMBERS {
        assert_eq!(schema_of(&schemas, tool).error(), error, "{tool}: error");
        assert_eq!(schema_of(&schemas, tool).members(), members, "{tool}");
    }
}

/// Member types of a results golden shape by path, optional marks dropped
fn golden_types(shape: &Value, at: &str, types: &mut BTreeMap<String, BTreeSet<String>>) {
    let own = match shape {
        Value::String(names) => names
            .split('|')
            .map(|name| name.replace("number", "integer"))
            .collect(),
        Value::Array(_) => BTreeSet::from(["array".to_owned()]),
        _ => BTreeSet::from(["object".to_owned()]),
    };
    types.insert(at.to_owned(), own);
    for element in shape.as_array().into_iter().flatten() {
        golden_types(element, &format!("{at}[]"), types);
    }
    for (name, member) in shape.as_object().into_iter().flatten() {
        assert_ne!(name, "one of", "{at}: {shape}");
        let dot = if at.is_empty() { "" } else { "." };
        let path = format!("{at}{dot}{}", name.trim_end_matches('?'));
        golden_types(member, &path, types);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_output_schema_allows_every_member_and_type_of_the_results_golden() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/results.json");
    let results: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let schemas = served().await;
    for tool in TYPED_TOOLS {
        let declared: BTreeMap<String, BTreeSet<String>> = schema_of(&schemas, tool)
            .members()
            .iter()
            .map(|line| {
                let (path, types) = line.split_once(": ").unwrap();
                let types = types.split('|').map(str::to_owned).collect();
                (path.replace('?', ""), types)
            })
            .collect();
        let mut seen = BTreeMap::new();
        golden_types(&results[tool]["result"], "", &mut seen);
        assert_eq!(
            seen.remove(""),
            Some(BTreeSet::from(["object".to_owned()])),
            "{tool}"
        );
        assert!(!seen.is_empty(), "{tool}");
        for (path, types) in seen {
            let allowed = declared
                .get(&path)
                .unwrap_or_else(|| panic!("{tool}: {path} is not in the schema"));
            assert!(
                types.is_subset(allowed),
                "{tool}: {path} is {types:?} in the golden, {allowed:?} in the schema"
            );
        }
    }
}

/// Successful calls checked against the schemas the same server lists
struct Checked {
    mcp: Mcp,
    schemas: Schemas,
    tools: BTreeSet<String>,
}

impl Checked {
    async fn new(mut mcp: Mcp) -> Self {
        let schemas = output_schemas(&mcp.tools().await);
        Self {
            mcp,
            schemas,
            tools: BTreeSet::new(),
        }
    }

    async fn ok(&mut self, tool: &str, arguments: Value) -> Value {
        let id = self.mcp.send_call(tool, arguments).await;
        self.answered(id, tool).await
    }

    /// Answer of a call already sent
    async fn answered(&mut self, id: i64, tool: &str) -> Value {
        let result = self.mcp.call_answer(id, tool).await;
        assert!(!result.is_error(), "{tool}: {}", result.0);
        assert_form_of(tool, self.schemas[tool].as_ref(), &result);
        self.tools.insert(tool.to_owned());
        result.json()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_fixed_shape_success_is_structured_and_its_text_is_the_same_json() {
    let dir = tempfile::tempdir().unwrap();
    let image = raw_image(dir.path());
    let rig = rtt_rig_reading(&["rtt"], &[dir.path()]).await;
    let on = json!({"session_id": rig.session});
    let with = |extra: Value| merged(on.clone(), &extra);
    let mut checked = Checked::new(rig.mcp).await;

    // First read of the session holds the reader, the second finds it busy
    let held = with(json!({"timeout_ms": HELD_READ_MS}));
    let mark = rig.frames.mark();
    let held = checked.mcp.send_call("opi_rtt_read", held).await;
    rig.frames.until_sent(mark, "rtt.read").await;
    let queued = with(json!({"timeout_ms": SHORT_WAIT_MS}));
    let queued = checked.ok("opi_rtt_read", queued).await;
    assert_eq!(queued["busy"], true, "{queued}");
    // No reply was read, so the members opi-hub fills are null
    for member in ["next", "epoch", "attached"] {
        assert_eq!(queued[member], Value::Null, "{queued}");
    }
    let held = checked.answered(held, "opi_rtt_read").await;
    assert!(held.get("busy").is_none(), "{held}");

    let all = checked
        .ok("opi_target_list", json!({"query": TARGET, "limit": 100}))
        .await;
    assert!(all.get("next_offset").is_none(), "{all}");
    let page = checked.ok("opi_target_list", json!({"limit": 1})).await;
    assert_eq!(page["next_offset"], 1, "{page}");
    checked.ok("opi_session_acquire", on.clone()).await;
    checked.ok("opi_debug_halt", on.clone()).await;
    checked
        .ok("opi_register_read", with(json!({"name": "pc"})))
        .await;
    let elf = dir.path().join("firmware.elf");
    std::fs::write(&elf, firmware()).unwrap();
    let elf = json!({"elf": elf.to_str().unwrap()});
    checked.ok("opi_debug_stack_trace", with(elf)).await;
    checked
        .ok(
            "opi_memory_read",
            with(json!({"address": RAM, "length": 5})),
        )
        .await;
    let written = checked
        .ok("opi_memory_write", write_on(json!(rig.session), None))
        .await;
    assert!(written["board"]["serial"].is_string(), "{written}");
    let flash = flash_on(json!(rig.session), &image, None);
    checked.ok("opi_flash_program", flash.clone()).await;
    checked.ok("opi_flash_verify", flash.clone()).await;
    let erased = checked
        .ok("opi_flash_program", merged(flash, &json!({"erase": true})))
        .await;
    assert_eq!(erased["erased"], true, "{erased}");
    checked
        .ok("opi_debug_reset", with(json!({"halt": true})))
        .await;
    checked
        .ok("opi_debug_run", with(json!({"step": true})))
        .await;
    checked.ok("opi_debug_run", on.clone()).await;
    let feed = checked.ok("opi_events_read", json!({})).await;
    assert_ne!(feed["events"], json!([]), "{feed}");

    // Text-only tools on the same server
    for tool in ["opi_hub_status", "opi_probe_list", "opi_session_list"] {
        checked.ok(tool, json!({})).await;
    }
    checked.ok("opi_debug_stop_reason", on.clone()).await;
    checked.ok("opi_session_detach", on).await;

    let breakpoints = hub(&BREAKPOINTS).await;
    let mut mcp = Mcp::at(&url(&breakpoints));
    mcp.initialize().await;
    let session = attached(&mut mcp, json!({})).await;
    let mut second = Checked::new(mcp).await;
    for tool in ["opi_breakpoint_set", "opi_breakpoint_clear"] {
        let at = json!({"session_id": session, "address": BP});
        second.ok(tool, at).await;
    }

    let mut console = rtt_rig_unattached(&["semihosting-console"], &[]).await;
    let session = attached(&mut console.mcp, json!({"semihosting": true})).await;
    let mut third = Checked::new(console.mcp).await;
    let read = json!({"session_id": session, "timeout_ms": SHORT_WAIT_MS});
    third.ok("opi_semihosting_read", read).await;

    let mut tools = checked.tools;
    tools.extend(second.tools);
    tools.extend(third.tools);
    for tool in TYPED_TOOLS {
        assert!(tools.contains(tool), "{tool} had no success");
    }
    assert!(checked.mcp.close().await.success());
    assert!(second.mcp.close().await.success());
    assert!(third.mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failure_of_a_fixed_shape_tool_keeps_its_error_shape() {
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    mcp.initialize().await;
    // One failure opi-hub answers, one the server finds itself
    for (tool, arguments, member) in [
        (
            "opi_register_read",
            json!({"session_id": UNKNOWN, "name": "pc"}),
            "code",
        ),
        ("opi_target_list", json!({"limit": 0}), "argument"),
    ] {
        let result = mcp.call(tool, arguments).await;
        assert!(result.is_error(), "{tool}: {}", result.0);
        let error = &result.0["structuredContent"];
        assert!(error.get(member).is_some(), "{tool}: {}", result.0);
        assert!(error["message"].is_string(), "{tool}: {}", result.0);
        assert_eq!(result.text(), error.to_string(), "{tool}");
    }
    assert!(mcp.close().await.success());
}

/// Refusal of a `opi_target_list` page size, as it was before the schemas
const LIMIT_REFUSED: &str = r#"{"action":"fix_request","argument":"limit","message":"argument `limit`: 0 is not from 1 to 200; nothing was sent to opi-hub","next_step":"change the call as the message says; the tool list shows each tool's arguments","origin":null,"reason":null,"target_state_uncertain":false}"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_fixed_shape_failure_fits_the_schema_a_client_checks_it_against() {
    let dir = tempfile::tempdir().unwrap();
    let image = raw_image(dir.path());
    let mut mcp = Mcp::reading(&dead_url(), &[dir.path()]);
    mcp.initialize().await;
    let schemas = output_schemas(&mcp.tools().await);

    let refused = mcp.call("opi_target_list", json!({"limit": 0})).await;
    assert_error_form_of(
        "opi_target_list",
        schemas["opi_target_list"].as_ref(),
        &refused,
    );
    assert_eq!(refused.text(), LIMIT_REFUSED);

    // No opi-hub listens, so every call fails to connect
    let on = |extra: Value| merged(json!({"session_id": UNKNOWN}), &extra);
    let calls = TYPED_TOOLS.map(|tool| {
        let arguments = match tool {
            "opi_target_list" | "opi_events_read" => json!({}),
            "opi_register_read" => on(json!({"name": "pc"})),
            "opi_memory_read" => on(json!({"address": RAM, "length": 4})),
            "opi_memory_write" => write_on(json!(UNKNOWN), None),
            "opi_flash_program" | "opi_flash_verify" => flash_on(json!(UNKNOWN), &image, None),
            "opi_breakpoint_set" | "opi_breakpoint_clear" => on(json!({"address": BP})),
            "opi_rtt_read" | "opi_semihosting_read" => on(json!({"timeout_ms": SHORT_WAIT_MS})),
            _ => on(json!({})),
        };
        (tool, arguments)
    });
    let no_session = ["opi_rtt_read", "opi_semihosting_read"]
        .map(|tool| (tool, json!({"timeout_ms": SHORT_WAIT_MS})));
    for (tool, arguments) in calls.into_iter().chain(no_session) {
        let result = mcp.call(tool, arguments).await;
        assert!(schemas[tool].is_some(), "{tool} has no outputSchema");
        assert_error_form_of(tool, schemas[tool].as_ref(), &result);
        let message = result.json()["message"].as_str().unwrap().to_owned();
        assert!(
            message.starts_with("cannot connect to opi-hub: none is running at "),
            "{tool}: {message}"
        );
    }
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_events_read_gets_no_answer_and_the_next_call_is_typed() {
    let mut rig = rtt_rig_unattached(&["rtt"], &[]).await;
    // The first call waits for the connection's subscribe
    rig.frames.gate_once("session.subscribe", "");
    let waiting =
        cancel_in_the_hold(&mut rig, "opi_events_read", json!({}), "session.subscribe").await;
    let next = json!({"query": TARGET});
    let found = rig.mcp.ok("opi_target_list", next).await;
    assert_ne!(found["total"], 0, "{found}");
    unanswered(&mut rig.mcp, waiting, "opi_events_read").await;
    assert!(rig.mcp.close().await.success());
}

/// Schema the reader tests start from
fn sample() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "anyOf": [
            {
                "type": "object",
                "properties": {
                    "count": {"type": "integer", "format": "uint32", "minimum": 0},
                    "low": {"type": "integer", "minimum": 5},
                    "maybe": {"type": ["string", "null"], "description": "text"},
                    "parts": {"type": "array", "items": {"$ref": "#/$defs/Part"}},
                    "open": true,
                },
                "required": ["count", "maybe"],
            },
            {"$ref": "#/$defs/Error"},
        ],
        "$defs": {
            "Part": {"type": "object", "properties": {"on": {"type": "boolean"}},
                "required": ["on"]},
            "Error": {"type": "object", "properties": {"message": {"type": "string"}},
                "required": ["message"]},
        },
    })
}

#[test]
fn the_schema_check_refuses_each_kind_of_wrong_value() {
    let schema = OutputSchema::read(&sample()).unwrap();
    let good = json!({"count": 1, "low": 5, "maybe": null, "parts": [{"on": true}], "open": [1]});
    schema.check(&good).unwrap();
    schema.check(&json!({"count": 0, "maybe": "a"})).unwrap();
    for (wrong, problem) in [
        (json!([]), "is not object"),
        (json!({"maybe": null}), "count is missing"),
        (json!({"count": 1}), "maybe is missing"),
        (json!({"count": "1", "maybe": null}), "is not integer"),
        (json!({"count": 1.5, "maybe": null}), "is not integer"),
        (json!({"count": -1, "maybe": null}), "is not \"uint32\""),
        (
            json!({"count": 4_294_967_296_u64, "maybe": null}),
            "is not \"uint32\"",
        ),
        (json!({"count": 1, "maybe": 2}), "is not string|null"),
        (json!({"count": 1, "maybe": null, "low": 4}), "is below 5"),
        (
            json!({"count": 1, "maybe": null, "parts": [{"on": true}, {"on": 1}]}),
            ".parts[1].on: 1 is not boolean",
        ),
        (
            json!({"count": 1, "maybe": null, "parts": [{}]}),
            "on is missing",
        ),
        (
            json!({"count": 1, "maybe": null, "more": 1}),
            "more is not in the schema",
        ),
    ] {
        let refusal = schema.check(&wrong).unwrap_err();
        assert!(refusal.contains(problem), "{wrong}: {refusal}");
    }

    let error = json!({"message": "no", "code": -1});
    schema.check_error(&error).unwrap();
    for wrong in [&good, &json!({"message": 1}), &json!({"code": -1})] {
        assert!(schema.check_error(wrong).is_err(), "{wrong}");
    }
    // A value both branches take tells a client nothing
    let mut open = sample();
    open["anyOf"][0]["properties"]["message"] = json!({"type": "string"});
    let open = OutputSchema::read(&open).unwrap();
    let both = json!({"count": 1, "maybe": null, "message": "no"});
    assert!(open.check(&both).is_err());
    assert!(open.check_error(&both).is_err());
}

#[test]
fn the_schema_reader_refuses_what_it_does_not_know() {
    for (pointer, member, value) in [
        ("", "additionalProperties", json!(false)),
        ("", "type", json!("array")),
        (
            "",
            "$schema",
            json!("http://json-schema.org/draft-07/schema#"),
        ),
        ("/anyOf/0", "required", json!(["count", "absent"])),
        ("/anyOf/0/properties/count", "maximum", json!(9)),
        ("/anyOf/0/properties/count", "format", json!("int128")),
        ("/anyOf/0/properties/count", "minimum", json!("0")),
        (
            "/anyOf/0/properties/count",
            "type",
            json!(["integer", "word"]),
        ),
        ("/anyOf/0/properties/count", "type", json!([])),
        ("/anyOf/0/properties/maybe", "enum", json!(["a"])),
        ("/anyOf/0/properties/maybe", "description", json!(1)),
        (
            "/anyOf/0/properties/parts",
            "items",
            json!({"$ref": "#/$defs/Gone"}),
        ),
        ("/anyOf/0/properties/parts", "items", json!(false)),
        ("/$defs/Part", "anyOf", json!([])),
        ("", "anyOf", json!([{"$ref": "#/$defs/Error"}])),
        (
            "",
            "anyOf",
            json!([{"$ref": "#/$defs/Error"}, {"$ref": "#/$defs/Error"}]),
        ),
        (
            "",
            "anyOf",
            json!([{"$ref": "#/$defs/Part"}, {"$ref": "#/$defs/Part"}]),
        ),
        ("", "anyOf", json!([{"$ref": "#/$defs/Part"}, true])),
        ("/$defs/Part/properties", "on", json!({"const": true})),
    ] {
        let mut schema = sample();
        schema.pointer_mut(pointer).unwrap()[member] = value;
        let read = OutputSchema::read(&schema);
        assert!(read.is_err(), "{pointer} {member} was read");
    }
}
