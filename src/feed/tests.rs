use super::*;

fn event(seq: u64) -> Value {
    json!({"method": "session.operation", "params": {"event_seq": seq}})
}

/// Uptime of the first opi-hub reply in each test
const UPTIME_MS: u64 = 60_000;
/// Time from the first hub reply to the reconnect reply
const LATER_MS: u64 = 5_000;

/// Reply of the first hub ms after its first reply
fn same_hub(t0: Instant, ms: u64) -> HubId {
    HubId::new(1, UPTIME_MS + ms, t0 + Duration::from_millis(ms))
}

/// Feed past event 40 of the first hub
fn reached_40(t0: Instant) -> Feed {
    let feed = Feed::default();
    feed.subscribed(30, Some(same_hub(t0, 0)));
    feed.push(event(40));
    feed.take(None);
    feed
}

/// Read counts lost and says the count is known
fn assert_counted(feed: &Feed, lost: u64) {
    let batch = feed.take(None);
    assert_eq!(batch.lost, lost);
    assert!(!batch.lost_unknown);
}

/// Read says the loss is unknown and counts nothing
fn assert_unknown(feed: &Feed) {
    let batch = feed.take(None);
    assert!(batch.lost_unknown);
    assert_eq!(batch.lost, 0);
}

#[test]
fn the_newest_are_kept_and_the_pushed_out_counted() {
    let feed = Feed::default();
    for seq in 1..=1_200 {
        feed.push(event(seq));
    }
    let batch = feed.take(None);
    assert_eq!(batch.events.len(), KEPT);
    assert_eq!(batch.events[0], event(201));
    assert_eq!(batch.lost, 200);
    assert_eq!(
        feed.take(None),
        Batch {
            events: vec![],
            lost: 0,
            lost_unknown: false
        }
    );
}

#[test]
fn a_read_with_a_max_takes_the_oldest_and_leaves_the_rest() {
    let feed = Feed::default();
    for seq in 1..=3 {
        feed.push(event(seq));
    }
    assert_eq!(feed.take(Some(2)).events, vec![event(1), event(2)]);
    assert_eq!(feed.take(Some(2)).events, vec![event(3)]);
}

#[test]
fn a_resumed_subscription_counts_the_events_it_skipped() {
    let t0 = Instant::now();
    let feed = Feed::default();
    feed.subscribed(10, Some(same_hub(t0, 0)));
    feed.push(event(11));
    feed.resume(15);
    assert_eq!(feed.take(None).lost, 4);
    // Same hub later at a lower sequence
    feed.subscribed(3, Some(same_hub(t0, LATER_MS)));
    assert_unknown(&feed);
}

#[test]
fn a_reconnect_to_the_same_hub_counts_what_it_missed() {
    let t0 = Instant::now();
    let feed = reached_40(t0);
    feed.subscribed(100, Some(same_hub(t0, LATER_MS)));
    assert_counted(&feed, 60);
}

#[test]
fn a_reconnect_at_a_lower_sequence_is_unknown_until_read() {
    let t0 = Instant::now();
    let feed = reached_40(t0);
    feed.subscribed(5, Some(same_hub(t0, LATER_MS)));
    assert_unknown(&feed);
    assert!(!feed.take(None).lost_unknown);
}

#[test]
fn a_reconnect_to_another_pid_is_unknown() {
    let t0 = Instant::now();
    let feed = reached_40(t0);
    let later = t0 + Duration::from_millis(LATER_MS);
    feed.subscribed(300, Some(HubId::new(2, UPTIME_MS + LATER_MS, later)));
    assert_unknown(&feed);
}

#[test]
fn a_reconnect_to_a_hub_started_later_is_unknown() {
    let t0 = Instant::now();
    let feed = reached_40(t0);
    let later = t0 + Duration::from_millis(LATER_MS);
    // Uptime 1.1 s short
    feed.subscribed(
        300,
        Some(HubId::new(1, UPTIME_MS + LATER_MS - 1_100, later)),
    );
    assert_unknown(&feed);
}

#[test]
fn a_hub_start_read_within_the_margin_is_the_same_hub() {
    let t0 = Instant::now();
    let feed = reached_40(t0);
    // Start read 900 ms later
    feed.subscribed(
        50,
        Some(HubId::new(
            1,
            UPTIME_MS + 4_100,
            t0 + Duration::from_secs(5),
        )),
    );
    assert_counted(&feed, 10);
    // Start read 900 ms earlier than the last
    feed.subscribed(
        80,
        Some(HubId::new(
            1,
            UPTIME_MS + 10_000,
            t0 + Duration::from_secs(10),
        )),
    );
    assert_counted(&feed, 30);
}

#[test]
fn a_reconnect_whose_status_failed_is_unknown() {
    let feed = reached_40(Instant::now());
    feed.subscribed(300, None);
    assert_unknown(&feed);
}

#[test]
fn after_another_hub_the_next_reconnect_to_it_is_counted() {
    let t0 = Instant::now();
    let feed = reached_40(t0);
    feed.subscribed(300, Some(HubId::new(2, 1_000, t0 + Duration::from_secs(5))));
    assert_unknown(&feed);
    feed.push(event(310));
    feed.subscribed(
        320,
        Some(HubId::new(2, 6_000, t0 + Duration::from_secs(10))),
    );
    assert_counted(&feed, 10);
}

#[test]
fn a_resume_at_a_lower_sequence_is_unknown() {
    let feed = Feed::default();
    feed.subscribed(10, Some(same_hub(Instant::now(), 0)));
    feed.push(event(20));
    feed.resume(5);
    assert_unknown(&feed);
}

#[test]
fn a_first_subscription_counts_nothing() {
    let feed = Feed::default();
    feed.subscribed(500, Some(same_hub(Instant::now(), 0)));
    assert_counted(&feed, 0);
}

#[test]
fn a_reconnect_after_a_failed_status_is_unknown() {
    let feed = Feed::default();
    feed.subscribed(10, None);
    feed.push(event(40));
    feed.subscribed(300, Some(same_hub(Instant::now(), 0)));
    assert_unknown(&feed);
}

#[test]
fn a_reconnect_with_no_event_between_counts_from_the_subscribed_sequence() {
    let t0 = Instant::now();
    let feed = Feed::default();
    feed.subscribed(500, Some(same_hub(t0, 0)));
    feed.subscribed(510, Some(same_hub(t0, LATER_MS)));
    assert_counted(&feed, 10);
}
