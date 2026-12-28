//! Search of a text over RTT replies, the newest text kept

use opi_protocol::RttText;

use crate::hub::RttLast;

/// Found text with bytes left out before it and cursor after it
#[derive(Debug, PartialEq, Eq)]
pub(in crate::tools) struct Found {
    pub(super) text: String,
    pub(super) skipped: u64,
    pub(super) next: u64,
}

/// Search of the text over replies, newest text kept
#[derive(Debug)]
pub(in crate::tools) struct Search {
    pub(super) needle: String,
    max_bytes: usize,
    // Text of the current epoch run since the last trim
    held: String,
    // Text bytes trimmed off or reset away
    pub(super) dropped: u64,
    pub(super) lost: u64,
    pub(super) last: Option<RttLast>,
    // Lowest epoch searched, lower text counted as dropped
    floor: Option<u64>,
    /// A halt was answered before opi-hub said it read all text
    pub(super) halt_text_unread: bool,
}

impl Search {
    pub(in crate::tools) fn new(needle: String, max_bytes: usize) -> Self {
        Self {
            needle,
            max_bytes,
            held: String::new(),
            dropped: 0,
            lost: 0,
            last: None,
            floor: None,
            halt_text_unread: false,
        }
    }

    /// Search only this epoch and later
    pub(super) fn floor(&mut self, epoch: u64) {
        self.floor = Some(epoch);
    }

    /// Add one reply, the found text when it holds the needle
    //   start is the read offset, None for the start read from latest
    pub(super) fn add(&mut self, reply: &RttText, start: Option<u64>) -> Option<Found> {
        if self.floor.is_some_and(|floor| reply.epoch < floor) {
            self.dropped = self.dropped.saturating_add(bytes(reply.text.len()));
            self.last = Some(RttLast {
                next: reply.next,
                epoch: reply.epoch,
                attached: reply.attached,
            });
            return None;
        }
        // A match never spans two epochs or a gap
        if reply.lost > 0 || self.last.is_some_and(|last| last.epoch != reply.epoch) {
            self.drop_front(self.held.len());
        }
        let exact = start.is_some_and(|start| {
            u64::try_from(reply.text.len()).ok()
                == Some(reply.next.saturating_sub(start).saturating_sub(reply.lost))
                && !reply.text.contains(char::REPLACEMENT_CHARACTER)
        });
        self.held.push_str(&reply.text);
        self.lost = self.lost.saturating_add(reply.lost);
        self.last = Some(RttLast {
            next: reply.next,
            epoch: reply.epoch,
            attached: reply.attached,
        });
        let Some(at) = self.held.find(&self.needle) else {
            let keep = self.max_bytes.max(self.needle.len() - 1);
            self.drop_front(self.held.len().saturating_sub(keep));
            return None;
        };
        let mut end = at + self.needle.len();
        if let Some(line) = self.held[end..].find('\n') {
            end += line + 1;
        }
        let next = if exact {
            reply.next.saturating_sub(bytes(self.held.len() - end))
        } else {
            // Offsets of a lossy reply are not known within it
            end = self.held.len();
            reply.next
        };
        let (text, skipped) = self.newest(end);
        Some(Found {
            text,
            skipped,
            next,
        })
    }

    /// Newest held text with no match, for an end without one
    pub(super) fn kept(&self) -> (String, u64) {
        self.newest(self.held.len())
    }

    /// Newest max bytes before end, cut on a char boundary, and skipped
    fn newest(&self, end: usize) -> (String, u64) {
        let from = self.boundary(end.saturating_sub(self.max_bytes));
        (
            self.held[from..end].to_owned(),
            self.dropped.saturating_add(bytes(from)),
        )
    }

    /// Drop held bytes from the front, moved forward to a char boundary
    fn drop_front(&mut self, count: usize) {
        let count = self.boundary(count);
        self.held.drain(..count);
        self.dropped = self.dropped.saturating_add(bytes(count));
    }

    /// First char boundary of the held text at or after the index
    fn boundary(&self, index: usize) -> usize {
        let mut index = index;
        while !self.held.is_char_boundary(index) {
            index += 1;
        }
        index
    }
}

fn bytes(count: usize) -> u64 {
    u64::try_from(count).unwrap_or(u64::MAX)
}
