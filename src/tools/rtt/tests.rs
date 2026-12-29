use std::num::NonZeroU32;
use std::ops::ControlFlow;
use std::time::Duration;

use opi_protocol::{
    Lenient, MAX_RTT_READ_BYTES, MAX_RTT_WAIT_MS, RttReadLimit, RttStopped, RttText,
};

use serde_json::{Value, json};
use tokio::time::Instant;

use super::{Call, Gathered, Plan, READ_FLOOR, RttReadArgs, UNKNOWN_STOP, arguments, ends, plan};
use crate::failure::Failure;
use crate::tools::tests::UNKNOWN_SESSION;

/// The H743 RAM start as `control_block` gives it
const BLOCK: u64 = 0x2400_0000;

/// Default `max_bytes` of a call
const BYTES: usize = 4096;

fn reply(text: &str, next: u64, lost: u64, stopped: RttStopped) -> RttText {
    super::reply(text, next, lost, 1, stopped)
}

fn wait_ms(plan: Option<Plan>) -> Option<u32> {
    plan.map(|plan| plan.wait.ms())
}

#[test]
fn a_long_call_is_reads_of_at_most_the_hubs_longest_wait() {
    let mut left = Duration::from_secs(25);
    let mut waits = Vec::new();
    while let Some(next) = plan(left, 0, BYTES, None) {
        let wait = next.wait.ms();
        waits.push(wait);
        left = left.saturating_sub(Duration::from_millis(wait.into()));
    }
    assert_eq!(waits, [10_000, 10_000, 5_000]);
    assert!(waits.iter().all(|wait| *wait <= MAX_RTT_WAIT_MS));
}

#[test]
fn no_time_left_plans_no_read() {
    assert_eq!(plan(Duration::ZERO, 0, BYTES, None), None);
}

#[test]
fn each_read_asks_for_the_bytes_still_left() {
    let next = plan(Duration::from_secs(1), 100, BYTES, None).unwrap();
    assert_eq!(next.max_bytes, RttReadLimit::new(BYTES - 100).unwrap());
    assert_eq!(plan(Duration::from_secs(1), BYTES, BYTES, None), None);
}

#[test]
fn the_largest_call_asks_at_most_the_hubs_largest_read() {
    let next = plan(Duration::from_secs(1), 0, MAX_RTT_READ_BYTES, None).unwrap();
    assert_eq!(
        next.max_bytes,
        RttReadLimit::new(MAX_RTT_READ_BYTES).unwrap()
    );
}

#[test]
fn idle_above_the_wait_is_capped_to_it_and_below_it_is_kept() {
    let idle = |left_ms: u64, idle_ms: u64| {
        plan(Duration::from_millis(left_ms), 0, BYTES, Some(idle_ms))
            .unwrap()
            .idle
            .map(NonZeroU32::get)
    };
    assert_eq!(idle(3_000, 5_000), Some(3_000));
    assert_eq!(idle(20_000, 15_000), Some(10_000));
    assert_eq!(idle(3_000, 300), Some(300));
    assert_eq!(
        plan(Duration::from_secs(1), 0, BYTES, None).unwrap().idle,
        None
    );
    assert_eq!(
        wait_ms(plan(Duration::from_secs(3), 0, BYTES, Some(300))),
        Some(3_000)
    );
}

#[test]
fn an_epoch_stop_ends_the_call_with_the_text_so_far() {
    let mut gathered = Gathered::default();
    let first = gathered.add(reply("tick 0\n", 7, 0, RttStopped::Timeout), None, BYTES);
    assert_eq!(first, ControlFlow::Continue(()));
    let mut fresh = reply("", 7, 0, RttStopped::Epoch);
    fresh.epoch = 2;
    assert_eq!(gathered.add(fresh, Some(7), BYTES), ControlFlow::Break(()));
    assert_eq!(gathered.text, "tick 0\n");
    assert_eq!(gathered.stopped, Some(RttStopped::Epoch.into()));
    assert_eq!(gathered.epoch, Some(1));
}

