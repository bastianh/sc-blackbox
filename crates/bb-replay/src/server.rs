use std::{
    collections::{BTreeMap, VecDeque},
    convert::Infallible,
    future::Future,
    io,
    net::SocketAddr,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard, PoisonError,
    },
    task::{Context, Poll},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use bb_format::wire::{self, RawCodec};
use bytes::Bytes;
use prost::Message;
use sc_telemetry_proto::v1::{
    GameState, ListTriggerableActionsRequest, ListTriggerableActionsResponse,
    TelemetryStreamResponse, TriggerGameActionRequest, TriggerGameActionResponse,
};
use serde::Serialize;
use tokio::{
    net::TcpListener,
    sync::{broadcast, mpsc, oneshot, watch},
    task::JoinHandle,
};
use tokio_stream::{
    wrappers::{ReceiverStream, TcpListenerStream},
    StreamExt,
};
use tonic::{body::Body, server::Grpc, server::NamedService, Code, Request, Response, Status};
use tonic_prost::ProstCodec;

use crate::{
    actions::{ActionMode, ActionRules, ActionStatus, GameView},
    faults::{corrupt_frame, ConnInfo, Fault, KillSwitch, Rng},
    Bus, Conditions, Emitted,
};

/// The message a client gets for a missing or wrong passphrase, as the game words it.
const UNAUTHENTICATED: &str =
    "Missing or wrong telemetry passphrase. Send 'authorization: Bearer <passphrase>'";
const NO_PASSPHRASE: &str = "Replay: the game has no telemetry passphrase yet.";
const LOCKED_OUT: &str = "Replay: too many wrong passphrases. Try again in a second.";

/// This many wrong passphrases within `BURST_WINDOW` lock every caller out for `LOCKOUT`.
/// The game's own numbers aren't documented; these are guesses.
const BURST_COUNT: usize = 5;
const BURST_WINDOW: Duration = Duration::from_secs(1);
const LOCKOUT: Duration = Duration::from_secs(1);

/// How many `TriggerGameAction` calls the server remembers.
const TRIGGER_LOG_LEN: usize = 200;

/// How to serve.
#[derive(Clone, Debug, Default)]
pub struct ServerOptions {
    /// `host:port` to listen on. `127.0.0.1:2942` stands in for the game.
    pub addr: String,
    /// The passphrase clients must send. `None` accepts every call.
    pub passphrase: Option<String>,
    /// What `ListTriggerableActions` returns: the list recorded with the session.
    pub actions: ListTriggerableActionsResponse,
    /// How `TriggerGameAction` calls are answered.
    pub action_mode: ActionMode,
}

/// One `TriggerGameAction` call and the replay's answer. Nothing reaches a game.
#[derive(Clone, Debug, Serialize)]
pub struct TriggerCall {
    pub unix_ms: u64,
    /// Where the playhead was, in recording time.
    pub t_us: Option<u64>,
    pub peer: Option<String>,
    pub action_name: String,
    pub hold_ms: Option<u32>,
    pub status: ActionStatus,
    pub message: String,
}

/// One open `TelemetryStream`.
#[derive(Clone, Debug, Serialize)]
pub struct ClientStats {
    pub id: u64,
    pub peer: Option<String>,
    pub user_agent: Option<String>,
    pub connected_unix_ms: u64,
    pub frames_sent: u64,
    /// Frames the client missed because it read too slowly.
    pub frames_skipped: u64,
    /// Frames an injected fault took away (drops, stalls).
    pub frames_dropped: u64,
}

/// A snapshot of what the server has seen.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ServerStats {
    pub addr: String,
    pub clients: usize,
    pub client_list: Vec<ClientStats>,
    pub streams_opened: u64,
    pub frames_sent: u64,
    pub rejected_calls: u64,
    pub triggers: Vec<TriggerCall>,
    /// Every trigger call so far; `triggers` keeps only the last 200.
    pub triggers_total: u64,
    pub conditions: Conditions,
    pub action_mode: ActionMode,
    pub passphrase_required: bool,
    pub locked_out: bool,
    pub outage: bool,
    pub stalled: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("{0} is in use. Is the game, or another replay, running? Pick another port.")]
    AddrInUse(String),
    #[error("cannot listen on {addr}: {source}")]
    Bind { addr: String, source: io::Error },
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// A running replay server. Dropping it stops the server.
pub struct ReplayServer {
    addr: SocketAddr,
    inner: Arc<Inner>,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
    watcher: JoinHandle<()>,
}

