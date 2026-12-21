//! The tracked contract (mission), which the field catalog doesn't cover.
//!
//! The game sends `ActorContract.details` once per revision and leaves it out of later frames;
//! a client keeps the last details it received. [`ContractSources`] remembers, for each frame,
//! which frame carried the details that apply to it, so any frame can be shown with them.

use bb_format::Frame;
use sc_telemetry_proto::v1::{ActorContract, TelemetryStreamResponse};

use crate::{decode, readings, Reading};

fn contract(frame: &TelemetryStreamResponse) -> Option<&ActorContract> {
    frame.actor.as_ref()?.state.as_ref()?.tracked_contract.as_ref()
}

fn contract_mut(frame: &mut TelemetryStreamResponse) -> Option<&mut ActorContract> {
    frame.actor.as_mut()?.state.as_mut()?.tracked_contract.as_mut()
}

/// For each frame of a recording, the frame whose contract details apply to it.
#[derive(Clone, Debug, Default)]
pub struct ContractSources(Vec<Option<usize>>);

impl ContractSources {
    /// One pass over the frames. Details are kept while a contract is tracked, whatever its
    /// revision, as a client keeps the last details received.
    pub fn build(frames: &[Frame]) -> Self {
        let mut sources = Vec::with_capacity(frames.len());
        let mut last = None;
        for f in frames {
            let carries = decode(&f.bytes).and_then(|fr| contract(&fr).map(|c| c.details.is_some()));
            last = match carries {
                None => None,
                Some(true) => Some(sources.len()),
                Some(false) => last,
            };
            sources.push(last);
        }
        Self(sources)
    }

    /// Decodes frame `index` and fills in the contract details it left out.
    pub fn frame(&self, frames: &[Frame], index: usize) -> Option<TelemetryStreamResponse> {
        let mut frame = decode(&frames.get(index)?.bytes)?;
        let from = self.0.get(index).copied().flatten();
        if let (Some(contract), Some(from)) = (contract_mut(&mut frame), from) {
            if contract.details.is_none() && from != index {
                contract.details = decode(&frames[from].bytes)
                    .and_then(|mut f| contract_mut(&mut f).and_then(|c| c.details.take()));
            }
        }
        Some(frame)
    }
}

fn reading(id: &'static str, label: &'static str, text: String) -> Reading {
    Reading {
        id,
        label,
        long_label: None,
        text,
        number: None,
    }
}

/// Readings for the tracked contract's details, with ids under `contract.`.
pub fn contract_readings(frame: &TelemetryStreamResponse) -> Vec<Reading> {
    let Some(c) = contract(frame) else {
        return Vec::new();
    };
    let Some(d) = &c.details else {
        return vec![reading("contract.title", "Contract", "(details not received yet)".into())];
    };
    let mut out = vec![reading("contract.title", "Contract", d.title.clone())];
    if !d.giver_name.is_empty() {
        out.push(reading("contract.giver", "Contract giver", d.giver_name.clone()));
    }
    if let Some(o) = &d.current_objective {
        out.push(reading("contract.objective", "Objective", o.text.clone()));
    }
    if d.objectives_total > 0 {
        out.push(reading(
            "contract.objectives",
            "Objectives done",
            format!("{} / {}", d.objectives_completed, d.objectives_total),
        ));
    }
    if let Some(ms) = d.ends_at_unix_ms {
        out.push(reading("contract.ends_at", "Contract ends", utc(ms)));
    }
    if !d.contract_id.is_empty() {
        out.push(reading("contract.id", "Contract id", d.contract_id.clone()));
    }
    out
}

/// The catalog readings followed by the contract readings.
pub fn all_readings(frame: &TelemetryStreamResponse) -> Vec<Reading> {
    let mut out = readings(frame);
    out.extend(contract_readings(frame));
    out
}

/// "2026-12-21 14:05:09 UTC" from Unix milliseconds.
fn utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        rest / 3600,
        (rest / 60) % 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn utc_formats_unix_milliseconds() {
        assert_eq!(super::utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(super::utc(1_797_858_544_991), "2026-12-21 13:09:04 UTC");
    }
}
