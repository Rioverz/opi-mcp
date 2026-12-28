//! RTT reader per session channel (admission, reads, kept cursor)

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use opi_client::Client;
use opi_protocol::{
    HubStateReason, RttControlBlock, RttRead, RttReadParams, RttSubscribe, RttSubscribeParams,
    RttText, RttUnsubscribe, RttUnsubscribeParams, SessionId,
};
use tokio::time::{Instant, timeout_at};
use tokio_util::sync::CancellationToken;

use super::poll;
use super::rtt::Floor;
use crate::failure::{Failure, coded, session_gone};
use crate::hub::{Hub, RttLast, gone, raced, read_failure};

/// Reader connection of one session channel for RTT reads
#[derive(Debug)]
pub(crate) struct RttReader {
    session: SessionId,
    channel: u32,
    client: tokio::sync::Mutex<Option<Client>>,
    last: Mutex<Option<RttLast>>,
    // Control block the agent last named, sent on every subscribe
    block: Mutex<Option<u64>>,
    // Lowest epoch of the image last flashed through this reader
    floor: Mutex<Floor>,
    // Set when a reading was dropped without its end
    stale: AtomicBool,
}

impl RttReader {
    pub(crate) fn new(session: SessionId, channel: u32) -> Self {
        Self {
            session,
            channel,
            client: tokio::sync::Mutex::new(None),
            last: Mutex::new(None),
            block: Mutex::new(None),
            floor: Mutex::new(Floor::None),
            stale: AtomicBool::new(false),
        }
    }

    /// Session channel of the reader
    pub(crate) fn key(&self) -> (SessionId, u32) {
        (self.session, self.channel)
    }

    pub(super) fn last(&self) -> Option<RttLast> {
        *self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Close connection unless a call holds it, holder closes it then
    pub(crate) async fn close_if_free(&self) {
        let Ok(mut client) = self.client.try_lock() else {
            return;
        };
        if let Some(client) = client.take() {
            client.close().await;
        }
    }

    // Lock by deadline, None when the time ran out first
    async fn lock_until(&self, deadline: Instant) -> Option<RttReading<'_>> {
        let client = tokio::time::timeout_at(deadline, self.client.lock())
            .await
            .ok()?;
        Some(RttReading {
            reader: self,
            client,
            fresh: None,
            subscribed: None,
            answered: false,
            asked: false,
            ended: false,
        })
    }

    fn floor(&self) -> std::sync::MutexGuard<'_, Floor> {
        self.floor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn block(&self) -> Option<u64> {
        *self
            .block
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Reader of a session channel opened for one call
pub(super) enum Opened<'a> {
    Held(RttReading<'a>),
    /// Another call held it until the deadline
    Busy,
    /// Block change cut at the read end, the reading closed
    Cut,
    Cancelled,
}

/// Lock reader by deadline and name block by read end, cancel races both
pub(super) async fn open<'a>(
    reader: &'a RttReader,
    deadline: Instant,
    read_end: Instant,
    control_block: Option<u64>,
    cancel: &CancellationToken,
) -> Opened<'a> {
    let Some(locked) = raced(cancel, reader.lock_until(deadline)).await else {
        return Opened::Cancelled;
    };
    let Some(mut reading) = locked else {
        return Opened::Busy;
    };
    // Close connection a dropped reading left in unknown state
    if reader.stale.load(Ordering::SeqCst) {
        reading.close().await;
        reader.stale.store(false, Ordering::SeqCst);
    }
    let naming = timeout_at(read_end, reading.name_block(control_block));
    let named = match raced(cancel, naming).await {
        None => Err(Opened::Cancelled),
        Some(named) => named.map_err(|_| Opened::Cut),
    };
    // A cut change may leave the old block subscribed on the connection
    if let Err(ended) = named {
        reading.abandon().await;
        return ended;
    }
    Opened::Held(reading)
}

/// Connection left after a cut read
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Connection {
    Keep,
    Close,
}

/// End of one read, the timeout its cut answers and what it leaves
///
/// Both ends move by a connect before any read of the call was answered
pub(super) struct Cut {
    pub(super) at: Instant,
    /// No reconnect starts past it once a read was answered
    pub(super) deadline: Instant,
    pub(super) timeout_ms: u64,
    pub(super) then: Connection,
}

/// Epoch of a reading now
pub(super) enum Epoch {
    Now(u64),
    /// No live connection or a cut or failed query (reading closed)
    Unknown,
    /// The reading closed
    Cancelled,
}

