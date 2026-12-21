use std::{sync::Arc, time::Duration};

use bb_format::Frame;
use bytes::Bytes;
use serde::Serialize;
use tokio::{
    sync::{broadcast, mpsc, watch},
    task::JoinHandle,
    time::{sleep_until, Instant},
};

/// While paused, or stopped at the end, the current frame goes out again this often: the game's
/// default stream interval.
pub const IDLE_INTERVAL: Duration = Duration::from_millis(50);

/// The longest wait between two frames at speed 1. Longer gaps in a recording, such as a
/// disconnect, play as this.
pub const MAX_GAP: Duration = Duration::from_secs(1);

/// Carries the frames being played to every client of the server.
#[derive(Clone, Debug)]
pub struct Bus(broadcast::Sender<Bytes>);

impl Bus {
    pub fn new() -> Self {
        Self(broadcast::channel(256).0)
    }

    /// A receiver of the frames sent from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<Bytes> {
        self.0.subscribe()
    }

    fn send(&self, bytes: Bytes) {
        // No receivers is not an error: nobody is connected yet.
        let _ = self.0.send(bytes);
    }
}

impl Default for Bus {
    fn default() -> Self {
        Self::new()
    }
}

/// The playhead, published after every change and every frame sent.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct PlayState {
    pub index: usize,
    pub frame_count: usize,
    pub t_us: u64,
    pub duration_us: u64,
    pub playing: bool,
    pub speed: f64,
    pub looping: bool,
    /// Frames sent on the bus since the player started, including idle repeats.
    pub frames_sent: u64,
}

/// A change to the playhead.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Play,
    Pause,
    /// Go to this frame index (clamped).
    Seek(usize),
    /// Go to the last frame received at or before this time.
    SeekTime(u64),
    /// Pause and move by this many frames.
    Step(i64),
    /// Playback speed, from 0.01 to 100.
    Speed(f64),
    Loop(bool),
}

/// The playback clock of one recording. Dropping it stops the clock.
pub struct Player {
    commands: mpsc::UnboundedSender<Command>,
    state: watch::Receiver<PlayState>,
    task: JoinHandle<()>,
}

impl Player {
    /// Starts a paused clock at frame 0 that sends `frames` on `bus`. Must run in a Tokio runtime.
    pub fn spawn(frames: Arc<Vec<Frame>>, bus: Bus) -> Self {
        let (commands, rx) = mpsc::unbounded_channel();
        let initial = PlayState {
            frame_count: frames.len(),
            duration_us: frames.last().map_or(0, |f| f.t_us),
            speed: 1.0,
            ..PlayState::default()
        };
        let (state_tx, state) = watch::channel(initial.clone());
        let task = tokio::spawn(clock(frames, bus, rx, state_tx, initial));
        Self {
            commands,
            state,
            task,
        }
    }

    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    pub fn state(&self) -> PlayState {
        self.state.borrow().clone()
    }

    /// A receiver that sees every published state.
    pub fn watch(&self) -> watch::Receiver<PlayState> {
        self.state.clone()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn clock(
    frames: Arc<Vec<Frame>>,
    bus: Bus,
    mut commands: mpsc::UnboundedReceiver<Command>,
    state_tx: watch::Sender<PlayState>,
    mut s: PlayState,
) {
    if frames.is_empty() {
        // Nothing to send: keep answering commands so callers never block.
        while commands.recv().await.is_some() {}
        return;
    }
    let last = frames.len() - 1;
    // Whether frames[s.index] went out since the playhead last moved.
    let mut sent_current = false;
    let mut deadline = Instant::now();

    let gap = |index: usize, speed: f64| -> Duration {
        let next = if index < last { index + 1 } else { index };
        let us = frames[next].t_us.saturating_sub(frames[index].t_us);
        let real = Duration::from_micros(us).min(MAX_GAP);
        real.div_f64(speed.max(0.01))
    };

    loop {
        tokio::select! {
            _ = sleep_until(deadline) => {
                if s.playing && sent_current {
                    if s.index < last {
                        s.index += 1;
                    } else if s.looping {
                        s.index = 0;
                    } else {
                        s.playing = false;
                    }
                }
                bus.send(frames[s.index].bytes.clone());
                sent_current = true;
                s.frames_sent += 1;
                s.t_us = frames[s.index].t_us;
                // Loop back without waiting out the gap to frame 0.
                let wait = if !s.playing {
                    IDLE_INTERVAL
                } else if s.index == last {
                    if s.looping { IDLE_INTERVAL.div_f64(s.speed.max(0.01)) } else { IDLE_INTERVAL }
                } else {
                    gap(s.index, s.speed)
                };
                deadline = Instant::now() + wait;
                state_tx.send_replace(s.clone());
            }
            command = commands.recv() => {
                let Some(command) = command else { return };
                match command {
                    Command::Play => {
                        if !s.playing {
                            s.playing = true;
                            if s.index == last && !s.looping {
                                s.index = 0;
                                sent_current = false;
                                deadline = Instant::now();
                            } else if sent_current {
                                deadline = Instant::now() + gap(s.index, s.speed);
                            }
                        }
                    }
                    Command::Pause => {
                        s.playing = false;
                        deadline = Instant::now() + IDLE_INTERVAL;
                    }
                    Command::Seek(index) => {
                        s.index = index.min(last);
                        sent_current = false;
                        deadline = Instant::now();
                    }
                    Command::SeekTime(t_us) => {
                        s.index = frames.partition_point(|f| f.t_us <= t_us).saturating_sub(1);
                        sent_current = false;
                        deadline = Instant::now();
                    }
                    Command::Step(delta) => {
                        s.playing = false;
                        s.index = (s.index as i64 + delta).clamp(0, last as i64) as usize;
                        sent_current = false;
                        deadline = Instant::now();
                    }
                    Command::Speed(speed) => {
                        s.speed = speed.clamp(0.01, 100.0);
                    }
                    Command::Loop(looping) => {
                        s.looping = looping;
                    }
                }
                s.t_us = frames[s.index].t_us;
                state_tx.send_replace(s.clone());
            }
        }
    }
}
