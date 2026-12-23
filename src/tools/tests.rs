use std::time::Duration;

use super::args::UntilArgs;
use super::poll::tests::SLACK;
use super::*;
use opi_protocol::{CONNECT_BOUND, SessionStatus};
use serde_json::json;
use tokio::time::Instant;

/// Valid session id no opi-hub made
pub(crate) const UNKNOWN_SESSION: &str = "sess-0123456789abcdef0123456789abcdef";

/// Listed tool of the name
fn listed_tool(name: &str) -> Tool {
    list().into_iter().find(|tool| tool.name == name).unwrap()
}

/// Input schema properties of the tool named
pub(crate) fn properties(tool: &str) -> Value {
    Value::Object((*listed_tool(tool).input_schema).clone())["properties"].clone()
}

/// Listed session on a probe, controlled by the client named or free
pub(super) fn session_status(
    session: &str,
    run_state: &str,
    controller: Option<&str>,
    detached_reason: &Value,
) -> SessionStatus {
    serde_json::from_value(session_json(
        session,
        run_state,
        controller,
        detached_reason,
    ))
    .unwrap()
}

/// Halted free session on probe `selector`, attached as `target`
pub(crate) fn session_on(selector: &str, serial: Option<&str>, target: Value) -> SessionStatus {
    let mut status = session_json(UNKNOWN_SESSION, "halted", None, &Value::Null);
    status["probe"]["selector"] = json!(selector);
    status["probe"]["serial"] = json!(serial);
    status["target"] = target;
    serde_json::from_value(status).unwrap()
}

fn session_json(
    session: &str,
    run_state: &str,
    controller: Option<&str>,
    detached_reason: &Value,
) -> Value {
    json!({
        "session_id": session,
        "run_state": run_state,
        "controller": controller.map(|client| json!({
            "role": "controller",
            "connection_id": 7,
            "client_id": client,
        })),
        "target": null,
        "probe": {
            "selector": format!("probe-{session}"),
            "serial": null,
            "kind": "other",
            "connection_state": "in_use",
        },
        "target_epoch": 1,
        "stop_reason": null,
        "detached_reason": detached_reason,
    })
}

#[test]
fn a_bad_or_missing_argument_is_named() {
    let missing = arguments::<WriteArgs>(JsonObject::from_iter([
        ("session_id".to_owned(), Value::from(UNKNOWN_SESSION)),
        ("data".to_owned(), Value::from("00")),
    ]));
    assert!(
        matches!(missing, Err(Failure::Argument { ref name, .. }) if name == "address"),
        "{missing:?}"
    );
    let wrong = arguments::<ReadArgs>(JsonObject::from_iter([
        ("session_id".to_owned(), Value::from(UNKNOWN_SESSION)),
        ("address".to_owned(), Value::from("high")),
        ("length".to_owned(), Value::from(4)),
    ]));
    assert!(
        matches!(wrong, Err(Failure::Argument { ref name, .. }) if name == "address"),
        "{wrong:?}"
    );
}

#[test]
fn width_and_format_take_the_contracts_names() {
    let read: ReadArgs = arguments(JsonObject::from_iter([
        ("session_id".to_owned(), Value::from(UNKNOWN_SESSION)),
        ("address".to_owned(), Value::from(0)),
        ("length".to_owned(), Value::from(4)),
        ("width".to_owned(), Value::from(16)),
    ]))
    .unwrap();
    assert_eq!(read.width, Some(AccessWidth::Bits16));
    let flash = schema::<FlashArgs>();
    assert_eq!(
        flash["properties"]["format"]["enum"],
        serde_json::json!(["elf", "hex", "raw"])
    );
    let read = schema::<ReadArgs>();
    assert_eq!(
        read["properties"]["width"]["enum"],
        serde_json::json!([8, 16, 32])
    );
}

#[test]
fn each_tool_is_listed_once_with_its_hints() {
    let tools = list();
    assert_eq!(tools.len(), 26);
    let reset = listed_tool("opi_debug_reset");
    let hints = reset.annotations.as_ref().unwrap();
    assert_eq!(hints.read_only_hint, Some(false));
    assert_eq!(hints.destructive_hint, Some(true));
}

#[test]
fn the_nested_until_word_takes_the_inline_address_shapes() {
    let run_until = schema::<RunUntilArgs>();
    let shapes = &run_until["properties"]["address"]["anyOf"];
    assert_eq!(shapes.as_array().map(Vec::len), Some(2), "{run_until:?}");
    let until = &run_until["properties"]["until"]["properties"];
    assert_eq!(&until["address"]["anyOf"], shapes, "{until}");
    assert_eq!(&until["at_least"]["anyOf"], shapes, "{until}");
    let text = serde_json::to_string(&*run_until).unwrap();
    assert!(!text.contains("$ref") && !text.contains("$defs"), "{text}");
}

