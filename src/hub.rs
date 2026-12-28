//! opi-hub connection made at first call and again after drop

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use opi_client::{Client, ClientError, Event, Events};
use opi_protocol::{
    ControlHow, ErrorCode, HubBounds, HubStatus, Lenient, Method, OperationPhase,
    SessionControlChangedParams, SessionId, SessionOperationParams,
};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::endpoint::Endpoint;
use crate::failure::{Failure, PICK_AGAIN, session_gone};
use crate::feed::{self, Feed, HubId};
use crate::tools::reader::RttReader;

/// Client name sent to opi-hub
pub const CLIENT_NAME: &str = "opi-mcp";

#[derive(Debug)]
pub struct Hub {
    endpoint: Endpoint,
    live: tokio::sync::Mutex<Option<Live>>,
    feed: Arc<Feed>,
    sessions: Arc<Mutex<Sessions>>,
    // One pick of a call without a session id at a time
    pick: tokio::sync::Mutex<()>,
    readers: Mutex<HashMap<(SessionId, u32), Arc<RttReader>>>,
    // Run with --read-only, so this server loads no debug info
    read_only: bool,
    // Kept semihosting offset per session, its lock orders the reads
    consoles: Mutex<HashMap<SessionId, Console>>,
}

/// Semihosting offset of a session, None before any read answered
pub(crate) type Console = Arc<tokio::sync::Mutex<Option<u64>>>;

#[derive(Debug)]
struct Live {
    client: Arc<Client>,
    lost: Arc<AtomicBool>,
    drain: JoinHandle<()>,
}

/// Controlled sessions of this connection and lost ones
#[derive(Debug, Default)]
struct Sessions {
    held: HashSet<SessionId>,
    held_before_a_drop: HashSet<SessionId>,
    // Changing tool running on a session, one at a time
    busy: HashMap<SessionId, &'static str>,
    // Tool whose change on a session ended with its outcome unknown
    uncertain: HashMap<SessionId, &'static str>,
    // Flashed since its last debug info load, by any client
    reflashed: HashSet<SessionId>,
    // Event gaps so far, from overflows and lost connections
    gaps: u64,
    // Gaps counted at the last debug info load of each session
    loaded_at: HashMap<SessionId, u64>,
}

impl Sessions {
    fn flashed(&mut self, session: SessionId) {
        self.reflashed.insert(session);
    }

    fn loaded(&mut self, session: SessionId) {
        self.reflashed.remove(&session);
        self.loaded_at.insert(session, self.gaps);
    }

    // A gap may hide a flash, so it counts for every session
    fn reflashed(&self, session: SessionId) -> bool {
        self.reflashed.contains(&session)
            || self.loaded_at.get(&session).copied().unwrap_or(0) < self.gaps
    }
}

/// Session hold of one changing call, freed on drop
#[derive(Debug)]
pub struct SessionGuard {
    sessions: Arc<Mutex<Sessions>>,
    session: SessionId,
}

impl SessionGuard {
    pub fn session(&self) -> SessionId {
        self.session
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        locked(&self.sessions).busy.remove(&self.session);
    }
}

tokio::task_local! {
    // Set once the tool call in scope sends a change
    static SENT: Cell<bool>;
}

/// Run a tool call, also saying whether it sent a change
pub async fn sent_in<T>(call: impl Future<Output = T>) -> (T, bool) {
    SENT.scope(Cell::new(false), async {
        let output = call.await;
        (output, SENT.with(Cell::get))
    })
    .await
}

impl Hub {
    pub fn new(endpoint: Endpoint) -> Self {
        Self {
            endpoint,
            live: tokio::sync::Mutex::new(None),
            feed: Arc::new(Feed::default()),
            sessions: Arc::new(Mutex::new(Sessions::default())),
            pick: tokio::sync::Mutex::new(()),
            readers: Mutex::new(HashMap::new()),
            consoles: Mutex::new(HashMap::new()),
            read_only: false,
        }
    }

    /// The same hub for a server run with --read-only
    #[must_use]
    pub fn read_only(self) -> Self {
        Self {
            read_only: true,
            ..self
        }
    }

    /// Whether this server runs with --read-only
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn feed(&self) -> &Feed {
        &self.feed
    }

    /// Run read after connect if needed and retry it once after drop
    pub async fn run<T, F, Fut>(&self, call: F) -> Result<T, Failure>
    where
        F: Fn(Arc<Client>) -> Fut,
        Fut: Future<Output = Result<T, ClientError>>,
    {
        let (client, lost) = self.client().await?;
        match sent(call(client), &lost).await {
            Err(error @ ClientError::HubStopped(_)) => Err(Failure::Client(error)),
            Err(error) if dropped(&error) => {
                let (client, lost) = self.client().await?;
                sent(call(client), &lost).await.map_err(failure)
            }
            result => result.map_err(failure),
        }
    }

