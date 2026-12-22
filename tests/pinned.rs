//! Pinned dials: key file with saved pins, run folder key, discovery

mod common;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::{Frames, Mcp, ToolResult, hub, private, publish, record, stalled_url, test_keys, url};
use opi_client::{KEY_FILE_VARIABLE, TrustSource};
use opi_hub::TlsStandIn;
use opi_protocol::{AccessKeyRecord, CONNECT_BOUND, HostOs, HubPaths};
use serde_json::json;

/// Time a failed connect may take past its bounds
const LATE: Duration = Duration::from_secs(1);

/// Stand-in that takes every TLS handshake and counts each one tried
fn counted(stand_in: TlsStandIn) -> Arc<AtomicUsize> {
    let tried = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&tried);
    tokio::spawn(async move {
        loop {
            let _ = stand_in.accept_tls().await;
            count.fetch_add(1, Ordering::SeqCst);
        }
    });
    tried
}

/// `opi_hub_status` of a started server
async fn hub_status(mcp: &mut Mcp) -> ToolResult {
    mcp.initialize().await;
    mcp.call("opi_hub_status", json!({})).await
}

/// Failure message of an error result
fn message(result: &ToolResult) -> String {
    assert!(result.is_error(), "{}", result.0);
    result.json()["message"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_file_without_a_url_names_the_fix_on_stderr() {
    let mcp = Mcp::launch(&[], &[(KEY_FILE_VARIABLE, "access.key".into())], true);
    let lines = mcp
        .stderr_until(|lines| lines.iter().any(|line| line.contains(KEY_FILE_VARIABLE)))
        .await;
    let text = lines.join("\n");
    assert!(text.contains(KEY_FILE_VARIABLE), "{text}");
    assert!(text.contains("--hub"), "{text}");
    assert!(
        !text.contains("cannot find opi-hub's run directory"),
        "{text}"
    );
    assert_eq!(mcp.close().await.code(), Some(2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_discovered_hub_answers_status() {
    let hub = hub(&["success"]).await;
    let data = tempfile::tempdir().unwrap();
    publish(data.path(), &url(&hub));
    let mut mcp = Mcp::start(&[], &[("OPI_HUB_DATA_DIR", data.path().into())]);
    let result = hub_status(&mut mcp).await;
    assert!(!result.is_error(), "{}", result.0);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_url_hub_answers_status() {
    let hub = hub(&["success"]).await;
    let mut mcp = Mcp::at(&url(&hub));
    let result = hub_status(&mut mcp).await;
    assert!(!result.is_error(), "{}", result.0);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_saved_pin_that_does_not_match_is_fix_setup() {
    let first = TlsStandIn::bind().await.unwrap();
    let second = TlsStandIn::bind().await.unwrap();
    let (first_at, second_url) = (first.at.clone(), second.at.url.clone());
    counted(first);
    counted(second);
    // The pin store of this test only, never the one of the user
    let root = tempfile::tempdir().unwrap();
    private(root.path());
    let account: Vec<(&str, OsString)> = ["XDG_STATE_HOME", "HOME", "LOCALAPPDATA"]
        .into_iter()
        .map(|name| (name, root.path().into()))
        .collect();
    let environment: BTreeMap<String, OsString> = account
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect();
    let state_dir = HubPaths::default_state_dir(&environment, HostOs::current()).unwrap();
    assert!(state_dir.starts_with(root.path()), "{state_dir:?}");
    let record: AccessKeyRecord =
        serde_json::from_slice(&std::fs::read(&first_at.key_file).unwrap()).unwrap();
    let certificate = root.path().join("first.pem");
    std::fs::write(&certificate, record.cert).unwrap();
    private(&certificate);
    opi_client::trust_key_file(
        &first_at.url,
        &first_at.key_file,
        &TrustSource::Certificate(certificate),
        &state_dir,
        opi_client::Options::default(),
    )
    .await
    .unwrap();

    let mut env = account;
    env.push((KEY_FILE_VARIABLE, first_at.key_file.clone().into()));
    let mut mcp = Mcp::start(&["--hub", &second_url], &env);
    let result = hub_status(&mut mcp).await;
    let text = message(&result);
    assert!(text.contains("but this account trusts"), "{text}");
    let failure = result.json();
    assert_eq!(failure["action"], "fix_setup", "{failure}");
    assert_eq!(failure["target_state_uncertain"], false, "{failure}");
    assert!(mcp.close().await.success());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unsafe_run_folder_is_refused_before_a_connect() {
    use opi_protocol::ACCESS_KEY_FILE;

    let stand_in = TlsStandIn::bind().await.unwrap();
    let stand_in_url = stand_in.at.url.clone();
    let tried = counted(stand_in);
    let run_dir = tempfile::tempdir().unwrap();
    std::fs::copy(
        test_keys().join(ACCESS_KEY_FILE),
        run_dir.path().join(ACCESS_KEY_FILE),
    )
    .unwrap();
    opi_crash::test_support::set_mode(run_dir.path(), 0o777).unwrap();
    let mut mcp = Mcp::start(
        &["--hub", &stand_in_url],
        &[("OPI_HUB_DATA_DIR", run_dir.path().into())],
    );
    let result = hub_status(&mut mcp).await;
    let text = message(&result);
    assert!(text.contains("writable by another account"), "{text}");
    assert_eq!(result.json()["action"], "fix_setup", "{}", result.0);
    assert_eq!(tried.load(Ordering::SeqCst), 0);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hub_without_tls_is_a_transport_failure() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("wss://{}", listener.local_addr().unwrap());
    record(&url, test_keys());
    let upgraded = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&upgraded);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            if tokio_tungstenite::accept_async(stream).await.is_ok() {
                count.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    let mut mcp = Mcp::at(&url);
    let result = hub_status(&mut mcp).await;
    let text = message(&result);
    assert!(text.starts_with("cannot connect to opi-hub at "), "{text}");
    assert_eq!(upgraded.load(Ordering::SeqCst), 0);
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_handshake_at_the_relay_does_not_block_a_second_client() {
    let hub = hub(&["success"]).await;
    let frames = Frames::to(&hub).await;
    let address = frames.url().strip_prefix("wss://").unwrap().to_owned();
    // Connected and silent: its TLS handshake never ends
    let _stalled = tokio::net::TcpStream::connect(address).await.unwrap();
    let mut mcp = Mcp::at(&frames.url());
    let result = hub_status(&mut mcp).await;
    assert!(!result.is_error(), "{}", result.0);
    assert!(mcp.close().await.success());
}

#[test]
fn no_source_file_reads_the_operator_token() {
    let mut folders = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
    let mut read = 0;
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            for name in ["operator.token", "read_operator_token"] {
                assert!(!text.contains(name), "{} names {name}", path.display());
            }
            read += 1;
        }
    }
    assert!(read > 0, "no source file read");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_tls_handshake_fails_within_one_connect_bound() {
    let (_listener, url) = stalled_url();
    let mut mcp = Mcp::at(&url);
    mcp.initialize().await;
    let start = Instant::now();
    let result = mcp.call("opi_hub_status", json!({})).await;
    let elapsed = start.elapsed();
    let text = message(&result);
    assert!(text.starts_with("cannot connect to opi-hub at "), "{text}");
    assert_eq!(result.json()["action"], "fix_setup", "{}", result.0);
    assert!(elapsed < CONNECT_BOUND + LATE, "took {elapsed:?}");
    assert!(mcp.close().await.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hub_with_another_key_is_not_the_hub_within_two_bounds() {
    let stand_in = TlsStandIn::bind().await.unwrap();
    let stand_in_url = stand_in.at.url.clone();
    counted(stand_in);
    let mut mcp = Mcp::start(
        &["--hub", &stand_in_url],
        &[("OPI_HUB_DATA_DIR", test_keys().into())],
    );
    mcp.initialize().await;
    let start = Instant::now();
    let result = mcp.call("opi_hub_status", json!({})).await;
    let elapsed = start.elapsed();
    let text = message(&result);
    assert!(text.contains("could not prove it is opi-hub"), "{text}");
    assert!(elapsed < CONNECT_BOUND * 2 + LATE, "took {elapsed:?}");
    assert!(mcp.close().await.success());
}