#[test]
fn the_rtt_read_schema_is_inline_with_four_start_shapes() {
    let read = schema::<rtt::RttReadArgs>();
    let text = serde_json::to_string(&*read).unwrap();
    assert!(!text.contains("$ref") && !text.contains("$defs"), "{text}");
    let block = serde_json::to_string(&read["properties"]["control_block"]).unwrap();
    assert!(
        block.contains("integer") && block.contains("0[xX]"),
        "{block}"
    );
    let from = serde_json::to_string(&read["properties"]["from"]).unwrap();
    for word in ["next", "oldest", "latest", "integer"] {
        assert!(from.contains(word), "{from}");
    }
}

/// The parsed object, then the same object with one member more
fn refuses_bogus<T: DeserializeOwned + std::fmt::Debug>(valid: Value, name: &str) {
    let Value::Object(valid) = valid else {
        panic!("{valid} is not an object")
    };
    if let Err(failure) = arguments::<T>(valid.clone()) {
        panic!("{name}: {failure:?}");
    }
    let mut extra = valid;
    extra.insert("bogus".to_owned(), Value::from(1));
    let refused = arguments::<T>(extra);
    assert!(
        matches!(refused, Err(Failure::Argument { name: ref argument, .. }) if argument == "bogus"),
        "{name}: {refused:?}"
    );
}

#[test]
fn every_argument_struct_refuses_an_unknown_member_by_name() {
    let session = UNKNOWN_SESSION;
    let until = json!({"address": 0, "at_least": 1});
    refuses_bogus::<DetailArgs>(json!({}), "DetailArgs");
    refuses_bogus::<SessionArgs>(json!({"session_id": session}), "SessionArgs");
    refuses_bogus::<RunArgs>(json!({"session_id": session}), "RunArgs");
    refuses_bogus::<HaltArgs>(json!({"session_id": session}), "HaltArgs");
    refuses_bogus::<ResetArgs>(json!({"session_id": session}), "ResetArgs");
    refuses_bogus::<AttachArgs>(json!({"probe": "p"}), "AttachArgs");
    refuses_bogus::<RegisterArgs>(json!({"session_id": session, "name": "pc"}), "RegisterArgs");
    refuses_bogus::<ReadArgs>(
        json!({"session_id": session, "address": 0, "length": 4}),
        "ReadArgs",
    );
    refuses_bogus::<WriteArgs>(
        json!({"session_id": session, "address": 0, "data": "00"}),
        "WriteArgs",
    );
    refuses_bogus::<FlashArgs>(
        json!({"session_id": session, "path": "a.elf", "format": "elf"}),
        "FlashArgs",
    );
    refuses_bogus::<TargetListArgs>(json!({}), "TargetListArgs");
    refuses_bogus::<BreakpointArgs>(
        json!({"session_id": session, "address": 0}),
        "BreakpointArgs",
    );
    refuses_bogus::<WaitArgs>(json!({"session_id": session, "timeout_ms": 1}), "WaitArgs");
    let run_until = json!({"session_id": session, "address": 0, "until": until, "timeout_ms": 1});
    refuses_bogus::<RunUntilArgs>(run_until.clone(), "RunUntilArgs");
    refuses_bogus::<UntilArgs>(until, "UntilArgs");
    refuses_bogus::<SymbolsArgs>(json!({"elf": "a.elf"}), "SymbolsArgs");
    refuses_bogus::<EventsArgs>(json!({}), "EventsArgs");
    refuses_bogus::<rtt::RttReadArgs>(
        json!({"session_id": session, "timeout_ms": 1, "control_block": "0x24000000"}),
        "RttReadArgs",
    );

    let mut nested = run_until;
    nested["until"]["bogus"] = Value::from(1);
    let Value::Object(nested) = nested else {
        unreachable!()
    };
    let refused = arguments::<RunUntilArgs>(nested);
    assert!(
        matches!(refused, Err(Failure::Argument { ref name, .. }) if name == "until.bogus"),
        "{refused:?}"
    );
}

#[test]
fn the_file_tools_state_the_read_limits_from_the_constants() {
    const MIB: u64 = 1024 * 1024;

    for (tool, limit) in [
        ("opi_elf_symbols", crate::reads::MAX_ELF_FILE_BYTES),
        ("opi_debug_stop_reason", crate::reads::MAX_ELF_FILE_BYTES),
        ("opi_debug_stack_trace", crate::reads::MAX_ELF_FILE_BYTES),
        ("opi_debug_run_to", crate::reads::MAX_ELF_FILE_BYTES),
    ] {
        let spec = spec(tool).unwrap();
        let stated = format!("at most {} MiB", limit / MIB);
        assert!(
            spec.description.contains(&stated),
            "{tool}: {stated:?} not in {:?}",
            spec.description
        );
    }
    // An image goes up in pieces: the flash tools state no size limit
    for tool in ["opi_flash_program", "opi_flash_and_run"] {
        let spec = spec(tool).unwrap();
        assert!(
            !spec.description.contains("about 12 MiB")
                && !spec.description.contains("no larger than"),
            "{tool}: a size limit in {:?}",
            spec.description
        );
    }
}