#[test]
fn text_of_another_epoch_is_left_out_with_its_whole_reply() {
    let mut gathered = Gathered::default();
    let _ = gathered.add(reply("tick 0\n", 7, 0, RttStopped::Timeout), None, BYTES);
    let mut fresh = super::reply("tick 1\n", 17, 3, 2, RttStopped::Timeout);
    fresh.attached = false;
    assert_eq!(gathered.add(fresh, Some(7), BYTES), ControlFlow::Break(()));
    assert_eq!(gathered.text, "tick 0\n");
    assert_eq!(gathered.next, Some(7));
    assert_eq!(gathered.lost, 0);
    assert_eq!(gathered.epoch, Some(1));
    assert_eq!(gathered.attached, Some(true));
    assert_eq!(gathered.stopped, Some(RttStopped::Epoch.into()));
}

#[test]
fn an_empty_reply_does_not_set_the_epoch_of_the_call() {
    let mut gathered = Gathered::default();
    let waited = gathered.add(reply("", 7, 0, RttStopped::Timeout), None, BYTES);
    assert_eq!(waited, ControlFlow::Continue(()));
    let fresh = super::reply("tick 0\n", 14, 0, 2, RttStopped::Timeout);
    assert_eq!(
        gathered.add(fresh, Some(7), BYTES),
        ControlFlow::Continue(())
    );
    assert_eq!(gathered.text, "tick 0\n");
    assert_eq!(gathered.next, Some(14));
    assert_eq!(gathered.epoch, Some(2));
}

#[test]
fn a_gap_before_the_text_is_counted_and_one_after_it_ends_the_call() {
    let mut gathered = Gathered::default();
    let first = gathered.add(reply("a", 15, 5, RttStopped::Timeout), Some(9), BYTES);
    assert_eq!(first, ControlFlow::Continue(()));
    let after = gathered.add(reply("b", 30, 7, RttStopped::Timeout), Some(15), BYTES);
    assert_eq!(after, ControlFlow::Break(()));
    assert_eq!(gathered.lost, 5);
    assert_eq!(gathered.next, Some(15));
    assert_eq!(gathered.text, "a");
    assert_eq!(gathered.stopped, Some(RttStopped::Epoch.into()));
}

#[test]
fn a_gap_with_no_text_yet_after_it_ends_the_call_too() {
    let mut gathered = Gathered::default();
    let _ = gathered.add(reply("a", 15, 0, RttStopped::Timeout), Some(14), BYTES);
    let gap = gathered.add(reply("", 22, 7, RttStopped::Timeout), Some(15), BYTES);
    assert_eq!(gap, ControlFlow::Break(()));
    assert_eq!(gathered.lost, 0);
    assert_eq!(gathered.next, Some(15));
    assert_eq!(gathered.text, "a");
    assert_eq!(gathered.stopped, Some(RttStopped::Epoch.into()));
}

#[test]
fn bytes_and_idle_end_the_call_and_a_timeout_goes_on() {
    for (stopped, flow) in [
        (RttStopped::Bytes, ControlFlow::Break(())),
        (RttStopped::Idle, ControlFlow::Break(())),
        (RttStopped::Timeout, ControlFlow::Continue(())),
    ] {
        let mut gathered = Gathered::default();
        assert_eq!(
            gathered.add(reply("x", 1, 0, stopped), None, BYTES),
            flow,
            "{stopped:?}"
        );
        assert_eq!(gathered.stopped, Some(stopped.into()));
    }
}

#[test]
fn an_unknown_stop_word_ends_the_call_with_the_text_so_far() {
    let mut gathered = Gathered::default();
    let first = gathered.add(reply("tick 0\n", 7, 0, RttStopped::Timeout), None, BYTES);
    assert_eq!(first, ControlFlow::Continue(()));
    let mut unknown = reply("", 7, 0, RttStopped::Timeout);
    unknown.stopped = Lenient::Unknown(UNKNOWN_STOP.to_owned());
    assert_eq!(
        gathered.add(unknown, Some(7), BYTES),
        ControlFlow::Break(())
    );
    assert_eq!(gathered.text, "tick 0\n");
    assert_eq!(
        gathered.stopped,
        Some(Lenient::Unknown(UNKNOWN_STOP.to_owned()))
    );
    let answer = serde_json::to_value(&gathered).unwrap();
    assert_eq!(answer["stopped"], UNKNOWN_STOP, "{answer}");
}

