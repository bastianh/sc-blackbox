//! What a client that joins mid-recording would have missed.
//!
//! The game sends `ActorContract.details` only when the revision changes. A client that starts
//! receiving after that frame (after a seek, a loop, or a late connect) sees a revision with no
//! details. [`Priming`] knows, for each frame, the details that a client watching from the start
//! would hold, so the replay can hand them over once.

use std::sync::Arc;

use bb_format::Frame;
use prost::Message;
use sc_telemetry_client::ContractLatch;
use sc_telemetry_proto::v1::{ContractDetails, TelemetryStreamResponse};

/// The details to append to a frame: the frame's revision and the latched details for it.
pub type ContractPrime = (u32, Arc<ContractDetails>);

#[derive(Debug, Default)]
pub struct Priming {
    /// For each frame: the details to append when a client joins at that frame, if any.
    contract: Vec<Option<ContractPrime>>,
}

impl Priming {
    /// Folds the frames in order, as a client watching from the start would.
    pub fn build(frames: &[Frame]) -> Self {
        let mut latch = ContractLatch::default();
        let contract = frames
            .iter()
            .map(|frame| {
                let decoded = TelemetryStreamResponse::decode(frame.bytes.as_ref()).ok()?;
                latch.absorb(&decoded);
                let carried = decoded
                    .actor
                    .as_ref()?
                    .state
                    .as_ref()?
                    .tracked_contract
                    .as_ref()?;
                if carried.details.is_some() {
                    return None; // the frame brings its own
                }
                let kept = latch.current()?;
                if kept.pending() {
                    return None; // the game hasn't sent this revision's details yet
                }
                Some((kept.revision, Arc::clone(kept.details.as_ref()?)))
            })
            .collect();
        Self { contract }
    }

    /// The details a client joining at `index` needs, if any.
    pub fn contract_at(&self, index: usize) -> Option<&ContractPrime> {
        self.contract.get(index)?.as_ref()
    }

    /// How many frames would get details appended.
    pub fn primed_frames(&self) -> usize {
        self.contract.iter().filter(|c| c.is_some()).count()
    }
}
