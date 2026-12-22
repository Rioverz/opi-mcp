use opi_protocol::{RttFrom, RttStopped, RttText};

use super::{Found, MAX_TEXT_BYTES, Search, read_start};
use crate::tools::{rtt, spec};

/// Most bytes of an answer in these tests
const BYTES: usize = 16;

fn reply(text: &str, next: u64, epoch: u64, lost: u64) -> RttText {
    rtt::reply(text, next, lost, epoch, RttStopped::Timeout)
}

/// Search fed the start read, empty, ring end at offset 100
fn searching(needle: &str, max_bytes: usize) -> Search {
    let mut search = Search::new(needle.to_owned(), max_bytes);
    assert_eq!(search.add(&reply("", 100, 1, 0), None), None);
    search
}

#[test]
fn a_text_split_across_two_replies_is_found() {
    let mut search = searching("ready", BYTES);
    assert_eq!(search.add(&reply("boot re", 107, 1, 0), Some(100)), None);
    let found = search
        .add(&reply("ady\nmore", 115, 1, 0), Some(107))
        .unwrap();
    assert_eq!(
        found,
        Found {
            text: "boot ready\n".to_owned(),
            skipped: 0,
            next: 111,
        }
    );
}

#[test]
fn the_end_moves_past_the_newline_only_when_it_is_in_hand() {
    let mut search = searching("ready", BYTES);
    let found = search
        .add(&reply("ready, go", 109, 1, 0), Some(100))
        .unwrap();
    assert_eq!(found.text, "ready");
    assert_eq!(found.next, 105);
    let mut search = searching("ready", BYTES);
    let found = search
        .add(&reply("ready, go\nx", 111, 1, 0), Some(100))
        .unwrap();
    assert_eq!(found.text, "ready, go\n");
    assert_eq!(found.next, 110);
}

#[test]
fn a_search_from_an_offset_cuts_at_the_line_in_its_first_read() {
    let (_, start) = read_start(None, RttFrom::Offset(100));
    let mut search = Search::new("ready".to_owned(), BYTES);
    let found = search
        .add(&reply("boot ready\nmore\n", 116, 1, 0), start)
        .unwrap();
    assert_eq!(
        found,
        Found {
            text: "boot ready\n".to_owned(),
            skipped: 0,
            next: 111,
        }
    );
}

#[test]
fn only_the_newest_max_bytes_come_back_and_skipped_counts_the_rest() {
    let mut search = searching("PASS", BYTES);
    // 40 bytes with no match, the held text trimmed to the newest 16
    let filler = "0123456789".repeat(4);
    assert_eq!(search.add(&reply(&filler, 140, 1, 0), Some(100)), None);
    let found = search
        .add(&reply("abcd PASS\n", 150, 1, 0), Some(140))
        .unwrap();
    assert_eq!(found.text, "456789abcd PASS\n");
    assert_eq!(found.text.len(), BYTES);
    assert_eq!(found.skipped, 34);
    assert_eq!(found.next, 150);
}

#[test]
fn next_is_the_reply_end_for_a_lossy_reply_and_for_the_start_read() {
    let mut search = searching("ready", BYTES);
    // Two target bytes became one replacement char of three bytes
    let lossy = "ready\u{FFFD}\nmore";
    let found = search.add(&reply(lossy, 112, 1, 0), Some(100)).unwrap();
    assert_eq!(found.text, lossy);
    assert_eq!(found.next, 112);
    let mut search = Search::new("ready".to_owned(), BYTES);
    let found = search.add(&reply("ready\nmore", 110, 1, 0), None).unwrap();
    assert_eq!(found.text, "ready\nmore");
    assert_eq!(found.next, 110);
}

#[test]
fn an_epoch_change_or_a_gap_is_never_matched_across() {
    let mut search = searching("ready", BYTES);
    assert_eq!(search.add(&reply("rea", 103, 1, 0), Some(100)), None);
    assert_eq!(search.add(&reply("dy", 105, 2, 0), Some(103)), None);
    assert_eq!(search.dropped, 3);
    let mut search = searching("ready", BYTES);
    assert_eq!(search.add(&reply("rea", 103, 1, 0), Some(100)), None);
    assert_eq!(search.add(&reply("dy", 110, 1, 5), Some(103)), None);
    assert_eq!(search.lost, 5);
    let found = search.add(&reply(" ready", 116, 1, 0), Some(110)).unwrap();
    assert_eq!(found.text, "dy ready");
    assert_eq!(found.skipped, 3);
}

#[test]
fn a_trim_never_cuts_a_char() {
    let mut search = searching("ok", 3);
    // Each é is two bytes, 3 bytes back from the end is inside one
    assert_eq!(search.add(&reply("aéé", 105, 1, 0), Some(100)), None);
    let (text, skipped) = search.kept();
    assert_eq!(text, "é");
    assert_eq!(skipped, 3);
    let found = search.add(&reply("éok", 110, 1, 0), Some(105)).unwrap();
    assert_eq!(found.text, "ok");
    assert_eq!(found.skipped, 7);
}

#[test]
fn the_description_states_the_text_limit() {
    let spec = spec("opi_debug_run_to_text").unwrap();
    assert!(
        spec.description
            .contains(&format!("1 to {MAX_TEXT_BYTES} bytes"))
    );
}

#[test]
fn the_description_says_a_found_halts_unless_halt_is_false() {
    let spec = spec("opi_debug_run_to_text").unwrap();
    assert!(spec.description.contains("Found: halts the core"));
    assert!(spec.description.contains("halt_ms (halt false: runs on)"));
    assert!(!spec.description.contains("keeps running"));
}

#[test]
fn text_below_the_floor_is_never_searched_and_counts_as_skipped() {
    let mut search = Search::new("tick 1".to_owned(), BYTES);
    search.floor(2);
    assert_eq!(search.add(&reply("tick 0\ntick 1\n", 14, 1, 0), None), None);
    let found = search
        .add(&reply("tick 0\ntick 1\n", 28, 2, 0), Some(14))
        .unwrap();
    assert_eq!(
        found,
        Found {
            text: "tick 0\ntick 1\n".to_owned(),
            skipped: 14,
            next: 28,
        }
    );
}

#[test]
fn a_needle_split_across_the_floor_is_not_found() {
    let mut search = Search::new("ready".to_owned(), BYTES);
    search.floor(2);
    assert_eq!(search.add(&reply("boot re", 7, 1, 0), None), None);
    assert_eq!(search.add(&reply("ady\n", 11, 2, 0), Some(7)), None);
    assert_eq!(search.kept(), ("ady\n".to_owned(), 7));
}
