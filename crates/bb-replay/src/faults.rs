//! Faults the replay can inject, so a client's error handling can be tried without the game.

use std::{
    collections::{HashMap, HashSet},
    io,
    net::SocketAddr,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, PoisonError,
    },
    task::{Context, Poll, Waker},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
};
use tonic::transport::server::Connected;

/// Something that happens once, now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Fault {
    /// Drop every connection at once, like a game crash.
    Disconnect,
    /// Drop every connection and close new ones at once for this long, like a game restart.
    Outage { ms: u64 },
    /// End every open stream normally (status OK).
    EndStreams,
    /// Send no frames for this long, like a game hitch. Frames in between are lost.
    Stall { ms: u64 },
    /// Send each client one frame that doesn't decode.
    CorruptFrame,
    /// The player made a new passphrase: open streams end with `UNAUTHENTICATED`, and only the
    /// new passphrase works from now on.
    RegeneratePassphrase { passphrase: String },
    /// Answer every call with `RESOURCE_EXHAUSTED` for a second, as after a burst of wrong
    /// passphrases.
    Lockout,
    /// Drop one client's connection.
    Kick { client: u64 },
}

impl Fault {
    /// Reads a fault as typed on the command line: `disconnect`, `outage 5s`, `end`,
    /// `stall 2000`, `corrupt`, `regen <passphrase>`, `lockout`, `kick <client>`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut words = text.split_whitespace();
        let name = words.next().unwrap_or_default();
        let arg = words.next();
        let duration = |arg: Option<&str>| {
            arg.and_then(parse_ms)
                .ok_or_else(|| format!("{name} needs a duration, such as 2000, 2000ms or 2s"))
        };
        Ok(match name {
            "disconnect" => Self::Disconnect,
            "outage" => Self::Outage { ms: duration(arg)? },
            "end" => Self::EndStreams,
            "stall" => Self::Stall { ms: duration(arg)? },
            "corrupt" => Self::CorruptFrame,
            "regen" => Self::RegeneratePassphrase {
                passphrase: arg.ok_or("regen needs the new passphrase")?.to_owned(),
            },
            "lockout" => Self::Lockout,
            "kick" => Self::Kick {
                client: arg
                    .and_then(|a| a.parse().ok())
                    .ok_or("kick needs a client number")?,
            },
            other => {
                return Err(format!(
                    "unknown fault {other:?}: disconnect, outage <time>, end, stall <time>, corrupt, regen <passphrase>, lockout, kick <client>"
                ))
            }
        })
    }
}

/// Milliseconds from `2000`, `2000ms`, `2s` or `1.5s`.
pub fn parse_ms(text: &str) -> Option<u64> {
    if let Some(ms) = text.strip_suffix("ms") {
        ms.parse().ok()
    } else if let Some(s) = text.strip_suffix('s') {
        s.parse::<f64>().ok().filter(|s| *s >= 0.0).map(|s| (s * 1000.0) as u64)
    } else {
        text.parse().ok()
    }
}

/// Conditions that last until changed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Conditions {
    /// Each frame is lost for each client with this chance, 0 to 100.
    pub drop_percent: f64,
    /// Each frame is held back by up to this long. Frames keep their order.
    pub jitter_ms: u32,
    /// Every call fails with `UNAVAILABLE`, as before the player has made a passphrase.
    pub no_passphrase_yet: bool,
}