/// Held reader, one call at a time per session channel
#[derive(Debug)]
pub(super) struct RttReading<'a> {
    reader: &'a RttReader,
    client: tokio::sync::MutexGuard<'a, Option<Client>>,
    // Connected for the next read, not subscribed yet
    fresh: Option<Box<Client>>,
    // Epoch of the first subscribe answer of this call
    subscribed: Option<u64>,
    // A read of this call was answered
    answered: bool,
    // opi-hub was sent the last read, not only its subscribe
    asked: bool,
    // Set by the end of the reading, so its drop marks nothing
    ended: bool,
}

impl RttReading<'_> {
    /// Connect for the next read, which subscribes on it
    ///
    ///   return: time it took, zero when connected, None once cancelled
    pub(super) async fn connect(
        &mut self,
        hub: &Hub,
        cancel: &CancellationToken,
    ) -> Result<Option<Duration>, Failure> {
        if self.client.is_some() || self.fresh.is_some() {
            return Ok(Some(Duration::ZERO));
        }
        let Some((client, took)) = poll::connect(hub, cancel).await? else {
            return Ok(None);
        };
        self.fresh = Some(Box::new(client));
        Ok(Some(took))
    }

    /// One read cut at its end and raced with cancel
    ///
    ///   return: None when cancelled (reading closed)
    /// Connects first when needed and once more after a drop
    /// A connect before the first answer moves the cut by its time
    /// Later none starts past the deadline, and the drop is the answer
    /// Session refused as unknown or detached drops its readers
    pub(super) async fn read(
        &mut self,
        hub: &Hub,
        params: RttReadParams,
        cut: &mut Cut,
        cancel: &CancellationToken,
    ) -> Result<Option<RttText>, Failure> {
        let mut reconnected = false;
        let reply = loop {
            let Some(took) = self.connect(hub, cancel).await? else {
                return Ok(None);
            };
            if !self.answered {
                cut.at += took;
                cut.deadline += took;
            } else if reconnected && Instant::now() >= cut.at {
                break Err(Failure::ReadLost);
            }
            self.asked = false;
            // Boxed so the tool future stays small while the cut holds it
            let read = Box::pin(self.read_once(hub, params.clone(), cancel));
            let reply = poll::cut_at(cut.at, cut.timeout_ms, read).await;
            let ended = self.answered && Instant::now() >= cut.deadline;
            if reconnected || ended || !matches!(reply, Err(Failure::ReadLost)) {
                break reply;
            }
            reconnected = true;
        };
        // A late reply never lands on the next read
        if matches!(reply, Err(Failure::TimedOut { .. })) && cut.then == Connection::Close {
            self.close().await;
        }
        self.answered |= matches!(reply, Ok(Some(_)));
        reply
    }

    /// Failure of a cut read that opi-hub was never sent, None when it was
    ///
    /// Names the RAM search when the subscribe was cut with no known block
    pub(super) fn unsent(&self, cut: Failure) -> Option<Failure> {
        if self.asked {
            return None;
        }
        let subscribing = self.client.is_none() && self.fresh.is_none();
        Some(match cut {
            Failure::TimedOut { timeout_ms, .. }
                if subscribing && self.reader.block().is_none() =>
            {
                poll::search_cut(timeout_ms)
            }
            cut => cut,
        })
    }

    /// Keep the cursor of an answered call
    pub(super) fn keep(&self, last: RttLast) {
        *self
            .reader
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(last);
    }

    /// Keep the floor of a finished flash for the calls after this one
    pub(super) fn keep_floor(&self, floor: Floor) {
        *self.reader.floor() = floor;
    }

    /// Floor of the last flash, Subscribed until a read subscribes
    pub(super) fn kept_floor(&self) -> Floor {
        *self.reader.floor()
    }

    /// Name the control block, a different one ends the subscription
    ///
    /// Unsubscribes and waits so the hub forgets the old block first
    pub(super) async fn name_block(&mut self, block: Option<u64>) {
        let Some(block) = block else {
            return;
        };
        if self.reader.block() == Some(block) {
            return;
        }
        *self
            .reader
            .block
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(block);
        if let Some(client) = self.client.as_ref() {
            let params = RttUnsubscribeParams {
                session_id: self.reader.session,
                channel: self.reader.channel,
            };
            let _ = client.call::<RttUnsubscribe>(params).await;
        }
        self.close().await;
    }

    /// Epoch now by end, raced with cancel
    ///
    /// Cut, failed or cancelled query closes the reading
    pub(super) async fn epoch_until(
        &mut self,
        block: Option<u64>,
        end: Instant,
        cancel: &CancellationToken,
    ) -> Epoch {
        let query = timeout_at(end, self.epoch_now(block));
        match raced(cancel, query).await {
            Some(Ok(Ok(Some(epoch)))) => Epoch::Now(epoch),
            Some(Ok(Ok(None))) => Epoch::Unknown,
            // A cut or failed query may leave its subscribe on the connection
            Some(Ok(Err(_)) | Err(_)) => {
                self.close().await;
                Epoch::Unknown
            }
            None => {
                self.close().await;
                Epoch::Cancelled
            }
        }
    }

    /// Epoch of the first subscribe answer of this call
    pub(super) fn subscribed_epoch(&self) -> Option<u64> {
        self.subscribed
    }

    /// End reading, connection kept for next call
    ///
    /// Closed only when its reader is no longer current
    pub(super) async fn end(mut self, hub: &Hub) {
        if !hub.rtt_current(self.reader) {
            self.close().await;
        }
        // Connected for a read that was never sent
        if let Some(fresh) = self.fresh.take() {
            fresh.close().await;
        }
        self.ended = true;
    }

    // Close a reading open gave up on, no currency check
    async fn abandon(mut self) {
        self.close().await;
        self.ended = true;
    }

    // One read raced with cancel, None when cancelled, reading closed
    // Session refused as unknown or detached drops its readers
    async fn read_once(
        &mut self,
        hub: &Hub,
        params: RttReadParams,
        cancel: &CancellationToken,
    ) -> Result<Option<RttText>, Failure> {
        let session_id = params.session_id;
        let Some(reply) = Box::pin(raced(cancel, self.send(params))).await else {
            self.close().await;
            return Ok(None);
        };
        match reply {
            Ok(reply) => Ok(Some(reply)),
            Err(failure) => {
                if session_gone(&failure) {
                    self.close().await;
                    hub.forget_rtt(session_id).await;
                }
                Err(failure)
            }
        }
    }

    // One rtt.read, subscribed first, a drop closes the connection
    async fn send(&mut self, params: RttReadParams) -> Result<RttText, Failure> {
        self.subscribed().await?;
        self.asked = true;
        let Some(client) = self.client.as_ref() else {
            unreachable!("subscribed keeps the connection");
        };
        match client.call::<RttRead>(params).await {
            Ok(text) => Ok(text),
            Err(error) => {
                if gone(&error) || coded(&error, HubStateReason::RttNotSubscribed.as_str()) {
                    self.close().await;
                }
                Err(read_failure(error))
            }
        }
    }

    // Epoch now from a repeat subscribe on the live connection
    // None unsent with no live connection, other block closes it first
    async fn epoch_now(&mut self, block: Option<u64>) -> Result<Option<u64>, Failure> {
        if block.is_some() && block != self.reader.block() {
            self.close().await;
            return Ok(None);
        }
        let Some(client) = self.client.as_ref() else {
            return Ok(None);
        };
        let subscribed = client
            .call::<RttSubscribe>(self.subscribe_params())
            .await
            .map_err(read_failure)?;
        self.subscribed.get_or_insert(subscribed.epoch);
        Ok(Some(subscribed.epoch))
    }

    // Close the connection, next read connects and subscribes again
    async fn close(&mut self) {
        if let Some(client) = self.client.take() {
            client.close().await;
        }
    }

    // Subscribed connection, a refused subscribe closes the new one
    async fn subscribed(&mut self) -> Result<(), Failure> {
        if self.client.is_none() {
            let Some(client) = self.fresh.take() else {
                unreachable!("read connects before it sends");
            };
            match client.call::<RttSubscribe>(self.subscribe_params()).await {
                Ok(subscribed) => {
                    self.subscribed.get_or_insert(subscribed.epoch);
                    let mut floor = self.reader.floor();
                    if *floor == Floor::Subscribed {
                        *floor = Floor::Epoch(subscribed.epoch);
                    }
                }
                Err(error) => {
                    client.close().await;
                    return Err(read_failure(error));
                }
            }
            *self.client = Some(*client);
        }
        Ok(())
    }

    fn subscribe_params(&self) -> RttSubscribeParams {
        RttSubscribeParams {
            session_id: self.reader.session,
            channel: self.reader.channel,
            control_block: self
                .reader
                .block()
                .map(|address| RttControlBlock::Exact { address }),
        }
    }
}

// Mark reader of a dropped reading for close at next open
impl Drop for RttReading<'_> {
    fn drop(&mut self) {
        if !self.ended && self.client.is_some() {
            self.reader.stale.store(true, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests;
