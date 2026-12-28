//! opi-hub replacement and connection drop, write never resent

mod common;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{
    ANSWER_BOUND, BP, FLASH, IMAGE_BYTES, LONG_WAIT_MS, Mcp, PROBE, RAM, READ_WAIT_MS, Relay,
    SCHEDULING, TARGET, TYPED_TOOLS, UNKNOWN, assert_form, client, commands, count, fixture,
    flash_on, hub, id, logging_hub, negotiated, no_sessions, publish, raw_image, recorded_stand_in,
    scripted_session, status, test_keys, unowned_session, until_logged, until_unheld, url,
    write_on,
};
use opi_client::{Client, Session};
use opi_protocol::{ErrorCode, ForceApproval, SessionId};
use serde_json::{Value, json};

/// Server finding hub through data directory
async fn discovering(data_dir: &Path) -> Mcp {
    let env = [("OPI_HUB_DATA_DIR", OsString::from(data_dir))];
    let mut mcp = Mcp::start(&[], &env);
    mcp.initialize().await;
    mcp
}

/// Server on relay with scripted probe session
async fn attached(relay: &Relay) -> (Mcp, SessionId) {
    let mut mcp = Mcp::at(&relay.url());
    mcp.initialize().await;
    let attached = mcp
        .ok(
            "opi_session_attach",
            json!({"probe": PROBE, "target": TARGET}),
        )
        .await;
    let session = serde_json::from_value(attached["status"]["session_id"].clone()).unwrap();
    (mcp, session)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_after_the_hub_is_replaced_is_not_resent_and_control_comes_back_only_when_asked() {
    let data = tempfile::tempdir().unwrap();
    let first = hub(&["success"]).await;
    publish(data.path(), &url(&first));
    let mut mcp = discovering(data.path()).await;
    let attached = mcp
        .ok(
            "opi_session_attach",
            json!({"probe": PROBE, "target": TARGET}),
        )
        .await;
    let old = attached["status"]["session_id"].clone();

    first.shutdown().await;
    let log = data.path().join("second.log");
    let second = logging_hub(&log).await;
    // Other client holds session on second hub
    let holder = client(&url(&second), "holder").await;
    let held = holder
        .attach(PROBE, Some(TARGET), None, false, None)
        .await
        .unwrap()
        .0
        .id();
    publish(data.path(), &url(&second));

    let result = mcp
        .call(
            "opi_memory_write",
            json!({"session_id": old, "address": RAM, "data": "a1b2c3d4"}),
        )
        .await;
    assert!(result.is_error(), "{}", result.0);
    // Second hub refuses session held before drop
    assert!(
        result.json()["note"]
            .as_str()
            .is_some_and(|note| note.contains("took control of this session")),
        "{}",
        result.0
    );
    assert_eq!(commands(&log, "write_memory"), 0);

    // Next call answered by second hub
    let list = mcp.ok("opi_session_list", json!({})).await;
    let sessions = list["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1, "{list}");
    assert_eq!(sessions[0]["session_id"], id(held), "{list}");

    // Write refused until agent acquires freed session
    let write = json!({"session_id": id(held), "address": RAM, "data": "a1b2c3d4"});
    let refused = mcp.call("opi_memory_write", write.clone()).await;
    assert!(refused.is_error(), "{}", refused.0);
    assert_eq!(
        refused.json()["code"],
        ErrorCode::NoController.code(),
        "{}",
        refused.0
    );
    assert_eq!(commands(&log, "write_memory"), 0);
    holder.close().await;
    until_unheld(&mut mcp, held).await;
    mcp.ok("opi_session_acquire", json!({"session_id": id(held)}))
        .await;
    let held_status = status(&mut mcp, held).await;
    assert_eq!(
        held_status["controller"]["client_id"], "opi-mcp",
        "{held_status}"
    );
    mcp.ok("opi_memory_write", write).await;
    assert_eq!(commands(&log, "write_memory"), 1);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_read_after_the_hub_is_replaced_answers_from_the_new_hub() {
    let data = tempfile::tempdir().unwrap();
    let first = hub(&["success"]).await;
    publish(data.path(), &url(&first));
    let mut mcp = discovering(data.path()).await;
    let list = mcp.ok("opi_session_list", json!({})).await;
    assert_eq!(list["sessions"], json!([]), "{list}");

    first.shutdown().await;
    let second = hub(&["success"]).await;
    let waiting = unowned_session(&url(&second)).await;
    publish(data.path(), &url(&second));

    let list = mcp.ok("opi_session_list", json!({})).await;
    let sessions = list["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1, "{list}");
    assert_eq!(sessions[0]["session_id"], id(waiting), "{list}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_the_drop_cuts_off_is_reported_lost_and_never_sent_again() {
    let data = tempfile::tempdir().unwrap();
    let log = data.path().join("worker.log");
    // Drop during write, worker takes 3 s per write
    let hub = hub(&["slow-write", "--command-log", log.to_str().unwrap()]).await;
    let relay = Relay::to(&hub).await;
    let (mut mcp, session) = attached(&relay).await;

    let write = mcp
        .send_call(
            "opi_memory_write",
            json!({"session_id": id(session), "address": RAM, "data": "a1b2c3d4"}),
        )
        .await;
    until_logged(&log, "write_memory", 1).await;
    relay.cut();
    let result = mcp.call_answer(write, "opi_memory_write").await;
    assert!(result.is_error(), "{}", result.0);
    let failure = result.json();
    assert!(failure.get("code").is_none(), "no Hub answered: {failure}");
    assert!(
        failure["message"]
            .as_str()
            .is_some_and(|message| message.contains("was not sent again")),
        "{failure}"
    );

    // Reconnect on next call, opi-hub ran write once
    until_unheld(&mut mcp, session).await;
    assert_eq!(commands(&log, "write_memory"), 1);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_the_drop_cuts_off_is_sent_once_more_and_answered() {
    let data = tempfile::tempdir().unwrap();
    let log = data.path().join("worker.log");
    // Drop during read, worker takes 250 ms per command
    let hub = hub(&["delayed", "--command-log", log.to_str().unwrap()]).await;
    let relay = Relay::to(&hub).await;
    let (mut mcp, session) = attached(&relay).await;

    let read = mcp
        .send_call(
            "opi_memory_read",
            json!({"session_id": id(session), "address": RAM, "length": 4}),
        )
        .await;
    until_logged(&log, "read_memory", 1).await;
    relay.cut();
    // Resent read answered with data, or in flight while first still runs
    let result = mcp.call_answer(read, "opi_memory_read").await;
    let answer = result.json();
    if result.is_error() {
        assert!(answer["code"].is_i64(), "the Hub answered: {answer}");
    } else {
        assert_eq!(answer["address"], "0x20000000", "{answer}");
    }
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_taken_back_after_a_drop_is_refused_later_without_the_drop_note() {
    let hub = hub(&["success"]).await;
    let relay = Relay::to(&hub).await;
    let (mut mcp, session) = attached(&relay).await;
    relay.cut();
    until_unheld(&mut mcp, session).await;

    mcp.ok("opi_session_acquire", json!({"session_id": id(session)}))
        .await;
    let taken = status(&mut mcp, session).await;
    assert_eq!(taken["controller"]["client_id"], "opi-mcp", "{taken}");

    // Other client seizes session with plain opi-hub refusal
    let other = client(&url(&hub), "seizer").await;
    other
        .session(session)
        .force_control(ForceApproval::Interactive, "a test takes over")
        .await
        .unwrap();
    let refused = mcp
        .call(
            "opi_memory_write",
            json!({"session_id": id(session), "address": RAM, "data": "a1b2c3d4"}),
        )
        .await;
    assert!(refused.is_error(), "{}", refused.0);
    let failure = refused.json();
    assert!(failure["code"].is_i64(), "{failure}");
    // No drop note, the next-call-picks-again note may come
    let drop_note = |note: &str| note.contains("took control of this session");
    assert!(
        !failure["note"].as_str().is_some_and(drop_note),
        "{failure}"
    );
    other.close().await;
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_detached_before_a_drop_is_refused_later_without_the_drop_note() {
    let hub = hub(&["success"]).await;
    let relay = Relay::to(&hub).await;
    let (mut mcp, session) = attached(&relay).await;
    mcp.ok("opi_session_detach", json!({"session_id": id(session)}))
        .await;
    relay.cut();

    // Resent read refused, session not held at drop, plain refusal
    let refused = mcp
        .call(
            "opi_memory_read",
            json!({"session_id": id(session), "address": RAM, "length": 4}),
        )
        .await;
    assert!(refused.is_error(), "{}", refused.0);
    let failure = refused.json();
    assert!(failure["code"].is_i64(), "{failure}");
    assert!(failure.get("note").is_none(), "{failure}");
    assert!(mcp.close().await.success());
}

/// More than the 1 s opi-hub start margin of the server
const PAST_MARGIN: Duration = Duration::from_secs(2);

/// opi-hub event sequence from a direct snapshot
async fn hub_seq(direct: &Client) -> u64 {
    direct.subscribe().await.unwrap().0.event_seq
}

/// Make session events on the hub with writes
async fn writes(session: &Session<'_>, count: usize) {
    for _ in 0..count {
        session.write_memory(RAM, vec![0; 4], None).await.unwrap();
    }
}

/// Make events and read up to the last
async fn caught_up(
    mcp: &mut Mcp,
    direct: &Client,
    session: &Session<'_>,
    events: &mut Vec<Value>,
) -> u64 {
    writes(session, 2).await;
    let seq = hub_seq(direct).await;
    let (read, lost) = mcp
        .events_until(|event| event["params"]["event_seq"] == seq)
        .await;
    assert_eq!(lost, 0, "{read:?}");
    events.extend(read);
    seq
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn events_missed_while_the_connection_was_down_are_counted_on_reconnect() {
    let hub = hub(&["success"]).await;
    let relay = Relay::to(&hub).await;
    let mut mcp = Mcp::at(&relay.url());
    mcp.initialize().await;
    let first = mcp.ok("opi_events_read", json!({})).await;
    // The status reply of the connect came before this
    let connected = Instant::now();
    assert_eq!(first["lost"], 0, "{first}");

    let direct = client(&url(&hub), "direct").await;
    let session = scripted_session(&direct).await;
    let mut events = Vec::new();
    let before = caught_up(&mut mcp, &direct, &session, &mut events).await;

    relay.cut();
    writes(&session, 3).await;
    let after = hub_seq(&direct).await;
    assert!(after > before, "{before} {after}");
    // Reconnect past the start margin
    tokio::time::sleep(PAST_MARGIN.saturating_sub(connected.elapsed())).await;

    // The reconnect read counts the gap
    let (_, lost) = mcp.events_until(|_| false).await;
    assert_eq!(relay.accepted(), 2);
    assert_eq!(lost, after - before);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reconnect_to_a_hub_started_later_says_the_loss_is_unknown() {
    let data = tempfile::tempdir().unwrap();
    let first = hub(&["success"]).await;
    let first_up = Instant::now();
    publish(data.path(), &url(&first));
    let mut mcp = discovering(data.path()).await;
    mcp.ok("opi_events_read", json!({})).await;

    let direct = client(&url(&first), "direct").await;
    let session = scripted_session(&direct).await;
    let mut events = Vec::new();
    caught_up(&mut mcp, &direct, &session, &mut events).await;
    session.detach().await.unwrap();
    let first_end = hub_seq(&direct).await;
    direct.close().await;
    first.shutdown().await;

    // Second hub started more than the margin after the first
    tokio::time::sleep(PAST_MARGIN.saturating_sub(first_up.elapsed())).await;
    let second = hub(&["success"]).await;
    let second_client = client(&url(&second), "driver").await;
    let driven = scripted_session(&second_client).await;
    let start = Instant::now();
    while hub_seq(&second_client).await <= first_end {
        assert!(
            start.elapsed() < ANSWER_BOUND,
            "second Hub below {first_end}"
        );
        writes(&driven, 1).await;
    }
    let second_seq = hub_seq(&second_client).await;
    publish(data.path(), &url(&second));

    let read = mcp.ok("opi_events_read", json!({})).await;
    assert_eq!(read["lost_unknown"], true, "{read}");
    events.extend(read["events"].as_array().unwrap().iter().cloned());
    // Unknown by start time alone
    for event in &events {
        let seq = event["params"]["event_seq"].as_u64();
        assert!(
            seq.is_none_or(|seq| seq < second_seq),
            "{event} {second_seq}"
        );
    }
    assert!(mcp.close().await.success());
}

/// One warning per connection without budgets, again on reconnect
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_connection_to_a_hub_without_budgets_warns_once() {
    let url = old_shape_hub().await;
    let mut mcp = Mcp::capturing(&url);
    mcp.initialize().await;
    mcp.ok("opi_hub_status", json!({})).await;
    // First connection closed after its status, this call reconnects
    mcp.ok("opi_hub_status", json!({})).await;
    let warning = |line: &String| line.starts_with("opi-mcp: warning:");
    let lines = mcp
        .stderr_until(|lines| lines.iter().filter(|line| warning(line)).count() >= 2)
        .await;
    assert_eq!(
        lines.iter().filter(|line| warning(line)).count(),
        2,
        "{lines:?}"
    );
}

/// Two-connection old-shape opi-hub, first closed after its second status
async fn old_shape_hub() -> String {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let (stand_in, url) = recorded_stand_in().await;
    let stand_in = Arc::new(stand_in);
    tokio::spawn(async move {
        for connection in 0..2 {
            let mut socket = stand_in.accept().await.unwrap();
            // The key folder lives while a connection does
            let stand_in = Arc::clone(&stand_in);
            tokio::spawn(async move {
                let _stand_in = stand_in;
                let mut statuses = 0;
                while let Some(Ok(message)) = socket.next().await {
                    let Message::Text(text) = message else {
                        continue;
                    };
                    let request: Value = serde_json::from_str(text.as_str()).unwrap();
                    let method = request["method"].as_str().unwrap_or_default();
                    let mut reply = match method {
                        "hub.negotiate" => json!({"result": negotiated()}),
                        "hub.status" => json!({"result": fixture("res_hub_status")["result"]}),
                        "session.subscribe" => json!({"result": no_sessions()}),
                        _ => json!({"error": {"code": -32601, "message": "method not found"}}),
                    };
                    reply["jsonrpc"] = json!("2.0");
                    reply["id"] = request["id"].clone();
                    if socket.send(Message::text(reply.to_string())).await.is_err() {
                        return;
                    }
                    // Second status comes from the tool call
                    if method == "hub.status" {
                        statuses += 1;
                    }
                    if connection == 0 && statuses == 2 {
                        let _ = socket.close(None).await;
                        return;
                    }
                }
            });
        }
    });
    url
}

/// `hub.stopping` params of the stopping stub
fn stop_params() -> Value {
    json!({"stop": {"forced": false,
                    "caller": {"kind": "connection", "connection_id": 3, "client_id": "cli"},
                    "authority": "operator"},
           "sessions": [UNKNOWN]})
}

/// Client error text of the stub stop
const STOPPED: &str = "opi-hub stopped: forced=false by connection 3 (cli) authority=operator";

/// Reply of the stopping stub to a request it answers
fn stub_reply(method: &str, nth: usize, answers: &[(&str, Value)], negotiate: &Value) -> Value {
    let named = || answers.iter().filter(|(name, _)| *name == method);
    let answer = named().nth(nth - 1).or_else(|| named().next_back());
    match method {
        _ if answer.is_some_and(|(_, answer)| answer.get("error").is_some()) => {
            answer.unwrap().1.clone()
        }
        _ if answer.is_some() => json!({"result": answer.unwrap().1}),
        "hub.negotiate" => json!({"result": negotiate}),
        "session.subscribe" => json!({"result": no_sessions()}),
        "rtt.subscribe" => json!({"result": {"channel": 0, "channels": [], "epoch": 1}}),
        "rtt.read" => json!({"result": {"text": "tick 0\n", "next": 7,
            "lost": 0, "epoch": 1, "stopped": "idle", "attached": true}}),
        // An image goes up before flash.program; the length is the next offset only
        "upload.create" | "upload.discard" => json!({"result": {"upload_id": 7}}),
        "upload.append" => json!({"result": {"length": 4}}),
        _ => json!({"error": {"code": -32012, "message": "answered",
            "data": {"code": "invalid_state"}}}),
    }
}

/// Stub hub that stops at request `cut_at` of `cut`: sends the stop
/// notice, then closes as a stopping hub does (1001)
///
/// Every other request is answered, `cut` again too: a resend answers
/// `gone`: after the stop each connection is dropped after TLS, before
/// the upgrade (no hub runs)
/// `plain`: that request closes with no notice (a drop)
/// `answers`: results for methods the stub has no answer of its own for,
/// one named again answers in turn, its last from then on
/// `notices`: notices sent in one burst just before the stop notice
struct StoppingHub {
    url: String,
    methods: Arc<Mutex<Vec<String>>>,
    connections: Arc<AtomicUsize>,
    /// Every accept outcome, failed TLS handshakes included
    attempts: Arc<AtomicUsize>,
    /// Run folder holding the key the server dials with
    run_dir: PathBuf,
}

impl StoppingHub {
    async fn start(cut: &'static str, cut_at: usize, gone: bool) -> Self {
        Self::start_with(cut, cut_at, gone, None, Vec::new(), 0).await
    }

    async fn start_with(
        cut: &'static str,
        cut_at: usize,
        gone: bool,
        plain: Option<(&'static str, usize)>,
        answers: Vec<(&'static str, Value)>,
        notices: usize,
    ) -> Self {
        use futures_util::{SinkExt, StreamExt};
        use opi_protocol::{HubBounds, HubNegotiateResult, RPC_API_VERSION};
        use tokio_tungstenite::tungstenite::Message;
        use tokio_tungstenite::tungstenite::protocol::CloseFrame;
        use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

        let negotiate = serde_json::to_value(
            HubNegotiateResult::for_client(RPC_API_VERSION)
                .with_budgets(&HubBounds::FROZEN.budgets()),
        )
        .unwrap();
        let (stand_in, url) = recorded_stand_in().await;
        let run_dir = stand_in.at.key_file.parent().unwrap().to_owned();
        let methods = Arc::new(Mutex::new(Vec::<String>::new()));
        let connections = Arc::new(AtomicUsize::new(0));
        let attempts = Arc::new(AtomicUsize::new(0));
        let stopped = Arc::new(AtomicBool::new(false));
        let answers = Arc::new(answers);
        let (seen, opened, tried) = (
            Arc::clone(&methods),
            Arc::clone(&connections),
            Arc::clone(&attempts),
        );
        tokio::spawn(async move {
            loop {
                let accepted = stand_in.accept_tls().await;
                tried.fetch_add(1, Ordering::SeqCst);
                let Ok(stream) = accepted else {
                    continue;
                };
                if gone && stopped.load(Ordering::SeqCst) {
                    // No hub: the connect fails before the upgrade
                    drop(stream);
                    continue;
                }
                opened.fetch_add(1, Ordering::SeqCst);
                let (seen, stopped, negotiate, answers) = (
                    Arc::clone(&seen),
                    Arc::clone(&stopped),
                    negotiate.clone(),
                    Arc::clone(&answers),
                );
                tokio::spawn(async move {
                    let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
                        return;
                    };
                    while let Some(Ok(message)) = socket.next().await {
                        let Message::Text(text) = message else {
                            continue;
                        };
                        let request: Value = serde_json::from_str(text.as_str()).unwrap();
                        let method = request["method"].as_str().unwrap_or_default().to_owned();
                        let nth = {
                            let mut seen = seen.lock().unwrap();
                            seen.push(method.clone());
                            count(&seen, &method)
                        };
                        if plain == Some((method.as_str(), nth)) {
                            socket.close(None).await.ok();
                            while let Some(Ok(_)) = socket.next().await {}
                            return;
                        }
                        if method == cut && nth == cut_at {
                            // One write with the stop notice, the client routes all at once
                            for n in 0..notices {
                                let notice = json!({"jsonrpc": "2.0", "method": "stub.notice",
                                    "params": {"n": n}});
                                socket.feed(Message::text(notice.to_string())).await.ok();
                            }
                            let notice = json!({"jsonrpc": "2.0", "method": "hub.stopping",
                                "params": stop_params()});
                            socket.send(Message::text(notice.to_string())).await.ok();
                            stopped.store(true, Ordering::SeqCst);
                            let frame = CloseFrame {
                                code: CloseCode::Away,
                                reason: "hub stopping".into(),
                            };
                            socket.close(Some(frame)).await.ok();
                            while let Some(Ok(_)) = socket.next().await {}
                            return;
                        }
                        let mut reply = stub_reply(&method, nth, &answers, &negotiate);
                        reply["jsonrpc"] = json!("2.0");
                        reply["id"] = request["id"].clone();
                        if socket.send(Message::text(reply.to_string())).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        Self {
            url,
            methods,
            connections,
            attempts,
            run_dir,
        }
    }

    /// Requests of a method so far
    fn sent(&self, method: &str) -> usize {
        count(&self.methods.lock().unwrap(), method)
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    fn attempts(&self) -> usize {
        self.attempts.load(Ordering::SeqCst)
    }

    /// Overwrite the dialled key with one no listener holds
    fn swap_key(&self) {
        std::fs::copy(
            test_keys().join(opi_protocol::ACCESS_KEY_FILE),
            self.run_dir.join(opi_protocol::ACCESS_KEY_FILE),
        )
        .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_cut_by_a_hub_stop_fails_with_the_cause_once_and_the_notice_is_an_event() {
    let hub = StoppingHub::start("debug.read_memory", 1, false).await;
    let mut mcp = Mcp::at(&hub.url);
    mcp.initialize().await;
    let result = mcp
        .call(
            "opi_memory_read",
            json!({"session_id": UNKNOWN, "address": RAM, "length": 4}),
        )
        .await;
    assert!(result.is_error(), "{}", result.0);
    assert_eq!(
        result.json(),
        json!({"message": STOPPED, "reason": null, "action": "retry_later",
            "target_state_uncertain": false, "origin": null,
            "next_step": "call the same tool again in a moment"}),
        "{}",
        result.0
    );
    assert_eq!(hub.sent("debug.read_memory"), 1, "the read was sent again");
    assert_eq!(hub.connections(), 1);

    // Next call reconnects and reads the notice as an event
    let events = mcp.ok("opi_events_read", json!({})).await;
    assert_eq!(hub.connections(), 2);
    assert_eq!(
        events["events"],
        json!([{"method": "hub.stopping", "params": stop_params()}]),
        "{events}"
    );
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_cut_by_a_hub_stop_fails_lost_with_the_cause_and_the_next_call_finds_no_hub() {
    let hub = StoppingHub::start_with(
        "debug.write_memory",
        1,
        true,
        None,
        vec![("session.status", stub_status("halted"))],
        0,
    )
    .await;
    let mut mcp = Mcp::at(&hub.url);
    mcp.initialize().await;
    let result = mcp
        .call(
            "opi_memory_write",
            json!({"session_id": UNKNOWN, "address": RAM, "data": "a1b2c3d4"}),
        )
        .await;
    assert!(result.is_error(), "{}", result.0);
    let failure = result.json();
    let message = failure["message"].as_str().unwrap();
    assert!(message.starts_with(&format!("{STOPPED}; ")), "{failure}");
    assert!(message.contains("was not sent again"), "{failure}");
    assert!(failure.get("code").is_none(), "no Hub answered: {failure}");
    assert_eq!(hub.sent("debug.write_memory"), 1);

    // No hub runs now: the next call tries to connect and says so
    let result = mcp
        .call(
            "opi_memory_read",
            json!({"session_id": UNKNOWN, "address": RAM, "length": 4}),
        )
        .await;
    assert!(result.is_error(), "{}", result.0);
    let failure = result.json();
    assert!(
        failure["message"]
            .as_str()
            .is_some_and(|message| message.starts_with("cannot connect to opi-hub at ")),
        "{failure}"
    );
    assert_eq!(hub.sent("debug.read_memory"), 0);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_rtt_read_cut_by_a_hub_stop_fails_with_the_cause_once_and_the_next_one_connects_again() {
    // First read answers, the second is cut
    let hub = StoppingHub::start("rtt.read", 2, false).await;
    let mut mcp = Mcp::at(&hub.url);
    mcp.initialize().await;
    let arguments = json!({"session_id": UNKNOWN, "timeout_ms": 1000, "idle_ms": 300});
    let first = mcp.ok("opi_rtt_read", arguments.clone()).await;
    assert_eq!(first["text"], "tick 0\n", "{first}");
    let before = hub.connections();

    let result = mcp.call("opi_rtt_read", arguments.clone()).await;
    assert!(result.is_error(), "{}", result.0);
    assert_eq!(
        result.json(),
        json!({"message": STOPPED, "reason": null, "action": "retry_later",
            "target_state_uncertain": false, "origin": null,
            "next_step": "call the same tool again in a moment"}),
        "{}",
        result.0
    );
    assert_eq!(hub.sent("rtt.read"), 2, "the read was sent again");
    assert_eq!(hub.connections(), before, "a resend connected again");

    // The next read connects again and subscribes on the new connection
    let subscribes = hub.sent("rtt.subscribe");
    let next = mcp.ok("opi_rtt_read", arguments).await;
    assert_eq!(next["text"], "tick 0\n", "{next}");
    assert_eq!(hub.connections(), before + 1);
    assert_eq!(hub.sent("rtt.subscribe"), subscribes + 1);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_rtt_read_whose_hub_stops_after_text_answers_the_text_with_the_cause() {
    // The first reply ended by its wait, so the call reads on into the stop
    let reply = json!({"text": "tick 0\n", "next": 7, "lost": 0, "epoch": 1,
        "stopped": "timeout", "attached": true});
    let answers = vec![("rtt.read", reply)];
    let hub = StoppingHub::start_with("rtt.read", 2, false, None, answers, 0).await;
    let mut mcp = Mcp::at(&hub.url);
    mcp.initialize().await;
    let arguments = json!({"session_id": UNKNOWN, "timeout_ms": 1000});
    let answer = mcp.ok("opi_rtt_read", arguments).await;
    assert_eq!(answer["text"], "tick 0\n", "{answer}");
    assert_eq!(answer["next"], 7, "{answer}");
    assert_eq!(answer["ended_by"], STOPPED, "{answer}");
    assert_eq!(hub.sent("rtt.read"), 2, "the read was sent again");
    assert!(mcp.close().await.success());
}

// The cursor moved past bytes that gave no text, so only the text can tell
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_rtt_read_whose_hub_stops_after_an_empty_reply_fails_with_the_cause() {
    let reply = json!({"text": "", "next": 7, "lost": 0, "epoch": 1,
        "stopped": "timeout", "attached": true});
    let answers = vec![("rtt.read", reply)];
    let hub = StoppingHub::start_with("rtt.read", 2, false, None, answers, 0).await;
    let mut mcp = Mcp::at(&hub.url);
    mcp.initialize().await;
    let arguments = json!({"session_id": UNKNOWN, "timeout_ms": 1000, "from": 0});
    let result = mcp.call("opi_rtt_read", arguments).await;
    assert!(result.is_error(), "{}", result.0);
    let failure = result.json();
    assert_eq!(failure["message"], STOPPED, "{failure}");
    assert_eq!(failure["action"], "retry_later", "{failure}");
    assert_eq!(hub.sent("rtt.read"), 2, "the read was sent again");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resent_read_that_meets_a_hub_stop_fails_with_the_cause_and_connects_again() {
    // First read meets a plain close, the resend meets the stop
    let hub = StoppingHub::start_with(
        "debug.read_memory",
        2,
        false,
        Some(("debug.read_memory", 1)),
        Vec::new(),
        0,
    )
    .await;
    let mut mcp = Mcp::at(&hub.url);
    mcp.initialize().await;
    let arguments = json!({"session_id": UNKNOWN, "address": RAM, "length": 4});
    let result = mcp.call("opi_memory_read", arguments.clone()).await;
    assert!(result.is_error(), "{}", result.0);
    assert_eq!(
        result.json(),
        json!({"message": STOPPED, "reason": null, "action": "retry_later",
            "target_state_uncertain": false, "origin": null,
            "next_step": "call the same tool again in a moment"}),
        "{}",
        result.0
    );
    assert_eq!(hub.sent("debug.read_memory"), 2);
    assert_eq!(hub.connections(), 2);

    // The stop marked the resend connection lost: next call connects
    let result = mcp.call("opi_memory_read", arguments).await;
    assert_eq!(hub.connections(), 3, "{}", result.0);
    assert_eq!(hub.sent("debug.read_memory"), 3);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hub_stop_during_the_read_after_the_flash_keeps_the_flash_and_its_own_next_step() {
    // Flash answers, the first RTT read after it meets the stop
    let flashed = json!({"operation_id": 1, "outcome": "verified", "affected_address": FLASH,
        "affected_region": "main", "bytes_written": IMAGE_BYTES, "warnings": []});
    let hub = StoppingHub::start_with(
        "rtt.read",
        1,
        false,
        None,
        vec![
            ("session.status", stub_status("halted")),
            ("flash.program", flashed),
        ],
        0,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let path = raw_image(dir.path());
    let mut mcp = Mcp::reading(&hub.url, &[dir.path()]);
    mcp.initialize().await;
    let flash = flash_on(json!(UNKNOWN), &path, None);
    let expected = mcp.ok("opi_flash_program", flash.clone()).await;

    let mut run = flash;
    run["timeout_ms"] = json!(READ_WAIT_MS);
    let result = mcp.call("opi_flash_and_run", run).await;
    assert!(result.is_error(), "{}", result.0);
    let error = result.json();
    assert_eq!(error["message"], STOPPED, "{error}");
    assert_eq!(error["action"], "retry_later", "{error}");
    assert_eq!(error["flash"], expected, "{error}");
    assert_eq!(
        error["next_step"], "the image was written: opi_session_attach, then opi_rtt_read",
        "{error}"
    );
    assert_eq!(hub.sent("rtt.read"), 1, "the read was sent again");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drop_while_the_image_goes_up_leaves_the_target_certain_and_the_next_flash_runs() {
    let flashed = json!({"operation_id": 1, "outcome": "verified", "affected_address": FLASH,
        "affected_region": "main", "bytes_written": IMAGE_BYTES, "warnings": []});
    // The first upload piece meets a plain close; no stop is ever sent
    let hub = StoppingHub::start_with(
        "",
        0,
        false,
        Some(("upload.append", 1)),
        vec![
            ("session.status", stub_status("halted")),
            ("flash.program", flashed),
        ],
        0,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let path = raw_image(dir.path());
    let mut mcp = Mcp::reading(&hub.url, &[dir.path()]);
    mcp.initialize().await;
    let flash = flash_on(json!(UNKNOWN), &path, None);
    let result = mcp.call("opi_flash_program", flash.clone()).await;
    assert!(result.is_error(), "{}", result.0);
    let failure = result.json();
    assert_eq!(failure["target_state_uncertain"], false, "{failure}");
    assert_eq!(hub.sent("upload.append"), 1);
    assert_eq!(hub.sent("flash.erase"), 0);
    assert_eq!(hub.sent("flash.program"), 0);

    // The session is not marked uncertain, so the next change is taken
    let next = mcp.call("opi_flash_program", flash).await;
    assert!(!next.is_error(), "{}", next.0);
    assert_eq!(hub.sent("flash.program"), 1);
    assert!(mcp.close().await.success());
}

/// Word one below the target, so run-until sets its breakpoint
const UNTIL_AT_LEAST: u64 = 5;

/// RAM block holding 4 little-endian, one below `UNTIL_AT_LEAST`
fn below_until() -> Value {
    json!({"address": RAM, "data": "BAAAAA==", "truncated": false})
}

/// Stub hub status of the session in the run state
fn stub_status(run_state: &str) -> Value {
    json!({"session_id": UNKNOWN, "run_state": run_state, "controller": null,
        "target": null, "target_epoch": 1, "stop_reason": null, "detached_reason": null})
}

/// Stub hub answer of a done command
fn ack() -> Value {
    json!({"ok": true, "operation_id": 1})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_until_stopped_after_its_breakpoint_fails_with_the_cause_and_sends_no_clear() {
    // Halted, word 4: breakpoint, run, a status poll meets the stop
    let status = stub_status("halted");
    let block = below_until();
    let ack = ack();
    let hub = StoppingHub::start_with(
        "session.status",
        2,
        false,
        None,
        vec![
            ("session.status", status),
            ("debug.read_memory", block),
            ("debug.set_breakpoint", ack.clone()),
            ("debug.run", ack.clone()),
            ("debug.clear_breakpoint", ack),
        ],
        0,
    )
    .await;
    let mut mcp = Mcp::at(&hub.url);
    mcp.initialize().await;
    let result = mcp
        .call(
            "opi_debug_run_until",
            json!({"session_id": UNKNOWN, "address": "0x08000100",
                "until": {"address": RAM, "at_least": UNTIL_AT_LEAST}, "timeout_ms": 5000}),
        )
        .await;
    assert!(result.is_error(), "{}", result.0);
    assert_eq!(
        result.json()["message"],
        format!("{STOPPED}; target state not known"),
        "{}",
        result.0
    );
    assert_eq!(hub.sent("debug.set_breakpoint"), 1);
    assert_eq!(hub.sent("debug.run"), 1);
    // Nothing sent after the stop: no clear, no second connection
    assert_eq!(hub.sent("debug.clear_breakpoint"), 0);
    assert_eq!(hub.connections(), 1);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_to_stopped_after_its_run_fails_with_the_cause_and_sends_no_clear() {
    // Halted: breakpoint, run, the first wait status meets the stop
    let status = stub_status("halted");
    let ack = ack();
    let hub = StoppingHub::start_with(
        "session.status",
        2,
        false,
        None,
        vec![
            ("session.status", status),
            ("debug.set_breakpoint", ack.clone()),
            ("debug.run", ack.clone()),
            ("debug.clear_breakpoint", ack),
        ],
        0,
    )
    .await;
    let mut mcp = Mcp::at(&hub.url);
    mcp.initialize().await;
    let result = mcp
        .call(
            "opi_debug_run_to",
            json!({"session_id": UNKNOWN, "address": "0x08000100", "timeout_ms": 5000}),
        )
        .await;
    assert!(result.is_error(), "{}", result.0);
    assert_eq!(
        result.json()["message"],
        format!("{STOPPED}; target state not known"),
        "{}",
        result.0
    );
    assert_eq!(hub.sent("debug.set_breakpoint"), 1);
    assert_eq!(hub.sent("debug.run"), 1);
    // Nothing sent after the stop: no clear, no second connection
    assert_eq!(hub.sent("debug.clear_breakpoint"), 0);
    assert_eq!(hub.connections(), 1);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_to_whose_end_clear_meets_a_hub_stop_fails_with_the_cause_and_clears_once() {
    // Running: halt, breakpoint, run, the wait times out, the end clear
    // meets the stop
    let running = stub_status("running");
    let mut halted = stub_status("halted");
    halted["stop_reason"] = json!("user_halt");
    let ack = ack();
    let hub = StoppingHub::start_with(
        "debug.clear_breakpoint",
        1,
        false,
        None,
        vec![
            ("session.status", running.clone()),
            ("session.status", halted),
            ("session.status", running),
            ("debug.halt", ack.clone()),
            ("debug.set_breakpoint", ack.clone()),
            ("debug.run", ack),
        ],
        0,
    )
    .await;
    let mut mcp = Mcp::at(&hub.url);
    mcp.initialize().await;
    let result = mcp
        .call(
            "opi_debug_run_to",
            json!({"session_id": UNKNOWN, "address": "0x08000100", "timeout_ms": 500}),
        )
        .await;
    assert!(result.is_error(), "{}", result.0);
    let error = result.json();
    let message = error["message"].as_str().unwrap();
    assert!(
        message.starts_with(&format!("{STOPPED}; the connection to opi-hub was lost")),
        "{error}"
    );
    assert_eq!(hub.sent("debug.clear_breakpoint"), 1);
    assert!(mcp.close().await.success());
}

/// Dial attempts of one connect that finds a program that is not the hub
const KEY_ATTEMPTS: usize = 2;

/// Stub hub that drops the connection at `plain`, with these answers
async fn dropping_hub(
    plain: (&'static str, usize),
    answers: Vec<(&'static str, Value)>,
) -> StoppingHub {
    StoppingHub::start_with("never.sent", 1, false, Some(plain), answers, 0).await
}

/// Server on the stub, connected once, with the dial attempts so far
async fn connected(hub: &StoppingHub) -> (Mcp, usize) {
    let mut mcp = Mcp::at(&hub.url);
    mcp.initialize().await;
    // Any call connects, the stub answers no opi_hub_status
    mcp.call("opi_hub_status", json!({})).await;
    assert_eq!(hub.connections(), 1);
    (mcp, hub.attempts())
}

/// Server on the stub, connected once, then the stub key swapped
async fn swapped(hub: &StoppingHub) -> (Mcp, usize) {
    let (mcp, _) = connected(hub).await;
    hub.swap_key();
    (mcp, hub.attempts())
}

/// Dial attempts after the call, once the stub has seen each one end
async fn attempts_after(hub: &StoppingHub, before: usize) -> usize {
    tokio::time::sleep(SCHEDULING).await;
    hub.attempts() - before
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_until_whose_reconnect_is_not_the_hub_sends_no_clear() {
    let ack = ack();
    let block = below_until();
    let hub = dropping_hub(
        ("session.status", 2),
        vec![
            ("session.status", stub_status("halted")),
            ("debug.read_memory", block),
            ("debug.set_breakpoint", ack.clone()),
            ("debug.run", ack.clone()),
            ("debug.clear_breakpoint", ack),
        ],
    )
    .await;
    let (mut mcp, before) = swapped(&hub).await;
    let result = mcp
        .call(
            "opi_debug_run_until",
            json!({"session_id": UNKNOWN, "address": "0x08000100",
                "until": {"address": RAM, "at_least": UNTIL_AT_LEAST}, "timeout_ms": LONG_WAIT_MS}),
        )
        .await;
    assert!(result.is_error(), "{}", result.0);
    assert_eq!(result.json()["action"], "fix_setup", "{}", result.0);
    assert_eq!(hub.sent("debug.run"), 1);
    assert_eq!(hub.sent("debug.clear_breakpoint"), 0);
    // One connect for the resent poll, none for a clear
    assert_eq!(attempts_after(&hub, before).await, KEY_ATTEMPTS);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_to_whose_reconnect_is_not_the_hub_sends_no_clear() {
    let ack = ack();
    let hub = dropping_hub(
        ("session.status", 2),
        vec![
            ("session.status", stub_status("halted")),
            ("debug.set_breakpoint", ack.clone()),
            ("debug.run", ack.clone()),
            ("debug.clear_breakpoint", ack),
        ],
    )
    .await;
    let (mut mcp, before) = swapped(&hub).await;
    let result = mcp
        .call(
            "opi_debug_run_to",
            json!({"session_id": UNKNOWN, "address": "0x08000100", "timeout_ms": LONG_WAIT_MS}),
        )
        .await;
    assert!(result.is_error(), "{}", result.0);
    assert_eq!(result.json()["action"], "fix_setup", "{}", result.0);
    assert_eq!(hub.sent("debug.run"), 1);
    assert_eq!(hub.sent("debug.clear_breakpoint"), 0);
    // One connect for the resent wait status, none for a clear
    assert_eq!(attempts_after(&hub, before).await, KEY_ATTEMPTS);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_to_whose_end_clear_is_dropped_says_lost_not_may_remain_and_connects_no_more() {
    let ack = ack();
    let hub = dropping_hub(
        ("debug.clear_breakpoint", 1),
        vec![
            ("session.status", stub_status("halted")),
            ("debug.set_breakpoint", ack.clone()),
            ("debug.run", ack),
        ],
    )
    .await;
    let (mut mcp, before) = connected(&hub).await;
    let result = mcp
        .call(
            "opi_debug_run_to",
            json!({"session_id": UNKNOWN, "address": "0x08000100", "timeout_ms": LONG_WAIT_MS}),
        )
        .await;
    assert!(result.is_error(), "{}", result.0);
    let message = result.json()["message"].as_str().unwrap().to_owned();
    assert!(!message.contains("may remain"), "{}", result.0);
    // A change the drop cuts off is not sent again, so no connect follows
    assert_eq!(hub.sent("debug.clear_breakpoint"), 1);
    assert_eq!(attempts_after(&hub, before).await, 0);
    assert!(mcp.close().await.success());
}

/// Stub hub answering `method` with a result that does not read
async fn unreadable_hub(method: &'static str) -> StoppingHub {
    // Never cut: no request is number 0
    StoppingHub::start_with(
        method,
        0,
        false,
        None,
        vec![
            (method, json!("unreadable")),
            ("session.status", stub_status("halted")),
        ],
        0,
    )
    .await
}

/// Failure names the unreadable method, its effect unknown
fn assert_unreadable(failure: &Value, method: &str) {
    let message = failure["message"].as_str().unwrap();
    let answered = format!("opi-hub answered {method} but its reply does not read");
    assert!(message.starts_with(&answered), "{failure}");
    assert_eq!(failure["action"], "check_target", "{failure}");
    assert_eq!(failure["target_state_uncertain"], true, "{failure}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_whose_result_does_not_read_is_named_not_sent_again_and_keeps_the_connection() {
    let hub = unreadable_hub("debug.write_memory").await;
    let mut mcp = Mcp::at(&hub.url);
    mcp.initialize().await;
    let result = mcp
        .call(
            "opi_memory_write",
            json!({"session_id": UNKNOWN, "address": RAM, "data": "a1b2c3d4"}),
        )
        .await;
    assert!(result.is_error(), "{}", result.0);
    assert_unreadable(&result.json(), "debug.write_memory");
    assert_eq!(hub.sent("debug.write_memory"), 1);

    // Not marked lost: the next call goes on the same connection
    let read = mcp
        .call(
            "opi_memory_read",
            json!({"session_id": UNKNOWN, "address": RAM, "length": 4}),
        )
        .await;
    assert_eq!(hub.sent("debug.read_memory"), 1, "{}", read.0);
    assert_eq!(hub.connections(), 1);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_whose_result_does_not_read_is_named_and_not_sent_again() {
    let hub = unreadable_hub("debug.read_memory").await;
    let mut mcp = Mcp::at(&hub.url);
    mcp.initialize().await;
    let result = mcp
        .call(
            "opi_memory_read",
            json!({"session_id": UNKNOWN, "address": RAM, "length": 4}),
        )
        .await;
    assert!(result.is_error(), "{}", result.0);
    assert_unreadable(&result.json(), "debug.read_memory");
    assert_eq!(hub.sent("debug.read_memory"), 1, "the read was sent again");
    assert_eq!(hub.connections(), 1);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_rtt_read_whose_result_does_not_read_is_not_sent_again_and_keeps_its_reader() {
    let hub = unreadable_hub("rtt.read").await;
    let mut mcp = Mcp::at(&hub.url);
    mcp.initialize().await;
    let arguments = json!({"session_id": UNKNOWN, "timeout_ms": 1000, "idle_ms": 300});
    let result = mcp.call("opi_rtt_read", arguments.clone()).await;
    assert!(result.is_error(), "{}", result.0);
    assert_unreadable(&result.json(), "rtt.read");
    assert_eq!(hub.sent("rtt.read"), 1, "the read was sent again");
    let before = hub.connections();

    // The reader stays subscribed on its connection
    let result = mcp.call("opi_rtt_read", arguments).await;
    assert_eq!(hub.sent("rtt.read"), 2, "{}", result.0);
    assert_eq!(hub.sent("rtt.subscribe"), 1);
    assert_eq!(hub.connections(), before);
    assert!(mcp.close().await.success());
}

/// Notices the stub sends before its stop, under the feed's 1,000
const NOTICES: usize = 999;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_notice_before_a_hub_stop_is_read_after_it_in_order() {
    let hub =
        StoppingHub::start_with("debug.read_memory", 1, false, None, Vec::new(), NOTICES).await;
    let mut mcp = Mcp::at(&hub.url);
    mcp.initialize().await;
    let result = mcp
        .call(
            "opi_memory_read",
            json!({"session_id": UNKNOWN, "address": RAM, "length": 4}),
        )
        .await;
    assert!(result.is_error(), "{}", result.0);
    assert_eq!(result.json()["message"], STOPPED, "{}", result.0);

    // The reconnect lets the old connection's events reach the feed first
    let feed = mcp.ok("opi_events_read", json!({})).await;
    let mut expected: Vec<Value> = (0..NOTICES)
        .map(|n| json!({"method": "stub.notice", "params": {"n": n}}))
        .collect();
    expected.push(json!({"method": "hub.stopping", "params": stop_params()}));
    let events = feed["events"].as_array().unwrap();
    assert_eq!(events.len(), expected.len(), "events read");
    assert_eq!(*events, expected);
    assert_eq!(feed["lost"], 0, "lost {}", feed["lost"]);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_on_an_identity_word_this_server_does_not_know_writes_and_shows_it() {
    // A warning word from a newer hub, probe.list unanswered
    let mut status = stub_status("halted");
    status["probe"] = json!({"selector": "stub-probe", "serial": null, "kind": "stlink"});
    status["target"] = json!({"probe_rs_target": TARGET, "transport": "swd",
        "provenance": "builtin", "identity_warning": "newer_warning"});
    let hub = StoppingHub::start_with(
        "none",
        1,
        false,
        None,
        vec![("session.status", status), ("debug.write_memory", ack())],
        0,
    )
    .await;
    let mut mcp = Mcp::at(&hub.url);
    mcp.initialize().await;

    let written = mcp
        .ok("opi_memory_write", write_on(json!(UNKNOWN), None))
        .await;
    assert_eq!(written["board"]["target"], TARGET, "{written}");
    assert_eq!(
        written["board"]["identity_warning"], "newer_warning",
        "{written}"
    );
    assert_eq!(hub.sent("debug.write_memory"), 1);
    assert_eq!(hub.sent("probe.list"), 0);
    assert!(mcp.close().await.success());
}

/// One success of a fixed-shape tool on the stub hub
struct Fixed {
    tool: &'static str,
    arguments: Value,
    /// Method the tool sends and the result of the stub hub
    answer: (&'static str, Value),
    /// The whole text block, byte for byte
    text: String,
}

fn fixed(tool: &'static str, arguments: Value, answer: (&'static str, Value), text: &str) -> Fixed {
    Fixed {
        tool,
        arguments,
        answer,
        text: text.to_owned(),
    }
}

/// Successes with members left out, null and all present, texts as they
/// were before the answers were typed
fn fixed_shapes(image: &Path) -> Vec<Fixed> {
    let mut cases = session_shapes();
    cases.extend(control_shapes());
    cases.extend(data_shapes(image));
    cases
}

/// Stub hub answer of a done command with its operation id
fn done(id: u64) -> Value {
    json!({"ok": true, "operation_id": id})
}

/// Arguments on the stub session
fn on(extra: &Value) -> Value {
    common::merged(json!({"session_id": UNKNOWN}), extra)
}

/// Lists, control, events and text
fn session_shapes() -> Vec<Fixed> {
    let targets = json!({"targets": [
        {"target": "A1", "family": "A", "provenance": "builtin"},
        {"target": "A2", "family": "A", "provenance": "newer_word"}]});
    let owner = |extra: Value| {
        common::merged(
            json!({"role": "controller", "connection_id": 5, "client_id": null}),
            &extra,
        )
    };
    let detached = |outcome: &str, extra: Value| {
        let result = json!({"ok": true, "operation_id": 9, "initial_state": "running",
            "resulting_state": "running", "outcome": outcome, "target_state_uncertain": false});
        common::merged(result, &extra)
    };
    vec![
        fixed(
            "opi_target_list",
            json!({"limit": 1}),
            ("target.search", targets.clone()),
            r#"{"next_offset":1,"offset":0,"targets":[{"family":"A","provenance":"builtin","target":"A1"}],"total":2}"#,
        ),
        fixed(
            "opi_target_list",
            json!({"offset": 1}),
            ("target.search", targets),
            r#"{"offset":1,"targets":[{"family":"A","provenance":"newer_word","target":"A2"}],"total":2}"#,
        ),
        fixed(
            "opi_session_acquire",
            on(&json!({})),
            ("session.acquire_control", owner(json!({}))),
            r#"{"client_id":null,"connection_id":5,"role":"controller"}"#,
        ),
        fixed(
            "opi_session_acquire",
            on(&json!({})),
            (
                "session.acquire_control",
                owner(json!({"client_id": "bench", "kind": "newer_kind"})),
            ),
            r#"{"client_id":"bench","connection_id":5,"kind":"newer_kind","role":"controller"}"#,
        ),
        fixed(
            "opi_session_detach",
            on(&json!({})),
            ("session.detach", detached("released_running", json!({}))),
            r#"{"initial_state":"running","ok":true,"operation_id":9,"outcome":"released_running","resulting_state":"running","target_state_uncertain":false}"#,
        ),
        fixed(
            "opi_session_detach",
            on(&json!({})),
            (
                "session.detach",
                detached("newer_outcome", json!({"reason": "newer_reason"})),
            ),
            r#"{"initial_state":"running","ok":true,"operation_id":9,"outcome":"newer_outcome","reason":"newer_reason","resulting_state":"running","target_state_uncertain":false}"#,
        ),
        fixed(
            "opi_events_read",
            json!({}),
            ("hub.status", Value::Null),
            r#"{"events":[],"lost":0,"lost_unknown":false}"#,
        ),
        fixed(
            "opi_rtt_read",
            on(&json!({"timeout_ms": 1000, "idle_ms": 300})),
            (
                "rtt.read",
                json!({"text": "tick 0\n", "next": 7, "lost": 2, "epoch": 1,
                    "stopped": "idle", "attached": true}),
            ),
            r#"{"attached":true,"epoch":1,"lost":2,"next":7,"stopped":"idle","text":"tick 0\n"}"#,
        ),
        fixed(
            "opi_semihosting_read",
            on(&json!({"timeout_ms": 1000, "idle_ms": 300})),
            (
                "semihosting.read",
                json!({"text": "hi\n", "stream": "stdout", "next": 3, "lost": 2,
                    "unsupported": 1, "exit": {"success": false, "reason": 131_107,
                    "exit_status": 1}, "stopped": "idle"}),
            ),
            r#"{"exit":{"exit_status":1,"reason":131107,"success":false},"lost":2,"next":3,"stopped":"idle","stream":"stdout","text":"hi\n","unsupported":1}"#,
        ),
    ]
}

/// Run control
fn control_shapes() -> Vec<Fixed> {
    vec![
        fixed(
            "opi_debug_halt",
            on(&json!({})),
            ("debug.halt", done(11)),
            r#"{"ok":true,"operation_id":11}"#,
        ),
        fixed(
            "opi_debug_run",
            on(&json!({})),
            ("debug.run", done(12)),
            r#"{"ok":true,"operation_id":12}"#,
        ),
        fixed(
            "opi_debug_run",
            on(&json!({"step": true})),
            ("debug.step", done(13)),
            r#"{"ok":true,"operation_id":13}"#,
        ),
        fixed(
            "opi_breakpoint_set",
            on(&json!({"address": BP})),
            ("debug.set_breakpoint", done(14)),
            r#"{"ok":true,"operation_id":14}"#,
        ),
        fixed(
            "opi_breakpoint_clear",
            on(&json!({"address": BP})),
            ("debug.clear_breakpoint", done(15)),
            r#"{"ok":true,"operation_id":15}"#,
        ),
        fixed(
            "opi_debug_reset",
            on(&json!({})),
            ("debug.reset", done(16)),
            r#"{"board":{"probe":"stub-probe","target":"STM32F072RB"},"ok":true,"operation_id":16}"#,
        ),
        fixed(
            "opi_debug_reset",
            on(&json!({"halt": true})),
            ("debug.reset_halt", done(17)),
            r#"{"board":{"probe":"stub-probe","target":"STM32F072RB"},"ok":true,"operation_id":17}"#,
        ),
    ]
}

/// Registers, memory and flash
fn data_shapes(image: &Path) -> Vec<Fixed> {
    let flash = flash_on(json!(UNKNOWN), image, None);
    vec![
        fixed(
            "opi_register_read",
            on(&json!({"name": "pc"})),
            (
                "debug.read_register",
                json!({"name": "pc", "value": 0x0800_0274}),
            ),
            r#"{"available":true,"name":"pc","value":"0x08000274"}"#,
        ),
        fixed(
            "opi_register_read",
            on(&json!({"name": "d0"})),
            (
                "debug.read_register",
                json!({"name": "d0", "value": u64::MAX, "available": false}),
            ),
            r#"{"available":false,"name":"d0","value":"0xffffffffffffffff"}"#,
        ),
        fixed(
            "opi_debug_stack_trace",
            on(&json!({})),
            (
                "debug.stack_trace",
                json!({"frames": [
                    {"function": "main", "pc": 0x0800_0274, "inlined": false,
                        "location": {"file": "main.c", "line": 12}},
                    {"function": "Reset_Handler", "pc": 0x0800_0100, "inlined": false}],
                    "truncated": false}),
            ),
            r#"{"ended_on_error":false,"frames":[{"function":"main","inlined":false,"location":{"file":"main.c","line":12},"pc":"0x08000274"},{"function":"Reset_Handler","inlined":false,"pc":"0x08000100"}],"loaded":false,"truncated":false}"#,
        ),
        fixed(
            "opi_memory_read",
            on(&json!({"address": RAM, "length": 4, "width": 32})),
            (
                "debug.read_memory",
                json!({"address": RAM, "data": "AQIDBA==", "truncated": false}),
            ),
            r#"{"address":"0x20000000","data":"01020304","truncated":false,"words":["0x04030201"]}"#,
        ),
        fixed(
            "opi_memory_write",
            write_on(json!(UNKNOWN), None),
            ("debug.write_memory", done(18)),
            r#"{"board":{"probe":"stub-probe","target":"STM32F072RB"},"ok":true,"operation_id":18}"#,
        ),
        fixed(
            "opi_flash_program",
            flash.clone(),
            (
                "flash.program",
                json!({"operation_id": 19, "outcome": "programmed"}),
            ),
            r#"{"affected_address":null,"affected_region":null,"board":{"probe":"stub-probe","target":"STM32F072RB"},"operation_id":19,"outcome":"programmed"}"#,
        ),
        fixed(
            "opi_flash_verify",
            flash.clone(),
            (
                "flash.verify",
                json!({"operation_id": 21, "outcome": "verify_failed",
                    "affected_address": FLASH, "affected_region": "main"}),
            ),
            r#"{"affected_address":"0x08000000","affected_region":"main","board":{"probe":"stub-probe","target":"STM32F072RB"},"operation_id":21,"outcome":"verify_failed"}"#,
        ),
        fixed(
            "opi_flash_program",
            flash,
            (
                "flash.program",
                json!({"operation_id": 20, "outcome": "verified", "affected_address": FLASH,
                    "affected_region": "main", "bytes_written": IMAGE_BYTES,
                    "warnings": ["one", "two"]}),
            ),
            r#"{"affected_address":"0x08000000","affected_region":"main","board":{"probe":"stub-probe","target":"STM32F072RB"},"bytes_written":64,"operation_id":20,"outcome":"verified","warnings":["one","two"]}"#,
        ),
    ]
}

/// Answer of each success above, on its own stub hub
///
/// The probe has no serial, so the board has none
async fn fixed_answers() -> Vec<(Fixed, common::ToolResult)> {
    let dir = tempfile::tempdir().unwrap();
    let mut status = stub_status("halted");
    status["probe"] = json!({"selector": "stub-probe", "serial": null, "kind": "stlink"});
    status["target"] =
        json!({"probe_rs_target": TARGET, "transport": "swd", "provenance": "builtin"});
    let mut answers = Vec::new();
    for case in fixed_shapes(&raw_image(dir.path())) {
        let served = vec![("session.status", status.clone()), case.answer.clone()];
        let hub = StoppingHub::start_with("none", 1, false, None, served, 0).await;
        let mut mcp = Mcp::reading(&hub.url, &[dir.path()]);
        mcp.initialize().await;
        let result = mcp.call(case.tool, case.arguments.clone()).await;
        assert!(!result.is_error(), "{}: {}", case.tool, result.0);
        assert!(mcp.close().await.success());
        answers.push((case, result));
    }
    let tools: std::collections::BTreeSet<&str> =
        answers.iter().map(|(case, _)| case.tool).collect();
    assert_eq!(tools, TYPED_TOOLS.into());
    answers
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_fixed_shape_text_is_byte_for_byte_what_it_was() {
    for (case, result) in fixed_answers().await {
        assert_eq!(result.text(), case.text, "{}", case.tool);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_fixed_shape_fits_its_schema_with_members_left_out_null_and_present() {
    for (case, result) in fixed_answers().await {
        assert_form(case.tool, &result);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_board_of_a_session_with_no_probe_and_no_target_is_empty_and_typed() {
    let answers = vec![
        ("session.status", stub_status("halted")),
        ("debug.write_memory", ack()),
    ];
    let hub = StoppingHub::start_with("none", 1, false, None, answers, 0).await;
    let mut mcp = Mcp::at(&hub.url);
    mcp.initialize().await;
    let result = mcp
        .call("opi_memory_write", write_on(json!(UNKNOWN), None))
        .await;
    assert!(!result.is_error(), "{}", result.0);
    assert_eq!(result.text(), r#"{"board":{},"ok":true,"operation_id":1}"#);
    assert_form("opi_memory_write", &result);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn events_of_methods_the_server_does_not_know_are_typed() {
    let hub = StoppingHub::start_with("debug.halt", 1, false, None, Vec::new(), 2).await;
    let mut mcp = Mcp::at(&hub.url);
    mcp.initialize().await;
    let halted = mcp
        .call("opi_debug_halt", json!({"session_id": UNKNOWN}))
        .await;
    assert!(halted.is_error(), "{}", halted.0);
    let feed = mcp.call("opi_events_read", json!({})).await;
    assert!(!feed.is_error(), "{}", feed.0);
    let events = feed.json()["events"].clone();
    assert_eq!(
        events[0],
        json!({"method": "stub.notice", "params": {"n": 0}}),
        "{events}"
    );
    assert_eq!(events.as_array().unwrap().len(), 3, "{events}");
    assert_form("opi_events_read", &feed);
    assert!(mcp.close().await.success());
}

/// Refusal that changed nothing, as the stub's answer to a request
fn refusal() -> Value {
    json!({"error": {"code": -32012, "message": "refused", "data": {"code": "invalid_state",
        "action": "fix_request", "target_state_uncertain": false}}})
}

/// Stub hub that never stops, `states` the run states its status reads give
/// in turn, a halted one by a halt request; the last one stays
async fn core_hub(states: &[&str], refused: &str) -> StoppingHub {
    let mut answers: Vec<_> = states
        .iter()
        .map(|state| {
            let mut read = stub_status(state);
            if *state == "halted" {
                read["stop_reason"] = json!("user_halt");
            }
            ("session.status", read)
        })
        .collect();
    answers.push(("debug.read_register", json!({"name": "pc", "value": BP})));
    answers.push(("debug.read_memory", below_until()));
    for change in [
        "debug.halt",
        "debug.run",
        "debug.set_breakpoint",
        "debug.clear_breakpoint",
    ] {
        let answer = if change == refused { refusal() } else { ack() };
        answers.push((change, answer));
    }
    StoppingHub::start_with("", 0, false, None, answers, 0).await
}

/// Answer of the tool on the stub's session, which must not be an error
async fn answer_of(hub: &StoppingHub, tool: &str, more: &Value) -> Value {
    let mut mcp = Mcp::at(&hub.url);
    mcp.initialize().await;
    let answer = mcp.ok(tool, on(more)).await;
    assert!(mcp.close().await.success());
    answer
}

/// Wait that cannot end before its timeout
const SHORT_WAIT_MS: u64 = 500;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_goes_on_while_the_core_state_is_not_read_yet() {
    let until = json!({"address": BP, "until": {"address": RAM, "at_least": UNTIL_AT_LEAST},
        "timeout_ms": LONG_WAIT_MS});
    let text = json!({"text": "never written", "timeout_ms": LONG_WAIT_MS});
    for (tool, more) in [
        ("opi_debug_wait_halt", json!({"timeout_ms": LONG_WAIT_MS})),
        ("opi_debug_run_until", until),
        ("opi_debug_run_to_text", text),
    ] {
        let hub = core_hub(&["unknown", "unknown", "halted"], "").await;
        let answer = answer_of(&hub, tool, &more).await;
        assert_eq!(answer["halted"], true, "{tool}: {answer}");
        assert!(hub.sent("session.status") >= 3, "{tool}: {answer}");
        assert_eq!(hub.sent("debug.run"), 0, "{tool}: {answer}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_core_state_never_read_is_shown_as_it_is_at_the_timeout() {
    let hub = core_hub(&["unknown"], "").await;
    let wait = json!({"timeout_ms": SHORT_WAIT_MS});
    let waited = answer_of(&hub, "opi_debug_wait_halt", &wait).await;
    assert_eq!(waited["halted"], Value::Null, "{waited}");
    assert_eq!(waited["status"]["run_state"], "unknown", "{waited}");
    assert!(hub.sent("session.status") > 1, "{waited}");

    let until = json!({"address": BP, "until": {"address": RAM, "at_least": UNTIL_AT_LEAST},
        "timeout_ms": SHORT_WAIT_MS});
    let ran = answer_of(&hub, "opi_debug_run_until", &until).await;
    assert_eq!(ran["met"], false, "{ran}");
    assert_eq!(ran["halted"], Value::Null, "{ran}");
    assert_eq!(ran["status"]["run_state"], "unknown", "{ran}");
    assert_eq!(hub.sent("debug.read_memory"), 0, "{ran}");
    assert_eq!(hub.sent("debug.run"), 0, "{ran}");

    let stop = answer_of(&hub, "opi_debug_stop_reason", &json!({})).await;
    assert_eq!(stop["halted"], Value::Null, "{stop}");
    assert_eq!(
        stop["summary"],
        "state not known: opi_debug_halt if a halted core is fine, then opi_debug_stop_reason",
        "{stop}"
    );
    assert_eq!(hub.sent("debug.read_register"), 0, "{stop}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_to_on_a_core_state_not_read_yet_halts_first_and_runs_again_when_refused() {
    let run_to = json!({"address": BP, "timeout_ms": LONG_WAIT_MS});
    let hub = core_hub(&["unknown", "halted"], "").await;
    let answer = answer_of(&hub, "opi_debug_run_to", &run_to).await;
    assert_eq!(answer["reached"], true, "{answer}");
    assert_eq!(hub.sent("debug.halt"), 1);
    assert_eq!(hub.sent("debug.set_breakpoint"), 1);
    assert_eq!(hub.sent("debug.run"), 1);

    let hub = core_hub(&["unknown", "halted"], "debug.set_breakpoint").await;
    let mut mcp = Mcp::at(&hub.url);
    mcp.initialize().await;
    let result = mcp.call("opi_debug_run_to", on(&run_to)).await;
    assert!(result.is_error(), "{}", result.0);
    assert_eq!(hub.sent("debug.halt"), 1);
    assert_eq!(hub.sent("debug.set_breakpoint"), 1);
    assert_eq!(hub.sent("debug.run"), 1, "{}", result.0);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_core_state_with_a_word_this_server_does_not_know_ends_the_wait() {
    let hub = core_hub(&["asleep"], "").await;
    let wait = json!({"timeout_ms": LONG_WAIT_MS});
    let waited = answer_of(&hub, "opi_debug_wait_halt", &wait).await;
    assert_eq!(waited["halted"], Value::Null, "{waited}");
    assert_eq!(waited["status"]["run_state"], "asleep", "{waited}");
    assert_eq!(hub.sent("session.status"), 1);
}