#[path = "../../tests/common/stall.rs"]
pub(crate) mod stall;

/// opi-hub endpoint that accepts and never answers upgrade
pub(crate) fn stalled_hub() -> (Hub, std::net::TcpListener) {
    let (listener, url) = stall::stalled_url();
    (Hub::new(crate::tests::unconnected_at(&url)), listener)
}

/// Cancel-to-end bound, quarter of connect stall unraced read waits
const HEARD_BOUND: Duration = CONNECT_BOUND.checked_div(4).unwrap();

/// Read window of text run in finish case
const TEXT_WINDOW_MS: u64 = 500;

/// Outer limit on each cancelled wait, so missing race fails, not hangs
const HANG_GUARD: Duration = Duration::from_secs(5);

/// Wait output and cancel-to-end time, cancel after SLACK in same task
pub(crate) async fn cancelled_wait<T>(
    cancel: &CancellationToken,
    wait: impl Future<Output = T>,
) -> (T, Duration) {
    let canceller = async {
        tokio::time::sleep(SLACK).await;
        cancel.cancel();
        Instant::now()
    };
    let wait = tokio::time::timeout(HANG_GUARD, wait);
    let (output, cancel_at) = tokio::join!(wait, canceller);
    (
        output.expect("wait outlived its timeout"),
        cancel_at.elapsed(),
    )
}

/// Asserts cancel was heard well inside connect stall
pub(crate) fn assert_heard(heard: Duration) {
    assert!(heard < HEARD_BOUND, "{heard:?}");
}

#[tokio::test]
async fn a_cancel_ends_each_read_tool_in_its_first_hub_wait() {
    let session = json!(UNKNOWN_SESSION);
    let cases = [
        ("opi_hub_status", json!({})),
        ("opi_probe_list", json!({})),
        ("opi_session_list", json!({})),
        ("opi_target_list", json!({})),
        (
            "opi_register_read",
            json!({"session_id": session, "name": "pc"}),
        ),
        (
            "opi_memory_read",
            json!({"session_id": session, "address": "0x20000000", "length": 4}),
        ),
        ("opi_debug_stop_reason", json!({"session_id": session})),
        ("opi_events_read", json!({})),
    ];
    let folders = ReadFolders::resolve(&[]).unwrap();
    let allowed = Allowed::new(Vec::new());
    for (name, arguments) in cases {
        let (hub, _listener) = stalled_hub();
        let cancel = CancellationToken::new();
        let arguments = arguments.as_object().unwrap().clone();
        let progress = crate::progress::Progress::off();
        let called = call(
            &hub, &folders, &allowed, name, arguments, &cancel, &progress,
        );
        let (result, heard) = cancelled_wait(&cancel, called).await;
        let reply = serde_json::to_value(result.expect(name)).unwrap();
        assert_eq!(
            reply["content"][0]["text"],
            poll::cancelled().to_string(),
            "{name}: {reply}"
        );
        assert_heard(heard);
    }
}

#[tokio::test]
async fn a_cancel_ends_the_pc_read_of_a_halted_status() {
    let (hub, _listener) = stalled_hub();
    let status = session_on("probe", None, Value::Null);
    let cancel = CancellationToken::new();
    let info = stop::status_info(&hub, status.session_id, &status, None, &cancel);
    let (info, heard) = cancelled_wait(&cancel, info).await;
    assert!(matches!(info, Ok(None)), "{info:?}");
    assert_heard(heard);
}

#[tokio::test]
async fn a_cancel_reaches_the_pc_read_of_a_text_run_finish() {
    let (hub, _listener) = stalled_hub();
    let status = session_on("probe", None, Value::Null);
    let session_id = status.session_id;
    let cancel = CancellationToken::new();
    let window = Duration::from_millis(TEXT_WINDOW_MS);
    let call = run_to_text::RunToText::new(
        &hub,
        Poll::new(window, &cancel),
        session_id,
        0,
        None,
        TEXT_WINDOW_MS,
        &cancel,
    );
    let reader = hub.rtt_reader(session_id, 0);
    let end = Instant::now() + window;
    let reader::Opened::Held(reading) = reader::open(&reader, end, end, None, &cancel).await else {
        panic!("no reading opened on a reader with no block");
    };
    let search = run_to_text::Search::new("needle".to_owned(), rtt::DEFAULT_READ_BYTES);
    let stopped = Ok(run_to_text::End::Stopped(status));
    let finish = Box::pin(call.finish(&reader, reading, &search, stopped, true));
    let (answer, heard) = cancelled_wait(&cancel, finish).await;
    assert_eq!(answer.expect("finish failed"), poll::cancelled());
    assert_heard(heard);
}

