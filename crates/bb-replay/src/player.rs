use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use bb_format::Frame;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use tokio::{
    sync::{broadcast, mpsc, watch},
    task::JoinHandle,
    time::{sleep_until, Instant},
};

use crate::{prime::Priming, rewrite};

/// While paused, or stopped at the end, the current frame goes out again this often in
/// [`Timing::Recorded`]: the game's default stream interval.
pub const IDLE_INTERVAL: Duration = Duration::from_millis(50);

/// The longest wait between two frames at speed 1 in [`Timing::Recorded`]. Longer gaps in a
/// recording, such as a disconnect, play as this.
pub const MAX_GAP: Duration = Duration::from_secs(1);

/// How far the clock may fall behind before it stops catching up.
const MAX_CATCH_UP: Duration = Duration::from_millis(100);

/// One frame as it goes to clients.
#[derive(Clone, Debug)]
pub struct Emitted {
    /// What every connected client gets.
    pub bytes: Bytes,
    /// What a client that just joined gets instead: `bytes` plus the state it missed.
    pub primed: Bytes,
    /// The frame's index and receive time in the recording.
    pub index: usize,
    pub t_us: u64,
}

/// Carries the frames being played to every client of the server.
#[derive(Clone, Debug)]
pub struct Bus(broadcast::Sender<Emitted>);

impl Bus {
    pub fn new() -> Self {
        Self(broadcast::channel(256).0)
    }

    /// A receiver of the frames sent from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<Emitted> {
        self.0.subscribe()
    }

    fn send(&self, emitted: Emitted) {
        // No receivers is not an error: nobody is connected yet.
        let _ = self.0.send(emitted);
    }
}

impl Default for Bus {
    fn default() -> Self {
        Self::new()
    }
}

/// When frames go out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum Timing {
    /// With the recorded gaps between frames (each capped at [`MAX_GAP`]), divided by the speed.
    Recorded,
    /// Every this many milliseconds (at least 1), divided by the speed. 50 is the game's default.
    FixedMs(u32),
}

/// Jumping over stretches of a recording where nothing changes, while playing.
///
/// After a change (or after playback starts, seeks or loops), playing goes on for `keep` of
/// recorded time, then jumps to the frame before the next change, so clients see the stream go
/// on and then the change arrive as recorded. With no change left, it jumps to the end. Skipped
/// frames never go out; the next frame is primed, as after a seek.
#[derive(Clone, Debug, PartialEq)]
pub struct SkipIdle {
    /// The frames where something changed, ascending: the caller decides what counts.
    pub changes: Arc<[usize]>,
    /// How long to keep playing after a change before jumping, in recorded time.
    pub keep: Duration,
}

impl SkipIdle {
    /// How much recorded time playing the frames `first..=last` from start to end would skip.
    pub fn skippable_us(&self, frames: &[Frame], first: usize, last: usize) -> u64 {
        if frames.is_empty() {
            return 0;
        }
        let last = last.min(frames.len() - 1);
        if first >= last {
            return 0;
        }
        let keep = self.keep.as_micros() as u64;
        // Each stretch starts at `first` or a change, and playing jumps to the frame before the
        // next change, or to the end.
        let mut starts = vec![first];
        let mut targets = Vec::new();
        for &c in self.changes.iter().filter(|&&c| c > first && c <= last) {
            targets.push(c - 1);
            starts.push(c);
        }
        targets.push(last);
        starts
            .iter()
            .zip(&targets)
            .map(|(&a, &target)| {
                // The frame where the stretch has been quiet for `keep`.
                let i = a + frames[a..=last].partition_point(|f| f.t_us - frames[a].t_us < keep);
                if i + 1 < target {
                    frames[target].t_us - frames[i + 1].t_us
                } else {
                    0
                }
            })
            .sum()
    }
}
/// What the replay does to each frame's header.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HeaderMode {
    /// Send the recorded bytes. `sequence` jumps back on a seek or a loop, and repeats while
    /// paused.
    Original,
    /// `sequence` keeps rising across seek, loop and pause, in the recording's own steps, as the
    /// game's never goes back. `game_time_unix_ms` stays as recorded.
    Continuous,
    /// Like `Continuous`, and `game_time_unix_ms` is the current time.
    ContinuousNow,
}

