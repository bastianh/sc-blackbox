//! Replays a recording through a stand-in for the game's telemetry service.
//!
//! - [`Bus`] carries the frames being played to every connected client. It outlives players, so
//!   the server keeps running when you open another recording.
//! - [`Player`] is the playback clock: play, pause, seek, step, speed and loop, with recorded or
//!   fixed [`Timing`]. All clients share its playhead. While paused it sends the current frame
//!   again, as the game keeps streaming while nothing changes.
//! - [`HeaderMode`] keeps `sequence` rising across seek, loop and pause, as the game's does, by
//!   replacing only the header bytes. Everything else goes out as recorded, unknown fields too.
//! - Priming hands a client that joins mid-recording the contract details it missed, by
//!   appending them to its first frame (protobuf merges them in).
//! - [`ReplayServer`] serves `GameTelemetryService` on a TCP address. It checks the passphrase
//!   like the game, answers `ListTriggerableActions` with the recorded list, and answers
//!   `TriggerGameAction` by an [`ActionMode`] without forwarding anything to a game.
//! - [`Fault`] and [`Conditions`] make it misbehave like the game can: dropped connections,
//!   restarts, stalls, lost or late frames, a corrupt frame, a new passphrase, lockouts.

mod actions;
mod faults;
mod player;
mod prime;
pub mod rewrite;
mod server;

pub use actions::{ActionMode, ActionStatus, GameView, MAX_HOLD, RATE_LIMIT};
pub use faults::{parse_ms, Conditions, Fault};
pub use player::{
    Bus, Command, Emitted, HeaderMode, PlayState, Player, SkipIdle, Timing, IDLE_INTERVAL,
    MAX_GAP,
};
pub use prime::Priming;
pub use server::{ClientStats, ReplayServer, ServerError, ServerOptions, ServerStats, TriggerCall};