    /// Send change after connect unless cancelled before it is sent
    pub async fn send_change<T, F, Fut>(
        &self,
        cancel: &CancellationToken,
        call: F,
    ) -> Result<Option<T>, Failure>
    where
        F: FnOnce(Arc<Client>) -> Fut,
        Fut: Future<Output = Result<T, ClientError>>,
    {
        let Some(connected) = Box::pin(raced(cancel, self.client())).await else {
            return Ok(None);
        };
        let (client, lost) = connected?;
        // Outside a tool call there is no flag to set
        let _ = SENT.try_with(|sent| sent.set(true));
        match sent(call(client), &lost).await {
            Err(error @ ClientError::HubStopped(_)) => Err(Failure::Stopped(error)),
            Err(error) if dropped(&error) => Err(Failure::Lost),
            result => result.map(Some).map_err(failure),
        }
    }

    /// Ensure connection up so feed runs
    pub async fn connected(&self) -> Result<(), Failure> {
        self.client().await.map(drop)
    }

    /// Mark session held on this connection
    pub fn hold(&self, session: SessionId) {
        let mut sessions = self.sessions();
        sessions.held.insert(session);
        sessions.held_before_a_drop.remove(&session);
    }

    /// Forget session
    pub fn forget(&self, session: SessionId) {
        let mut sessions = self.sessions();
        sessions.held.remove(&session);
        sessions.held_before_a_drop.remove(&session);
        sessions.uncertain.remove(&session);
        sessions.reflashed.remove(&session);
        sessions.loaded_at.remove(&session);
    }

    /// Note a flash of this server sent to the session
    pub fn flashed(&self, session: SessionId) {
        self.sessions().flashed(session);
    }

    /// Note debug info loaded for the session after any flash
    pub fn debug_info_loaded(&self, session: SessionId) {
        self.sessions().loaded(session);
    }

    /// Whether a flash may have come since the last debug info load
    pub fn reflashed(&self, session: SessionId) -> bool {
        self.sessions().reflashed(session)
    }

    /// Hold session for a changing call unless busy or marked uncertain
    pub fn guard(
        &self,
        session: SessionId,
        tool: &'static str,
        target: bool,
    ) -> Result<SessionGuard, Failure> {
        let mut sessions = self.sessions();
        if let Some(running) = sessions.busy.get(&session) {
            return Err(Failure::Busy(running));
        }
        if target && let Some(unknown) = sessions.uncertain.get(&session) {
            return Err(Failure::OutcomeUncertain(unknown));
        }
        sessions.busy.insert(session, tool);
        Ok(SessionGuard {
            sessions: Arc::clone(&self.sessions),
            session,
        })
    }

    /// The change of tool on session ended with its outcome unknown
    pub fn mark_uncertain(&self, session: SessionId, tool: &'static str) {
        self.sessions().uncertain.insert(session, tool);
    }

    /// Clear uncertain mark after a session read answered
    pub fn checked(&self, session: SessionId) {
        self.sessions().uncertain.remove(&session);
    }

    /// opi-hub refusal on session, noted if held before drop
    ///
    /// A held session the hub calls gone, detached or not ours is forgotten
    pub fn refused(&self, failure: Failure, session: SessionId) -> Failure {
        let mut sessions = self.sessions();
        if sessions.held_before_a_drop.contains(&session) {
            failure.after_a_drop()
        } else if sessions.held.contains(&session) && lost_to_this_server(&failure) {
            sessions.held.remove(&session);
            sessions.uncertain.remove(&session);
            failure.noted(PICK_AGAIN)
        } else {
            failure
        }
    }

