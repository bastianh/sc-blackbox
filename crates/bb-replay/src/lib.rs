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
//!   like the game, answers `ListTriggerableActions` with the recorded list, and logs
//!   `TriggerGameAction` calls without forwarding them anywhere.

mod player;
mod prime;
pub mod rewrite;
mod server;

pub use player::{
    Bus, Command, Emitted, HeaderMode, PlayState, Player, Timing, IDLE_INTERVAL, MAX_GAP,
};
pub use prime::Priming;
pub use server::{ReplayServer, ServerError, ServerOptions, ServerStats, TriggerCall};