#[test]
fn read_only_mode_lists_the_read_tools_and_refuses_the_others_by_name() {
    let listed: Vec<String> = read_only_list()
        .iter()
        .map(|tool| tool.name.to_string())
        .collect();
    let reads: Vec<&str> = SPECS
        .iter()
        .filter(|spec| !hidden(spec))
        .map(|spec| spec.name)
        .collect();
    assert_eq!(listed, reads);
    assert_eq!(listed.len(), 12);
    for spec in &SPECS {
        let refused = read_only_refusal(spec.name).is_some();
        let read = matches!(spec.effect, Effect::Read | Effect::Inspect);
        assert_eq!(refused, !read, "{}", spec.name);
    }
    for name in ["no_such_tool", "", "Memory_Write"] {
        assert!(read_only_refusal(name).is_none(), "{name}");
    }
}

/// Whether a call of the effect ending as given marks its session
async fn marked_after(effect: Effect, failure: Failure, sent: bool) -> bool {
    let hub = Hub::new(crate::tests::unconnected_at("wss://127.0.0.1:9"));
    let session: SessionId = serde_json::from_value(json!(UNKNOWN_SESSION)).unwrap();
    let cancel = CancellationToken::new();
    {
        let flash = Pick::new(&hub, effect, "opi_flash_program", &cancel);
        // A named session takes no hub call
        assert_eq!(flash.session(Some(session)).await.unwrap(), Some(session));
        flash.ended(&Err(failure), sent);
    }
    match hub.guard(session, "opi_debug_reset", true) {
        Ok(_) => false,
        Err(Failure::OutcomeUncertain(tool)) => {
            assert_eq!(tool, "opi_flash_program");
            true
        }
        Err(other) => panic!("not a mark refusal: {other:?}"),
    }
}

#[tokio::test]
async fn only_an_uncertain_end_of_a_sent_change_marks_its_session() {
    assert!(
        !marked_after(Effect::Destroy, Failure::Lost, false).await,
        "nothing sent"
    );
    assert!(
        marked_after(Effect::Destroy, Failure::Lost, true).await,
        "sent, lost"
    );
    let certain = Failure::argument("image", "no such file");
    assert!(
        !marked_after(Effect::Destroy, certain, true).await,
        "sent, certain failure"
    );
    assert!(
        !marked_after(Effect::Control, Failure::Lost, true).await,
        "control call, lost"
    );
}

#[tokio::test]
async fn a_change_whose_connect_fails_is_not_sent() {
    let hub = Hub::new(crate::tests::unconnected_at("wss://127.0.0.1:9"));
    let cancel = CancellationToken::new();
    let change = hub.send_change(&cancel, |client| async move {
        client.call::<HubStatus>(()).await
    });
    let (outcome, sent) = sent_in(change).await;
    assert!(outcome.is_err(), "{outcome:?}");
    assert!(!sent);
}

#[test]
fn the_flash_mark_goes_with_its_session() {
    let hub = Hub::new(crate::tests::unconnected_at("wss://127.0.0.1:9"));
    let session: SessionId = serde_json::from_value(json!(UNKNOWN_SESSION)).unwrap();
    hub.hold(session);
    hub.flashed(session);
    assert!(hub.reflashed(session));
    hub.forget(session);
    assert!(!hub.reflashed(session));
}

#[test]
fn the_mark_goes_with_its_session() {
    let hub = Hub::new(crate::tests::unconnected_at("wss://127.0.0.1:9"));
    let session: SessionId = serde_json::from_value(json!(UNKNOWN_SESSION)).unwrap();
    let marked = |hub: &Hub| hub.guard(session, "opi_debug_reset", true).is_err();
    hub.hold(session);
    hub.mark_uncertain(session, "opi_flash_program");
    assert!(marked(&hub));
    hub.forget(session);
    assert!(!marked(&hub), "forget");

    hub.hold(session);
    hub.mark_uncertain(session, "opi_flash_program");
    let gone = Failure::Client(opi_client::ClientError::Hub {
        code: opi_protocol::ErrorCode::NoController,
        message: "no controller".to_owned(),
        data: None,
        raw_data: None,
    });
    let _ = hub.refused(gone, session);
    assert!(!marked(&hub), "refused");
}
