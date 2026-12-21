//! Finding the next frame where the readings change.

use bb_format::Frame;

use crate::{all_readings, ContractSources};

/// The readings of frame `index` as (id, text), contract included, without the ignored ids.
fn snapshot(
    frames: &[Frame],
    contracts: &ContractSources,
    index: usize,
    ignore: &[String],
) -> Option<Vec<(&'static str, String)>> {
    let frame = contracts.frame(frames, index)?;
    Some(
        all_readings(&frame)
            .into_iter()
            .filter(|r| !ignore.iter().any(|i| i == r.id))
            .map(|r| (r.id, r.text))
            .collect(),
    )
}

/// The next frame after `from` (or, with `forward` false, the last one before it) whose readings
/// (catalog and contract) differ from the frame before it: a value changed, appeared or went
/// away. Ids in `ignore` don't count. Frames that don't decode are skipped.
pub fn find_change(
    frames: &[Frame],
    contracts: &ContractSources,
    from: usize,
    forward: bool,
    ignore: &[String],
) -> Option<usize> {
    let snap = |i| snapshot(frames, contracts, i, ignore);
    if from >= frames.len() {
        return None;
    }
    if forward {
        let mut previous = snap(from)?;
        for i in from + 1..frames.len() {
            let Some(now) = snap(i) else { continue };
            if now != previous {
                return Some(i);
            }
            previous = now;
        }
        None
    } else {
        let mut later = snap(from.checked_sub(1)?)?;
        for i in (1..from).rev() {
            let Some(earlier) = snap(i - 1) else { continue };
            if earlier != later {
                return Some(i);
            }
            later = earlier;
        }
        None
    }
}

/// Every frame whose readings (catalog and contract) differ from the frame before it, as
/// [`find_change`] finds them, plus every frame that carries game events: the frames a replay
/// that skips idle stretches must not skip. Ascending. Ids in `ignore` don't count.
pub fn change_frames(frames: &[Frame], contracts: &ContractSources, ignore: &[String]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut previous = None;
    for i in 0..frames.len() {
        let Some(frame) = contracts.frame(frames, i) else { continue };
        let has_events = frame.events.as_ref().is_some_and(|e| !e.events.is_empty());
        let now: Vec<(&'static str, String)> = all_readings(&frame)
            .into_iter()
            .filter(|r| !ignore.iter().any(|x| x == r.id))
            .map(|r| (r.id, r.text))
            .collect();
        let changed = previous.as_ref().is_some_and(|p| *p != now);
        if i > 0 && (changed || has_events) {
            out.push(i);
        }
        previous = Some(now);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use prost::Message;
    use sc_telemetry_mock::sample_frames;
    use sc_telemetry_proto::v1::{ActorContract, ContractDetails, ContractObjective};

    /// Ten identical frames, except: a contract tracked from 2 (details only in 2 and 7, where
    /// the objective changes) and a higher heart rate in 4 and 5.
    fn frames() -> Vec<Frame> {
        let base = sample_frames(1).remove(0);
        (0..10)
            .map(|i| {
                let mut f = base.clone();
                f.actor.as_mut().unwrap().vitals.as_mut().unwrap().heart_rate =
                    if (4..6).contains(&i) { 90.0 } else { 60.0 };
                if i >= 2 {
                    let details = |objective: &str| ContractDetails {
                        title: "Deliver boxes".into(),
                        current_objective: Some(ContractObjective { text: objective.into() }),
                        objectives_total: 2,
                        ..ContractDetails::default()
                    };
                    let state = f.actor.as_mut().unwrap().state.get_or_insert_with(Default::default);
                    state.tracked_contract = Some(ActorContract {
                        revision: if i < 7 { 1 } else { 2 },
                        details: match i {
                            2 => Some(details("Pick up")),
                            7 => Some(details("Drop off")),
                            _ => None,
                        },
                    });
                }
                Frame::new(i * 100_000, Bytes::from(f.encode_to_vec()))
            })
            .collect()
    }

    #[test]
    fn steps_through_changes_with_contract_details_kept() {
        let frames = frames();
        let contracts = ContractSources::build(&frames);
        let next = |from| find_change(&frames, &contracts, from, true, &[]);
        let prev = |from| find_change(&frames, &contracts, from, false, &[]);
        // 2 contract appears, 3 nothing (details kept), 4 and 6 heart rate, 7 objective.
        assert_eq!(next(0), Some(2));
        assert_eq!(next(2), Some(4));
        assert_eq!(next(4), Some(6));
        assert_eq!(next(6), Some(7));
        assert_eq!(next(7), None);
        assert_eq!(prev(9), Some(7));
        assert_eq!(prev(7), Some(6));
        assert_eq!(prev(4), Some(2));
        assert_eq!(prev(2), None);

        let shown = all_readings(&contracts.frame(&frames, 8).unwrap());
        let objective = shown.iter().find(|r| r.id == "contract.objective").unwrap();
        assert_eq!(objective.text, "Drop off", "frame 8 shows the details sent in 7");
    }

    #[test]
    fn ignored_fields_dont_count() {
        let frames = frames();
        let contracts = ContractSources::build(&frames);
        let heart: Vec<String> = {
            let a = all_readings(&contracts.frame(&frames, 3).unwrap());
            let b = all_readings(&contracts.frame(&frames, 4).unwrap());
            b.iter().filter(|r| !a.contains(r)).map(|r| r.id.to_owned()).collect()
        };
        assert!(!heart.is_empty());
        assert_eq!(find_change(&frames, &contracts, 2, true, &heart), Some(7));
        assert_eq!(change_frames(&frames, &contracts, &heart), vec![2, 7]);
    }

    #[test]
    fn change_frames_match_find_change_and_include_events() {
        use sc_telemetry_proto::v1::{EventsFrame, GameEvent, TelemetryStreamResponse};
        let mut frames = frames();
        let contracts = ContractSources::build(&frames);
        assert_eq!(change_frames(&frames, &contracts, &[]), vec![2, 4, 6, 7]);

        // An event in frame 9 makes it a change, though no reading differs.
        let mut f = TelemetryStreamResponse::decode(frames[9].bytes.as_ref()).unwrap();
        f.events = Some(EventsFrame {
            events: vec![GameEvent::default()],
        });
        frames[9] = Frame::new(frames[9].t_us, Bytes::from(f.encode_to_vec()));
        let contracts = ContractSources::build(&frames);
        assert_eq!(change_frames(&frames, &contracts, &[]), vec![2, 4, 6, 7, 9]);
    }
}
