//! Bounded close wait for lib and integration tests

use std::time::Duration;

use tokio::time::Instant;

/// Poll interval of a bounded test wait
pub const POLL: Duration = Duration::from_millis(20);
/// Reader connection closed after a detach or a cut read
pub const CLOSE_BOUND: Duration = Duration::from_secs(1);

/// Wait until done holds, at most the close bound
pub async fn until_closed(done: impl Fn() -> bool) {
    let started = Instant::now();
    while !done() && started.elapsed() < CLOSE_BOUND {
        tokio::time::sleep(POLL).await;
    }
}
