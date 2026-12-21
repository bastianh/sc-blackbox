use std::{
    collections::VecDeque,
    convert::Infallible,
    future::Future,
    io,
    net::SocketAddr,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    task::{Context, Poll},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use bb_format::wire::{self, RawCodec};
use bytes::Bytes;
use sc_telemetry_proto::v1::{
    ListTriggerableActionsRequest, ListTriggerableActionsResponse, TriggerGameActionRequest,
    TriggerGameActionResponse, TriggerGameActionStatus,
};
use serde::Serialize;
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};
use tokio_stream::{
    wrappers::{BroadcastStream, TcpListenerStream},
    Stream, StreamExt,
};
use tonic::{body::Body, server::Grpc, server::NamedService, Request, Response, Status};
use tonic_prost::ProstCodec;

use crate::Bus;

/// The message a client gets for a missing or wrong passphrase, as the game words it.
const UNAUTHENTICATED: &str =
    "Missing or wrong telemetry passphrase. Send 'authorization: Bearer <passphrase>'";

/// How many `TriggerGameAction` calls the server remembers.
const TRIGGER_LOG_LEN: usize = 200;

/// How to serve.
#[derive(Clone, Debug)]
pub struct ServerOptions {
    /// `host:port` to listen on. `127.0.0.1:2942` stands in for the game.
    pub addr: String,
    /// The passphrase clients must send. `None` accepts every call.
    pub passphrase: Option<String>,
    /// What `ListTriggerableActions` returns: the list recorded with the session.
    pub actions: ListTriggerableActionsResponse,
}

/// One `TriggerGameAction` call from a client. The server answers `OK` and does nothing else.
#[derive(Clone, Debug, Serialize)]
pub struct TriggerCall {
    pub unix_ms: u64,
    pub action_name: String,
    pub hold_ms: Option<u32>,
}

/// A snapshot of what the server has seen.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ServerStats {
    pub addr: String,
    pub clients: usize,
    pub streams_opened: u64,
    pub frames_sent: u64,
    pub rejected_calls: u64,
    pub triggers: Vec<TriggerCall>,
}

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("{0} is in use. Is the game, or another replay, running? Pick another port.")]
    AddrInUse(String),
    #[error("cannot listen on {addr}: {source}")]
    Bind { addr: String, source: io::Error },
}

#[derive(Debug, Default)]
struct Counters {
    clients: AtomicUsize,
    streams_opened: AtomicU64,
    frames_sent: AtomicU64,
    rejected: AtomicU64,
    triggers: Mutex<VecDeque<TriggerCall>>,
}

/// A running replay server. Dropping it stops the server.
pub struct ReplayServer {
    addr: SocketAddr,
    counters: Arc<Counters>,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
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

        let counters = Arc::new(Counters::default());
        let service = TelemetryService {
            inner: Arc::new(Inner {
                bus,
                passphrase: options.passphrase,
                actions: options.actions,
                counters: Arc::clone(&counters),
            }),
        };

        let (shutdown, shutdown_rx) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let result = tonic::transport::Server::builder()
                .add_service(service)
                .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                    let _ = shutdown_rx.await;
                })
                .await;
            if let Err(error) = result {
                tracing::error!("replay server stopped: {error}");
            }
        });

        Ok(Self {
            addr,
            counters,
            shutdown: Some(shutdown),
            task: Some(task),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn stats(&self) -> ServerStats {
        let c = &self.counters;
        ServerStats {
            addr: self.addr.to_string(),
            clients: c.clients.load(Ordering::Relaxed),
            streams_opened: c.streams_opened.load(Ordering::Relaxed),
            frames_sent: c.frames_sent.load(Ordering::Relaxed),
            rejected_calls: c.rejected.load(Ordering::Relaxed),
            triggers: c
                .triggers
                .lock()
                .map(|t| t.iter().cloned().collect())
                .unwrap_or_default(),
        }
    }

    /// Stops serving and closes open streams. Returns once the port is free.
    pub async fn stop(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(task) = self.task.take() {
            // Graceful shutdown waits for open streams, which never end on their own.
            let abort = task.abort_handle();
            if tokio::time::timeout(Duration::from_millis(500), task).await.is_err() {
                abort.abort();
            }
        }
    }
}

impl Drop for ReplayServer {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

#[derive(Clone)]
struct TelemetryService {
    inner: Arc<Inner>,
}

struct Inner {
    bus: Bus,
    passphrase: Option<String>,
    actions: ListTriggerableActionsResponse,
    counters: Arc<Counters>,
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

type FrameStream = Pin<Box<dyn Stream<Item = Result<Bytes, Status>> + Send>>;

impl Inner {
    fn admits(&self, request: &http::Request<Body>) -> bool {
        let Some(passphrase) = &self.passphrase else {
            return true;
        };
        let sent = request
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok());
        sent.and_then(|s| s.strip_prefix("Bearer ")) == Some(passphrase.as_str())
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
        if !self.admits(&request) {
            self.counters.rejected.fetch_add(1, Ordering::Relaxed);
            return Status::unauthenticated(UNAUTHENTICATED).into_http();
        }

        match path.as_str() {
            wire::TELEMETRY_STREAM_PATH => {
                let inner = Arc::clone(&self);
                let service = tower::service_fn(move |_: Request<Bytes>| {
                    let stream = inner.client_stream();
                    async move { Ok::<_, Status>(Response::new(stream)) }
                });
                Grpc::new(RawCodec).server_streaming(service, request).await
            }
            wire::TRIGGER_GAME_ACTION_PATH => {
                let inner = Arc::clone(&self);
                let service = tower::service_fn(move |call: Request<TriggerGameActionRequest>| {
                    let call = call.into_inner();
                    inner.log_trigger(&call);
                    async move {
                        Ok::<_, Status>(Response::new(TriggerGameActionResponse {
                            status: TriggerGameActionStatus::Ok.into(),
                            message: "Replay: logged, not sent to a game.".to_owned(),
                        }))
                    }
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

    fn client_stream(&self) -> FrameStream {
        self.counters.streams_opened.fetch_add(1, Ordering::Relaxed);
        let guard = ClientGuard::new(Arc::clone(&self.counters));
        let counters = Arc::clone(&self.counters);
        let mut first = true;
        let stream = BroadcastStream::new(self.bus.subscribe()).filter_map(move |item| {
            let _ = &guard; // The stream owns the guard: the client count drops with it.
            match item {
                Ok(emitted) => {
                    counters.frames_sent.fetch_add(1, Ordering::Relaxed);
                    // A client that just joined gets the state it missed, once.
                    let bytes = if std::mem::take(&mut first) {
                        emitted.primed
                    } else {
                        emitted.bytes
                    };
                    Some(Ok(bytes))
                }
                // A slow client skips frames, as it would with the game.
                Err(_lagged) => None,
            }
        });
        Box::pin(stream)
    }

    fn log_trigger(&self, call: &TriggerGameActionRequest) {
        let unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        if let Ok(mut log) = self.counters.triggers.lock() {
            if log.len() == TRIGGER_LOG_LEN {
                log.pop_front();
            }
            log.push_back(TriggerCall {
                unix_ms,
                action_name: call.action_name.clone(),
                hold_ms: call.hold_ms,
            });
        }
    }
}

struct ClientGuard(Arc<Counters>);

impl ClientGuard {
    fn new(counters: Arc<Counters>) -> Self {
        counters.clients.fetch_add(1, Ordering::Relaxed);
        Self(counters)
    }
}

impl Drop for ClientGuard {
    fn drop(&mut self) {
        self.0.clients.fetch_sub(1, Ordering::Relaxed);
    }
}