#[test]
fn a_word_read_counts_its_text_and_an_offset_read_counts_its_advance() {
    // One bad byte decodes to a 3-byte replacement character
    let mut word = Gathered::default();
    let _ = word.add(
        reply("tick\u{fffd}", 5, 0, RttStopped::Timeout),
        None,
        BYTES,
    );
    assert_eq!(word.taken, "tick\u{fffd}".len());
    let mut offset = Gathered::default();
    let _ = offset.add(
        reply("tick\u{fffd}", 15, 1, RttStopped::Timeout),
        Some(9),
        BYTES,
    );
    assert_eq!(offset.taken, 5);
}

#[test]
fn after_a_replacement_character_the_next_read_asks_only_the_rest() {
    let max_bytes = 7;
    let mut gathered = Gathered::default();
    let _ = gathered.add(
        reply("ab\u{fffd}", 13, 0, RttStopped::Timeout),
        Some(10),
        max_bytes,
    );
    let next = plan(Duration::from_secs(1), gathered.taken, max_bytes, None).unwrap();
    assert_eq!(next.max_bytes, RttReadLimit::new(4).unwrap());
}

#[test]
fn the_answer_has_no_start_field() {
    let mut gathered = Gathered::default();
    let _ = gathered.add(reply("tick 0\n", 7, 0, RttStopped::Idle), None, BYTES);
    let answer = serde_json::to_value(&gathered).unwrap();
    assert_eq!(
        answer,
        serde_json::json!({"text": "tick 0\n", "next": 7, "lost": 0, "epoch": 1,
            "stopped": "idle", "attached": true})
    );
}

/// `opi_rtt_read` arguments with one `control_block` value
fn with_block(block: &Value) -> Result<RttReadArgs, Failure> {
    let Value::Object(object) = json!({
        "session_id": UNKNOWN_SESSION,
        "timeout_ms": 1000,
        "control_block": block,
    }) else {
        unreachable!()
    };
    arguments(object)
}

#[test]
fn a_control_block_as_hex_or_integer_is_the_same_address() {
    for block in [json!("0x24000000"), json!(603_979_776_u64)] {
        let args = with_block(&block).unwrap();
        let wait = Call::check(&args).unwrap();
        let call = Call::new(&args, args.session_id.unwrap(), wait, ends(wait));
        assert_eq!(call.control_block, Some(BLOCK), "{block}");
    }
}

#[test]
fn a_bad_control_block_is_an_argument_error_naming_it() {
    for block in [json!("24000000"), json!(-1), json!({"bogus": 1})] {
        let refused = with_block(&block);
        assert!(
            matches!(refused, Err(Failure::Argument { ref name, .. }) if name == "control_block"),
            "{block}: {refused:?}"
        );
    }
}

#[test]
fn a_deadline_is_the_wait_from_now_and_the_read_end_one_second_later() {
    let wait = Duration::from_millis(500);
    let before = Instant::now();
    let (deadline, read_end) = ends(wait);
    let after = Instant::now();
    assert!(before + wait <= deadline && deadline <= after + wait);
    assert_eq!(read_end, deadline + Duration::from_secs(1));
}

#[test]
fn a_call_reads_until_one_read_floor_past_its_deadline() {
    let args = with_block(&json!(BLOCK)).unwrap();
    let wait = Call::check(&args).unwrap();
    let session_id = args.session_id.unwrap();
    let call = Call::new(&args, session_id, wait, ends(wait));
    assert_eq!(call.read_end, call.deadline + READ_FLOOR, "opi_rtt_read");
    let flashed = Call::after_flash(session_id, 0, BYTES, None, Duration::from_millis(500));
    assert_eq!(
        flashed.read_end,
        flashed.deadline + READ_FLOOR,
        "opi_flash_and_run"
    );
}
