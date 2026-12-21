//! Replays a recording through a stand-in for the game's telemetry service.
//!
//! - [`Bus`] carries the frames being played to every connected client. It outlives players, so
//!   the server keeps running when you open another recording.
//! - [`Player`] is the playback clock: play, pause, seek, step, speed and loop. All clients
//!   share its playhead. While paused it sends the current frame again every
//!   [`IDLE_INTERVAL`], as the game keeps streaming while nothing changes.
//! - [`ReplayServer`] serves `GameTelemetryService` on a TCP address, sending the recorded bytes
//!   unchanged. It checks the passphrase like the game, answers `ListTriggerableActions` with the
//!   recorded list, and logs `TriggerGameAction` calls without forwarding them anywhere.

mod player;
mod server;

pub use player::{Bus, Command, PlayState, Player, IDLE_INTERVAL, MAX_GAP};
pub use server::{ReplayServer, ServerError, ServerOptions, ServerStats, TriggerCall};