    /// Held until the pick of a call without a session id ends
    pub async fn pick_lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.pick.lock().await
    }

    /// Sessions held on this connection, sorted
    pub fn held(&self) -> Vec<SessionId> {
        let mut held: Vec<SessionId> = self.sessions().held.iter().copied().collect();
        held.sort_unstable();
        held
    }

    pub fn held_before_a_drop(&self, session: SessionId) -> bool {
        self.sessions().held_before_a_drop.contains(&session)
    }

    /// Close connections, opi-hub releases its control itself
    pub async fn close(&self) {
        if let Some(live) = self.live.lock().await.take() {
            live.drain.abort();
            live.client.close().await;
        }
        let readers: Vec<_> = self.readers().drain().map(|(_, reader)| reader).collect();
        for reader in readers {
            reader.close_if_free().await;
        }
    }

    /// Reader of a session channel, made on first use
    pub fn rtt_reader(&self, session: SessionId, channel: u32) -> Arc<RttReader> {
        let mut readers = self.readers();
        let reader = readers
            .entry((session, channel))
            .or_insert_with(|| Arc::new(RttReader::new(session, channel)));
        Arc::clone(reader)
    }

    /// Whether this reader is still the one of its session channel
    pub fn rtt_current(&self, reader: &RttReader) -> bool {
        self.readers()
            .get(&reader.key())
            .is_some_and(|current| std::ptr::eq(Arc::as_ptr(current), reader))
    }

    /// Semihosting offset of a session, made on first use
    pub(crate) fn console_next(&self, session: SessionId) -> Console {
        let mut consoles = self
            .consoles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(consoles.entry(session).or_default())
    }

    /// Forget the semihosting offset of a session
    pub(crate) fn forget_console(&self, session: SessionId) {
        self.consoles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&session);
    }

    /// Forget the readers of a session, free ones closed now
    ///
    /// Its semihosting offset goes too
    pub async fn forget_rtt(&self, session: SessionId) {
        self.forget_console(session);
        let mut gone = Vec::new();
        self.readers().retain(|&(held, _), reader| {
            let keep = held != session;
            if !keep {
                gone.push(Arc::clone(reader));
            }
            keep
        });
        for reader in gone {
            reader.close_if_free().await;
        }
    }

    /// Live connection and lost flag, connect first if needed
    async fn client(&self) -> Result<(Arc<Client>, Arc<AtomicBool>), Failure> {
        let mut live = self.live.lock().await;
        if let Some(current) = live.as_ref()
            && !current.lost.load(Ordering::SeqCst)
        {
            return Ok((Arc::clone(&current.client), Arc::clone(&current.lost)));
        }
        // Drain before take so a call dropped mid wait leaves it to the next
        if let Some(old) = live.as_mut() {
            old.client.close().await;
            (&mut old.drain).await.ok();
        }
        if live.take().is_some() {
            self.dropped_sessions();
            // Events until the next subscribe are lost
            self.sessions().gaps += 1;
        }
        let client = Arc::new(self.connect().await?);
        // Read opi-hub identity before subscribe
        let hub = client
            .call::<HubStatus>(())
            .await
            .ok()
            .map(|status| HubId::new(status.pid, status.uptime_ms, std::time::Instant::now()));
        // A new connection controls no session, so this is a short call
        let Some(short) = HubBounds::FROZEN.call_bound(Method::HubStatus) else {
            unreachable!("hub.status has a call limit");
        };
        let (snapshot, events) = tokio::time::timeout(short.limit, client.subscribe())
            .await
            .unwrap_or(Err(ClientError::Timeout))
            .map_err(|error| Failure::connect(self.endpoint.to_string(), error))?;
        self.feed.subscribed(snapshot.event_seq, hub);
        let lost = Arc::new(AtomicBool::new(false));
        let drain = tokio::spawn(drain(
            Arc::clone(&client),
            events,
            Arc::clone(&self.feed),
            Arc::clone(&self.sessions),
            Arc::clone(&lost),
        ));
        *live = Some(Live {
            client: Arc::clone(&client),
            lost: Arc::clone(&lost),
            drain,
        });
        Ok((client, lost))
    }

    pub(crate) async fn connect(&self) -> Result<Client, Failure> {
        let mut options = opi_client::Options::default();
        CLIENT_NAME.clone_into(&mut options.name);
        let connected = match &self.endpoint {
            Endpoint::KeyFile {
                url,
                key_file,
                state_dir,
            } => {
                Box::pin(opi_client::connect_key_file_with_pins(
                    url, key_file, state_dir, options,
                ))
                .await
            }
            Endpoint::Url { url, run_dir } => {
                Box::pin(opi_client::connect_pinned(url, run_dir, options)).await
            }
            Endpoint::Discovered(run_dir) => {
                Box::pin(opi_client::connect_discovered_pinned(run_dir, options)).await
            }
        };
        let client =
            connected.map_err(|error| Failure::connect(self.endpoint.to_string(), error))?;
        // Stdout is the MCP stream, so the warning goes to stderr
        if let Some(text) = client.bounds_source().warning() {
            eprintln!("opi-mcp: warning: {text}");
        }
        Ok(client)
    }

    // Move held sessions to held before drop
    fn dropped_sessions(&self) {
        let mut sessions = self.sessions();
        let held: Vec<SessionId> = sessions.held.drain().collect();
        sessions.held_before_a_drop.extend(held);
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, Sessions> {
        locked(&self.sessions)
    }

    fn readers(&self) -> std::sync::MutexGuard<'_, HashMap<(SessionId, u32), Arc<RttReader>>> {
        self.readers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Last answer of a session channel with server cursor and flags
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RttLast {
    pub next: u64,
    pub epoch: u64,
    pub attached: bool,
}

/// Refusal saying the session is gone, detached or another's
fn lost_to_this_server(failure: &Failure) -> bool {
    session_gone(failure)
        || matches!(failure, Failure::Client(ClientError::Hub { code, .. })
            if *code == ErrorCode::NoController)
}

fn locked(sessions: &Mutex<Sessions>) -> std::sync::MutexGuard<'_, Sessions> {
    sessions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Forget a held session another client forced or the hub lost
///
/// A loss the hub recovers leaves the session free for the next pick
/// Events lost to overflow go unseen, a later refusal still forgets
fn control_changed(sessions: &Mutex<Sessions>, params: &SessionControlChangedParams) {
    let forget = match params.how {
        Some(Lenient::Known(ControlHow::Force | ControlHow::Loss)) => true,
        // Acquire and release come from this server, a disconnect from the drop
        Some(
            Lenient::Known(ControlHow::Acquire | ControlHow::Release | ControlHow::Disconnect)
            | Lenient::Unknown(_),
        )
        | None => false,
    };
    if forget {
        locked(sessions).held.remove(&params.session_id);
    }
}

/// Follow flashes and debug info loads of every client
///
/// The hub sends no Issued for a command refused before it starts
fn operation(sessions: &Mutex<Sessions>, params: &SessionOperationParams) {
    let Lenient::Known(kind) = params.operation.kind else {
        return;
    };
    match (kind, &params.phase) {
        (Method::FlashProgram | Method::FlashErase, OperationPhase::Issued) => {
            locked(sessions).flashed(params.session_id);
        }
        (Method::DebugLoadDebugInfo, OperationPhase::Result) if params.error.is_none() => {
            locked(sessions).loaded(params.session_id);
        }
        _ => {}
    }
}

/// Client error as tool failure, drop counts as lost
fn failure(error: ClientError) -> Failure {
    if dropped(&error) {
        Failure::Lost
    } else {
        Failure::Client(error)
    }
}

/// Client error of a read on its own connection, a drop loses no control
pub(crate) fn read_failure(error: ClientError) -> Failure {
    match failure(error) {
        Failure::Lost => Failure::ReadLost,
        failure => failure,
    }
}

/// Connection dropped by close or transport error, a read is resent
///
/// An unreadable result is no drop, the hub answered
pub(crate) fn dropped(error: &ClientError) -> bool {
    matches!(error, ClientError::Closed | ClientError::Transport(_))
        && error.unreadable_result().is_none()
}

/// Connection lost by drop or hub stop, no resend after a stop
pub(crate) fn gone(error: &ClientError) -> bool {
    dropped(error) || matches!(error, ClientError::HubStopped(_))
}

/// Await sent call and mark connection lost on drop or opi-hub stop
async fn sent<T>(
    answer: impl Future<Output = Result<T, ClientError>>,
    lost: &AtomicBool,
) -> Result<T, ClientError> {
    let answer = answer.await;
    if let Err(error) = &answer
        && gone(error)
    {
        lost.store(true, Ordering::SeqCst);
    }
    answer
}

/// Wait raced with cancel
///
/// Cancel wins over a ready wait and gives None
pub(crate) async fn raced<T>(
    cancel: &CancellationToken,
    wait: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => None,
        value = wait => Some(value),
    }
}

/// Feed events, resubscribe after overflow, stream end marks lost
async fn drain(
    client: Arc<Client>,
    mut events: Events,
    feed: Arc<Feed>,
    sessions: Arc<Mutex<Sessions>>,
    lost: Arc<AtomicBool>,
) {
    loop {
        match events.next().await {
            Some(event) if feed::overflowed(&event) => match client.subscribe().await {
                Ok((snapshot, next)) => {
                    feed.resume(snapshot.event_seq);
                    events = next;
                    // The events lost to the overflow may hide a flash
                    locked(&sessions).gaps += 1;
                }
                Err(_) => break,
            },
            Some(event) => {
                match &event {
                    Event::ControlChanged(params) => control_changed(&sessions, params),
                    Event::Operation(params) => operation(&sessions, params),
                    _ => {}
                }
                if let Some(notification) = feed::notification(event) {
                    feed.push(notification);
                }
            }
            None => break,
        }
    }
    lost.store(true, Ordering::SeqCst);
}