/// The playhead and settings, published after every change and every frame sent.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PlayState {
    pub index: usize,
    pub frame_count: usize,
    pub t_us: u64,
    pub duration_us: u64,
    pub playing: bool,
    pub speed: f64,
    pub looping: bool,
    pub timing: Timing,
    pub header_mode: HeaderMode,
    /// Hand a joining client the contract details it missed.
    pub prime: bool,
    /// Frames that would get contract details appended when a client joins at them.
    pub primable_frames: usize,
    /// Frames sent on the bus since the player started, including idle repeats.
    pub frames_sent: u64,
    /// The `sequence` of the last frame sent, after rewriting.
    pub sent_sequence: u64,
    /// Frames to play, first and last index, when playback is limited to a range. Playing
    /// stops at its end, or starts again at its start when looping.
    pub range: Option<(usize, usize)>,
    /// The receive times of the range's first and last frames.
    pub range_us: Option<(u64, u64)>,
    /// Playing pauses when it reaches this frame (see [`Command::PlayUntil`]).
    pub stop_at: Option<usize>,
    /// While [`SkipIdle`] is on: how long playing goes on after a change, in milliseconds.
    pub skip_idle_ms: Option<u64>,
    /// Recorded time skipped over since the player started.
    pub skipped_us: u64,
}

impl Default for PlayState {
    fn default() -> Self {
        Self {
            index: 0,
            frame_count: 0,
            t_us: 0,
            duration_us: 0,
            playing: false,
            speed: 1.0,
            looping: false,
            timing: Timing::Recorded,
            header_mode: HeaderMode::Continuous,
            prime: true,
            primable_frames: 0,
            frames_sent: 0,
            sent_sequence: 0,
            range: None,
            range_us: None,
            stop_at: None,
            skip_idle_ms: None,
            skipped_us: 0,
        }
    }
}

/// A change to the playhead or the settings.
#[derive(Clone, Debug, PartialEq)]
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
    Timing(Timing),
    HeaderMode(HeaderMode),
    Prime(bool),
    /// Play only the frames received from the first to the second time (in either order), or
    /// the whole recording with `None`. Moves the playhead to the range's start if it is outside.
    Range(Option<(u64, u64)>),
    /// Play and pause on reaching this frame index. Clients see every frame on the way, unlike
    /// a seek. Any other move of the playhead, and pausing, cancels the stop.
    PlayUntil(usize),
    /// Jump over stretches where nothing changes while playing, or play every frame with `None`.
    SkipIdle(Option<SkipIdle>),
}

/// The playback clock of one recording. Dropping it stops the clock.
pub struct Player {
    commands: mpsc::UnboundedSender<Command>,
    state: watch::Receiver<PlayState>,
    task: JoinHandle<()>,
}

