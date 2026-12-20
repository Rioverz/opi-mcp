//! Stalled loopback URL and a shared test key for all tests

use std::path::Path;
use std::sync::OnceLock;

use opi_hub::TestAccess;

/// Loopback URL whose listener is held and never accepted, so a
/// connection stalls before any TLS handshake while the listener lives
pub fn stalled_url() -> (std::net::TcpListener, String) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, format!("wss://127.0.0.1:{port}"))
}

/// Run folder with a valid key no listener presents, one per process
pub fn test_keys() -> &'static Path {
    static KEYS: OnceLock<TestAccess> = OnceLock::new();
    KEYS.get_or_init(|| TestAccess::new(None).unwrap().0)
        .run_dir()
}