/// A frame no client can decode: field 1 claims more bytes than follow.
pub(crate) fn corrupt_frame() -> bytes::Bytes {
    bytes::Bytes::from_static(&[0x0a, 0xff, 0xff, 0xff, 0x0f, 0x01])
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Drops connections on demand, and refuses them during an outage.
#[derive(Default)]
pub(crate) struct KillSwitch {
    generation: AtomicU64,
    next_conn: AtomicU64,
    killed: Mutex<HashSet<u64>>,
    wakers: Mutex<HashMap<u64, Waker>>,
    closed_until: Mutex<Option<Instant>>,
}

impl KillSwitch {
    pub fn kill_all(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        for waker in lock(&self.wakers).values() {
            waker.wake_by_ref();
        }
    }

    pub fn kill(&self, conn: u64) {
        lock(&self.killed).insert(conn);
        if let Some(waker) = lock(&self.wakers).get(&conn) {
            waker.wake_by_ref();
        }
    }

    pub fn close_for(&self, duration: Duration) {
        *lock(&self.closed_until) = Some(Instant::now() + duration);
    }

    pub fn is_closed(&self) -> bool {
        lock(&self.closed_until).is_some_and(|t| t > Instant::now())
    }

    pub fn wrap(self: &Arc<Self>, tcp: TcpStream) -> KillableIo {
        KillableIo {
            remote: tcp.peer_addr().ok(),
            inner: tcp,
            generation: self.generation.load(Ordering::SeqCst),
            conn: self.next_conn.fetch_add(1, Ordering::Relaxed) + 1,
            switch: Arc::clone(self),
        }
    }
}

/// What the server knows about the connection a call came on.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ConnInfo {
    pub remote: Option<SocketAddr>,
    pub conn: u64,
}

/// A TCP connection the kill switch can drop. Reads and writes fail once it's killed.
pub(crate) struct KillableIo {
    inner: TcpStream,
    remote: Option<SocketAddr>,
    generation: u64,
    conn: u64,
    switch: Arc<KillSwitch>,
}

impl KillableIo {
    fn check(&self) -> io::Result<()> {
        let dead = self.switch.generation.load(Ordering::SeqCst) != self.generation
            || lock(&self.switch.killed).contains(&self.conn);
        if dead {
            Err(io::Error::new(io::ErrorKind::ConnectionReset, "replay: connection dropped"))
        } else {
            Ok(())
        }
    }
}

impl Drop for KillableIo {
    fn drop(&mut self) {
        lock(&self.switch.wakers).remove(&self.conn);
        lock(&self.switch.killed).remove(&self.conn);
    }
}

impl Connected for KillableIo {
    type ConnectInfo = ConnInfo;

    fn connect_info(&self) -> ConnInfo {
        ConnInfo {
            remote: self.remote,
            conn: self.conn,
        }
    }
}

impl AsyncRead for KillableIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.check()?;
        // An idle connection waits here; a kill must wake it.
        {
            let mut wakers = lock(&self.switch.wakers);
            match wakers.get(&self.conn) {
                Some(w) if w.will_wake(cx.waker()) => {}
                _ => {
                    wakers.insert(self.conn, cx.waker().clone());
                }
            }
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for KillableIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.check()?;
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.check()?;
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.check()?;
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// A small, fast random source for drops and jitter. Not for anything that needs real randomness.
pub(crate) struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    /// A number in `[0, 1)`.
    pub fn next_f64(&mut self) -> f64 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    }

    pub fn chance(&mut self, p: f64) -> bool {
        p > 0.0 && self.next_f64() < p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_faults_and_durations() {
        assert_eq!(Fault::parse("outage 1.5s"), Ok(Fault::Outage { ms: 1500 }));
        assert_eq!(Fault::parse("stall 300ms"), Ok(Fault::Stall { ms: 300 }));
        assert_eq!(Fault::parse("stall 300"), Ok(Fault::Stall { ms: 300 }));
        assert_eq!(Fault::parse("kick 3"), Ok(Fault::Kick { client: 3 }));
        assert!(Fault::parse("stall").is_err());
        assert!(Fault::parse("explode").is_err());
    }

    #[test]
    fn rng_is_roughly_uniform() {
        let mut rng = Rng::new(42);
        let hits = (0..10_000).filter(|_| rng.chance(0.25)).count();
        assert!((2_200..2_800).contains(&hits), "{hits}");
        assert!(!rng.chance(0.0));
    }
}