impl Player {
    /// Starts a paused clock at frame 0 that sends `frames` on `bus`, with the default settings:
    /// recorded timing, [`HeaderMode::Continuous`] and priming on. Must run in a Tokio runtime.
    pub fn spawn(frames: Arc<Vec<Frame>>, bus: Bus) -> Self {
        let (commands, rx) = mpsc::unbounded_channel();
        let initial = PlayState {
            frame_count: frames.len(),
            duration_us: frames.last().map_or(0, |f| f.t_us),
            ..PlayState::default()
        };
        let (state_tx, state) = watch::channel(initial.clone());
        let task = tokio::spawn(async move {
            let priming = Priming::build(&frames);
            let mut s = initial;
            s.primable_frames = priming.primed_frames();
            Clock::new(frames, priming, bus, state_tx, s).run(rx).await;
        });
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

struct Clock {
    frames: Arc<Vec<Frame>>,
    priming: Priming,
    bus: Bus,
    state_tx: watch::Sender<PlayState>,
    s: PlayState,
    /// The typical step of the recording's sequence, used where there is no recorded step.
    median_step: u64,
    /// The index of the last frame sent, if any.
    last_sent: Option<usize>,
    /// The next frame continues no earlier one: a client should get it primed.
    discontinuity: bool,
    skip: Option<SkipIdle>,
    /// Where playback last started, sought or jumped to: a quiet stretch counts from here or
    /// from the last change, whichever is later.
    quiet_from: usize,
}

impl Clock {
    fn new(
        frames: Arc<Vec<Frame>>,
        priming: Priming,
        bus: Bus,
        state_tx: watch::Sender<PlayState>,
        s: PlayState,
    ) -> Self {
        let mut steps: Vec<u64> = frames
            .windows(2)
            .filter(|w| w[0].sequence != 0 && w[1].sequence > w[0].sequence)
            .map(|w| w[1].sequence - w[0].sequence)
            .collect();
        steps.sort_unstable();
        let median_step = steps.get(steps.len() / 2).copied().unwrap_or(1).max(1);
        Self {
            frames,
            priming,
            bus,
            state_tx,
            s,
            median_step,
            last_sent: None,
            discontinuity: true,
            skip: None,
            quiet_from: 0,
        }
    }

    fn last(&self) -> usize {
        self.frames.len() - 1
    }

    /// The first frame playback goes back to.
    fn start(&self) -> usize {
        self.s.range.map_or(0, |r| r.0)
    }

    /// The frame playback stops or loops at.
    fn end(&self) -> usize {
        self.s.range.map_or(self.last(), |r| r.1)
    }

    fn index_at(&self, t_us: u64) -> usize {
        self.frames.partition_point(|f| f.t_us <= t_us).saturating_sub(1)
    }

    /// The frame to play after the current one: the next, or with [`SkipIdle`] the frame before
    /// the next change once the current stretch has been quiet for its `keep`. Never past
    /// [`Self::end`] or a pending stop.
    fn next_index(&self) -> usize {
        let i = self.s.index;
        let next = i + 1;
        let Some(skip) = &self.skip else { return next };
        let p = skip.changes.partition_point(|&c| c <= i);
        let anchor = p
            .checked_sub(1)
            .map_or(self.quiet_from, |p| skip.changes[p].max(self.quiet_from))
            .min(i);
        let quiet = self.frames[i].t_us.saturating_sub(self.frames[anchor].t_us);
        if quiet < skip.keep.as_micros() as u64 {
            return next;
        }
        let mut target = match skip.changes.get(p) {
            // Land on the frame before the change, so the change itself goes out as recorded,
            // after its recorded gap.
            Some(&change) => change - 1,
            None => usize::MAX,
        };
        target = target.min(self.end());
        if let Some(stop) = self.s.stop_at.filter(|&s| s > i) {
            target = target.min(stop);
        }
        target.max(next)
    }

    /// The wait after sending frame `index` while playing.
    fn interval(&self, index: usize) -> Duration {
        let speed = self.s.speed.max(0.01);
        match self.s.timing {
            Timing::FixedMs(ms) => Duration::from_millis(u64::from(ms.max(1))).div_f64(speed),
            Timing::Recorded => {
                if index >= self.end() {
                    // Loop back without waiting out a gap to the start.
                    return IDLE_INTERVAL.div_f64(speed);
                }
                let us = self.frames[index + 1].t_us.saturating_sub(self.frames[index].t_us);
                Duration::from_micros(us).min(MAX_GAP).div_f64(speed)
            }
        }
    }

    /// The wait between repeats while paused: the game's cadence, whatever the speed.
    fn idle(&self) -> Duration {
        match self.s.timing {
            Timing::FixedMs(ms) => Duration::from_millis(u64::from(ms.max(1))),
            Timing::Recorded => IDLE_INTERVAL,
        }
    }

    fn emit(&mut self) {
        let index = self.s.index;
        let frame = &self.frames[index];
        let base = match self.s.header_mode {
            HeaderMode::Original => {
                self.s.sent_sequence = frame.sequence;
                frame.bytes.clone()
            }
            mode => {
                let step = match self.last_sent {
                    Some(prev)
                        if !self.discontinuity
                            && index == prev + 1
                            && self.frames[prev].sequence != 0
                            && frame.sequence > self.frames[prev].sequence =>
                    {
                        frame.sequence - self.frames[prev].sequence
                    }
                    _ => self.median_step,
                };
                self.s.sent_sequence = if self.s.sent_sequence == 0 {
                    frame.sequence.max(1)
                } else {
                    self.s.sent_sequence + step
                };
                let game_time = if mode == HeaderMode::ContinuousNow {
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |d| d.as_millis() as i64)
                } else {
                    frame.game_time_unix_ms
                };
                rewrite::replace_header(&frame.bytes, self.s.sent_sequence, game_time)
                    .unwrap_or_else(|| frame.bytes.clone())
            }
        };
        let primed = self
            .s
            .prime
            .then(|| self.priming.contract_at(index))
            .flatten()
            .map(|(revision, details)| rewrite::append_contract(&base, *revision, details));
        let bytes = match (&primed, self.discontinuity) {
            (Some(primed), true) => primed.clone(),
            _ => base.clone(),
        };
        self.bus.send(Emitted {
            bytes,
            primed: primed.unwrap_or(base),
            index,
            t_us: frame.t_us,
        });
        self.last_sent = Some(index);
        self.discontinuity = false;
        self.s.frames_sent += 1;
        self.s.t_us = frame.t_us;
    }

    fn jump_to(&mut self, index: usize) {
        let index = index.min(self.last());
        // Staying put or stepping to the next frame continues the stream; anything else skips
        // frames a client may need, such as the contract details.
        let continues = self
            .last_sent
            .is_some_and(|prev| index == prev || index == prev + 1);
        self.discontinuity |= !continues;
        self.s.index = index;
        self.quiet_from = index;
    }

    async fn run(mut self, mut commands: mpsc::UnboundedReceiver<Command>) {
        if self.frames.is_empty() {
            // Nothing to send: keep answering commands so callers never block.
            while commands.recv().await.is_some() {}
            return;
        }
        // Whether frames[index] went out since the playhead last moved.
        let mut sent_current = false;
        let mut deadline = Instant::now();

        loop {
            tokio::select! {
                _ = sleep_until(deadline) => {
                    if self.s.playing && sent_current {
                        if self.s.index < self.end() {
                            let next = self.next_index();
                            if next == self.s.index + 1 {
                                self.s.index = next;
                            } else {
                                self.s.skipped_us += self.frames[next]
                                    .t_us
                                    .saturating_sub(self.frames[self.s.index + 1].t_us);
                                self.jump_to(next);
                            }
                            if self.s.stop_at == Some(self.s.index) {
                                self.s.playing = false;
                                self.s.stop_at = None;
                            }
                        } else if self.s.looping {
                            self.jump_to(self.start());
                        } else {
                            self.s.playing = false;
                        }
                    }
                    self.emit();
                    sent_current = true;
                    let wait = if self.s.playing { self.interval(self.s.index) } else { self.idle() };
                    // Count from the deadline, not from now: timers overshoot (by up to 15.6 ms
                    // on Windows), and the next frame then catches up so the average rate holds.
                    // After a longer stall, start afresh instead of sending a burst.
                    let now = Instant::now();
                    let base = if now.saturating_duration_since(deadline) < MAX_CATCH_UP {
                        deadline
                    } else {
                        now
                    };
                    deadline = base + wait;
                    self.state_tx.send_replace(self.s.clone());
                }
                command = commands.recv() => {
                    let Some(command) = command else { return };
                    if !matches!(
                        command,
                        Command::Speed(_)
                            | Command::Loop(_)
                            | Command::Timing(_)
                            | Command::HeaderMode(_)
                            | Command::Prime(_)
                            | Command::SkipIdle(_)
                    ) {
                        self.s.stop_at = None;
                    }
                    match command {
                        Command::PlayUntil(index) => {
                            let index = index.min(self.last());
                            if index > self.s.index {
                                self.s.stop_at = Some(index);
                                if !self.s.playing {
                                    self.s.playing = true;
                                    self.quiet_from = self.s.index;
                                    if sent_current {
                                        deadline = Instant::now() + self.interval(self.s.index);
                                    }
                                }
                            }
                        }
                        Command::Play => {
                            if !self.s.playing {
                                self.s.playing = true;
                                self.quiet_from = self.s.index;
                                if self.s.index >= self.end() && !self.s.looping {
                                    self.jump_to(self.start());
                                    sent_current = false;
                                    deadline = Instant::now();
                                } else if sent_current {
                                    deadline = Instant::now() + self.interval(self.s.index);
                                }
                            }
                        }
                        Command::Pause => {
                            self.s.playing = false;
                            deadline = Instant::now() + self.idle();
                        }
                        Command::Seek(index) => {
                            self.jump_to(index);
                            sent_current = false;
                            deadline = Instant::now();
                        }
                        Command::SeekTime(t_us) => {
                            self.jump_to(self.index_at(t_us));
                            sent_current = false;
                            deadline = Instant::now();
                        }
                        Command::Step(delta) => {
                            self.s.playing = false;
                            let index = (self.s.index as i64 + delta).clamp(0, self.last() as i64) as usize;
                            self.jump_to(index);
                            sent_current = false;
                            deadline = Instant::now();
                        }
                        Command::Speed(speed) => self.s.speed = speed.clamp(0.01, 100.0),
                        Command::Loop(looping) => self.s.looping = looping,
                        Command::Timing(timing) => self.s.timing = timing,
                        Command::HeaderMode(mode) => {
                            if mode == HeaderMode::Original || self.s.header_mode == HeaderMode::Original {
                                // Restart from the recorded sequence of the next frame.
                                self.s.sent_sequence = 0;
                            }
                            self.s.header_mode = mode;
                        }
                        Command::Prime(prime) => self.s.prime = prime,
                        Command::SkipIdle(skip) => {
                            self.s.skip_idle_ms = skip.as_ref().map(|s| s.keep.as_millis() as u64);
                            self.skip = skip;
                            self.quiet_from = self.s.index;
                        }
                        Command::Range(range) => {
                            self.s.range = range.map(|(a, b)| {
                                let (a, b) = (self.index_at(a.min(b)), self.index_at(a.max(b)));
                                (a, b.max(a))
                            });
                            self.s.range_us = self
                                .s
                                .range
                                .map(|(a, b)| (self.frames[a].t_us, self.frames[b].t_us));
                            if let Some((a, b)) = self.s.range {
                                if !(a..=b).contains(&self.s.index) {
                                    self.jump_to(a);
                                    sent_current = false;
                                    deadline = Instant::now();
                                }
                            }
                        }
                    }
                    self.s.t_us = self.frames[self.s.index].t_us;
                    self.state_tx.send_replace(self.s.clone());
                }
            }
        }
    }
}