impl ReplayServer {
    /// Binds `options.addr` and serves the frames on `bus`. Must run in a Tokio runtime.
    pub async fn start(options: ServerOptions, bus: Bus) -> Result<Self, ServerError> {
        let listener = TcpListener::bind(&options.addr).await.map_err(|source| {
            if source.kind() == io::ErrorKind::AddrInUse {
                ServerError::AddrInUse(options.addr.clone())
            } else {
                ServerError::Bind {
                    addr: options.addr.clone(),
                    source,
                }
            }
        })?;
        let addr = listener.local_addr().map_err(|source| ServerError::Bind {
            addr: options.addr.clone(),
            source,
        })?;

        let inner = Arc::new(Inner {
            rules: Mutex::new(ActionRules::new(&options.actions)),
            actions: options.actions,
            action_mode: Mutex::new(options.action_mode),
            auth: Mutex::new(Auth {
                passphrase: options.passphrase,
                wrong: VecDeque::new(),
                lockout_until: None,
            }),
            conditions: watch::channel(Conditions::default()).0,
            stall_until: Mutex::new(None),
            events: broadcast::channel(16).0,
            switch: Arc::new(KillSwitch::default()),
            latest: Mutex::new(None),
            clients: Mutex::new(BTreeMap::new()),
            next_client: AtomicU64::new(1),
            streams_opened: AtomicU64::new(0),
            frames_sent: AtomicU64::new(0),
            rejected: AtomicU64::new(0),
            triggers: Mutex::new(VecDeque::new()),
            triggers_total: AtomicU64::new(0),
            bus,
        });

        let watcher = tokio::spawn(Arc::clone(&inner).watch_frames());

        let switch = Arc::clone(&inner.switch);
        let incoming = TcpListenerStream::new(listener).filter_map(move |conn| match conn {
            // During an outage a connection closes as soon as it opens.
            Ok(tcp) if !switch.is_closed() => {
                let _ = tcp.set_nodelay(true);
                Some(Ok::<_, io::Error>(switch.wrap(tcp)))
            }
            Ok(_) => None,
            Err(error) => {
                tracing::warn!("accept failed: {error}");
                None
            }
        });

        let service = TelemetryService {
            inner: Arc::clone(&inner),
        };
        let (shutdown, shutdown_rx) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let result = tonic::transport::Server::builder()
                .add_service(service)
                .serve_with_incoming_shutdown(incoming, async {
                    let _ = shutdown_rx.await;
                })
                .await;
            if let Err(error) = result {
                tracing::error!("replay server stopped: {error}");
            }
        });

        Ok(Self {
            addr,
            inner,
            shutdown: Some(shutdown),
            task: Some(task),
            watcher,
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn stats(&self) -> ServerStats {
        let i = &self.inner;
        let now = Instant::now();
        let auth = lock(&i.auth);
        let client_list: Vec<ClientStats> = lock(&i.clients).values().map(|c| c.stats()).collect();
        ServerStats {
            addr: self.addr.to_string(),
            clients: client_list.len(),
            client_list,
            streams_opened: i.streams_opened.load(Ordering::Relaxed),
            frames_sent: i.frames_sent.load(Ordering::Relaxed),
            rejected_calls: i.rejected.load(Ordering::Relaxed),
            triggers: lock(&i.triggers).iter().cloned().collect(),
            triggers_total: i.triggers_total.load(Ordering::Relaxed),
            conditions: i.conditions.borrow().clone(),
            action_mode: *lock(&i.action_mode),
            passphrase_required: auth.passphrase.is_some(),
            locked_out: auth.lockout_until.is_some_and(|t| t > now),
            outage: i.switch.is_closed(),
            stalled: i.stalled(),
        }
    }

    /// Injects a fault now.
    pub fn fault(&self, fault: Fault) -> Result<(), String> {
        let i = &self.inner;
        match fault {
            Fault::Disconnect => i.switch.kill_all(),
            Fault::Outage { ms } => {
                i.switch.close_for(Duration::from_millis(ms));
                i.switch.kill_all();
            }
            Fault::EndStreams => i.broadcast(None, StreamAction::End(None)),
            Fault::Stall { ms } => {
                *lock(&i.stall_until) = Some(Instant::now() + Duration::from_millis(ms));
            }
            Fault::CorruptFrame => i.broadcast(None, StreamAction::Corrupt),
            Fault::RegeneratePassphrase { passphrase } => {
                let passphrase = passphrase.trim();
                if passphrase.is_empty() {
                    return Err("Enter the new passphrase.".into());
                }
                lock(&i.auth).passphrase = Some(passphrase.to_owned());
                i.broadcast(
                    None,
                    StreamAction::End(Some((Code::Unauthenticated, UNAUTHENTICATED))),
                );
            }
            Fault::Lockout => lock(&i.auth).lockout_until = Some(Instant::now() + LOCKOUT),
            Fault::Kick { client } => {
                let conn = lock(&i.clients)
                    .get(&client)
                    .map(|c| c.conn)
                    .ok_or_else(|| format!("No client {client} is connected."))?;
                match conn {
                    Some(conn) => i.switch.kill(conn),
                    None => i.broadcast(Some(client), StreamAction::End(None)),
                }
            }
        }
        Ok(())
    }

    pub fn set_conditions(&self, conditions: Conditions) {
        self.inner.conditions.send_replace(Conditions {
            drop_percent: conditions.drop_percent.clamp(0.0, 100.0),
            ..conditions
        });
    }

    pub fn set_action_mode(&self, mode: ActionMode) {
        *lock(&self.inner.action_mode) = mode;
    }

    /// Stops serving and closes open streams. Returns once the port is free.
    pub async fn stop(mut self) {
        self.watcher.abort();
        // Open streams never end on their own; end them so graceful shutdown can finish.
        self.inner.broadcast(None, StreamAction::End(None));
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(task) = self.task.take() {
            let abort = task.abort_handle();
            if tokio::time::timeout(Duration::from_millis(500), task).await.is_err() {
                abort.abort();
            }
        }
    }
}

impl Drop for ReplayServer {
    fn drop(&mut self) {
        self.watcher.abort();
        self.inner.broadcast(None, StreamAction::End(None));
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

struct Auth {
    passphrase: Option<String>,
    wrong: VecDeque<Instant>,
    lockout_until: Option<Instant>,
}

/// The frame being played, as far as triggers care.
#[derive(Clone, Copy)]
struct Latest {
    t_us: u64,
    view: Option<GameView>,
}

#[derive(Clone, Debug)]
enum StreamAction {
    /// End the stream: normally, or with a status.
    End(Option<(Code, &'static str)>),
    /// Replace the next frame with one that doesn't decode.
    Corrupt,
}

#[derive(Clone, Debug)]
struct StreamEvent {
    /// `None` for every client.
    client: Option<u64>,
    action: StreamAction,
}

struct ClientEntry {
    id: u64,
    conn: Option<u64>,
    peer: Option<String>,
    user_agent: Option<String>,
    connected_unix_ms: u64,
    sent: AtomicU64,
    skipped: AtomicU64,
    dropped: AtomicU64,
}

impl ClientEntry {
    fn stats(&self) -> ClientStats {
        ClientStats {
            id: self.id,
            peer: self.peer.clone(),
            user_agent: self.user_agent.clone(),
            connected_unix_ms: self.connected_unix_ms,
            frames_sent: self.sent.load(Ordering::Relaxed),
            frames_skipped: self.skipped.load(Ordering::Relaxed),
            frames_dropped: self.dropped.load(Ordering::Relaxed),
        }
    }
}

struct Inner {
    bus: Bus,
    actions: ListTriggerableActionsResponse,
    rules: Mutex<ActionRules>,
    action_mode: Mutex<ActionMode>,
    auth: Mutex<Auth>,
    conditions: watch::Sender<Conditions>,
    stall_until: Mutex<Option<Instant>>,
    events: broadcast::Sender<StreamEvent>,
    switch: Arc<KillSwitch>,
    latest: Mutex<Option<Latest>>,
    clients: Mutex<BTreeMap<u64, Arc<ClientEntry>>>,
    next_client: AtomicU64,
    streams_opened: AtomicU64,
    frames_sent: AtomicU64,
    rejected: AtomicU64,
    triggers: Mutex<VecDeque<TriggerCall>>,
    triggers_total: AtomicU64,
}

#[derive(Clone)]
struct TelemetryService {
    inner: Arc<Inner>,
}

impl NamedService for TelemetryService {
    const NAME: &'static str = wire::SERVICE_NAME;
}

impl tower::Service<http::Request<Body>> for TelemetryService {
    type Response = http::Response<Body>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: http::Request<Body>) -> Self::Future {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move { Ok(inner.handle(request).await) })
    }
}

impl Inner {
    fn broadcast(&self, client: Option<u64>, action: StreamAction) {
        let _ = self.events.send(StreamEvent { client, action });
    }

    fn stalled(&self) -> bool {
        lock(&self.stall_until).is_some_and(|t| t > Instant::now())
    }

    /// Keeps track of the frame being played, for triggers.
    async fn watch_frames(self: Arc<Self>) {
        let mut frames = self.bus.subscribe();
        loop {
            match frames.recv().await {
                Ok(Emitted { bytes, t_us, .. }) => {
                    let view = TelemetryStreamResponse::decode(bytes)
                        .ok()
                        .and_then(|f| f.game)
                        .map(|g| GameView {
                            menu_open: g.menu_open,
                            in_game: !matches!(
                                GameState::try_from(g.state),
                                Ok(GameState::FrontEnd | GameState::Loading)
                            ),
                        });
                    *lock(&self.latest) = Some(Latest { t_us, view });
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    }

    /// Admits a call as the game would: no passphrase yet, then lockout, then the passphrase.
    fn check(&self, request: &http::Request<Body>) -> Result<(), Status> {
        if self.conditions.borrow().no_passphrase_yet {
            return Err(Status::unavailable(NO_PASSPHRASE));
        }
        let now = Instant::now();
        let mut auth = lock(&self.auth);
        if auth.lockout_until.is_some_and(|t| t > now) {
            return Err(Status::resource_exhausted(LOCKED_OUT));
        }
        let Some(passphrase) = &auth.passphrase else {
            return Ok(());
        };
        let sent = request
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "));
        if sent == Some(passphrase.as_str()) {
            return Ok(());
        }
        auth.wrong.retain(|&t| now.duration_since(t) < BURST_WINDOW);
        auth.wrong.push_back(now);
        if auth.wrong.len() >= BURST_COUNT {
            auth.wrong.clear();
            auth.lockout_until = Some(now + LOCKOUT);
        }
        Err(Status::unauthenticated(UNAUTHENTICATED))
    }

    async fn handle(self: Arc<Self>, request: http::Request<Body>) -> http::Response<Body> {
        let path = request.uri().path().to_owned();
        let known = matches!(
            path.as_str(),
            wire::TELEMETRY_STREAM_PATH
                | wire::TRIGGER_GAME_ACTION_PATH
                | wire::LIST_TRIGGERABLE_ACTIONS_PATH
        );
        if !known {
            return Status::unimplemented(format!("{path} is not a telemetry RPC")).into_http();
        }
        if let Err(status) = self.check(&request) {
            self.rejected.fetch_add(1, Ordering::Relaxed);
            return status.into_http();
        }
        let conn = request.extensions().get::<ConnInfo>().copied();
        let peer = conn.and_then(|c| c.remote).map(|a| a.to_string());

        match path.as_str() {
            wire::TELEMETRY_STREAM_PATH => {
                let user_agent = request
                    .headers()
                    .get("user-agent")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                let inner = Arc::clone(&self);
                let service = tower::service_fn(move |_: Request<Bytes>| {
                    let stream = inner.open_stream(conn, peer.clone(), user_agent.clone());
                    async move { Ok::<_, Status>(Response::new(stream)) }
                });
                Grpc::new(RawCodec).server_streaming(service, request).await
            }
            wire::TRIGGER_GAME_ACTION_PATH => {
                let inner = Arc::clone(&self);
                let service = tower::service_fn(move |call: Request<TriggerGameActionRequest>| {
                    let response = inner.trigger(call.into_inner(), peer.clone());
                    async move { Ok::<_, Status>(Response::new(response)) }
                });
                let codec = ProstCodec::<TriggerGameActionResponse, TriggerGameActionRequest>::default();
                Grpc::new(codec).unary(service, request).await
            }
            _ => {
                let actions = self.actions.clone();
                let service = tower::service_fn(move |_: Request<ListTriggerableActionsRequest>| {
                    let actions = actions.clone();
                    async move { Ok::<_, Status>(Response::new(actions)) }
                });
                let codec =
                    ProstCodec::<ListTriggerableActionsResponse, ListTriggerableActionsRequest>::default();
                Grpc::new(codec).unary(service, request).await
            }
        }
    }

    fn trigger(&self, call: TriggerGameActionRequest, peer: Option<String>) -> TriggerGameActionResponse {
        let latest = *lock(&self.latest);
        let mode = *lock(&self.action_mode);
        let (status, message) = lock(&self.rules).decide(
            mode,
            &call.action_name,
            call.hold_ms,
            latest.and_then(|l| l.view),
            Instant::now(),
        );
        self.triggers_total.fetch_add(1, Ordering::Relaxed);
        let mut log = lock(&self.triggers);
        if log.len() == TRIGGER_LOG_LEN {
            log.pop_front();
        }
        log.push_back(TriggerCall {
            unix_ms: unix_ms(),
            t_us: latest.map(|l| l.t_us),
            peer,
            action_name: call.action_name,
            hold_ms: call.hold_ms,
            status,
            message: message.clone(),
        });
        TriggerGameActionResponse {
            status: status.proto().into(),
            message,
        }
    }

    fn open_stream(
        self: &Arc<Self>,
        conn: Option<ConnInfo>,
        peer: Option<String>,
        user_agent: Option<String>,
    ) -> ReceiverStream<Result<Bytes, Status>> {
        self.streams_opened.fetch_add(1, Ordering::Relaxed);
        let id = self.next_client.fetch_add(1, Ordering::Relaxed);
        let client = Arc::new(ClientEntry {
            id,
            conn: conn.map(|c| c.conn),
            peer,
            user_agent,
            connected_unix_ms: unix_ms(),
            sent: AtomicU64::new(0),
            skipped: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        });
        lock(&self.clients).insert(id, Arc::clone(&client));

        // A small queue: a client that reads slowly makes the bus skip frames for it, as the
        // game does.
        let (tx, rx) = mpsc::channel(4);
        let frames = self.bus.subscribe();
        let events = self.events.subscribe();
        let inner = Arc::clone(self);
        tokio::spawn(async move {
            inner.serve_client(&client, frames, events, tx).await;
            lock(&inner.clients).remove(&client.id);
        });
        ReceiverStream::new(rx)
    }

    async fn serve_client(
        &self,
        client: &ClientEntry,
        mut frames: broadcast::Receiver<Emitted>,
        mut events: broadcast::Receiver<StreamEvent>,
        tx: mpsc::Sender<Result<Bytes, Status>>,
    ) {
        use broadcast::error::RecvError;

        let mut rng = Rng::new(client.id ^ unix_ms());
        let mut joined = false;
        let mut corrupt = false;
        loop {
            tokio::select! {
                _ = tx.closed() => return,
                event = events.recv() => match event {
                    Ok(StreamEvent { client: target, action }) if target.is_none_or(|t| t == client.id) => {
                        match action {
                            StreamAction::End(None) => return,
                            StreamAction::End(Some((code, message))) => {
                                let _ = tx.send(Err(Status::new(code, message))).await;
                                return;
                            }
                            StreamAction::Corrupt => corrupt = true,
                        }
                    }
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => return,
                },
                frame = frames.recv() => match frame {
                    Ok(emitted) => {
                        let conditions = self.conditions.borrow().clone();
                        if self.stalled() || rng.chance(conditions.drop_percent / 100.0) {
                            client.dropped.fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                        // A client that just joined gets the state it missed, once.
                        let mut bytes = if joined { emitted.bytes } else { emitted.primed };
                        if std::mem::take(&mut corrupt) {
                            bytes = corrupt_frame();
                        }
                        if conditions.jitter_ms > 0 {
                            let delay = rng.next_f64() * f64::from(conditions.jitter_ms) / 1000.0;
                            tokio::time::sleep(Duration::from_secs_f64(delay)).await;
                        }
                        if tx.send(Ok(bytes)).await.is_err() {
                            return;
                        }
                        joined = true;
                        client.sent.fetch_add(1, Ordering::Relaxed);
                        self.frames_sent.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(RecvError::Lagged(n)) => {
                        client.skipped.fetch_add(n, Ordering::Relaxed);
                    }
                    Err(RecvError::Closed) => return,
                },
            }
        }
    }
}
