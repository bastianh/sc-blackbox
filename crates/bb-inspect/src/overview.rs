use std::collections::BTreeMap;

use bb_format::Frame;
use sc_field_catalog::{field, FIELDS};
use sc_telemetry_proto::v1::{game_event::GameEventType, GameState, TelemetryStreamResponse};
use serde::Serialize;

use crate::{decode, is_continuous, number};

/// A stretch of a recording, in receive time.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Span {
    pub t_start_us: u64,
    pub t_end_us: u64,
    /// For a state lane: the state during the span.
    pub label: String,
}

/// One row of the timeline.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Lane {
    pub name: String,
    /// "presence": the spans where a part of the frame exists. "state": a value per span.
    pub kind: &'static str,
    pub spans: Vec<Span>,
}

/// A game event, from `EventsFrame`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EventMark {
    pub t_us: u64,
    pub index: usize,
    pub kind: String,
}

/// A catalog field with numeric data in the recording.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FieldInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub long_label: Option<&'static str>,
    pub unit: Option<&'static str>,
    /// Lines for measurements; steps for states, bools and enums.
    pub continuous: bool,
    /// Frames with a value.
    pub samples: usize,
    /// Whether the value ever changes.
    pub varies: bool,
}

/// What a timeline needs to draw a recording.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Overview {
    pub duration_us: u64,
    pub lanes: Vec<Lane>,
    pub events: Vec<EventMark>,
    pub fields: Vec<FieldInfo>,
}

/// Builds spans from per-frame labels: equal neighbours merge, an empty label is no span.
struct SpanBuilder {
    spans: Vec<Span>,
    open: Option<(u64, String)>,
}

impl SpanBuilder {
    fn new() -> Self {
        Self {
            spans: Vec::new(),
            open: None,
        }
    }

    fn push(&mut self, t_us: u64, label: Option<String>) {
        match (&self.open, label) {
            (Some((_, open)), Some(label)) if *open == label => {}
            (_, label) => {
                self.close(t_us);
                self.open = label.map(|l| (t_us, l));
            }
        }
    }

    fn close(&mut self, t_us: u64) {
        if let Some((start, label)) = self.open.take() {
            self.spans.push(Span {
                t_start_us: start,
                t_end_us: t_us,
                label,
            });
        }
    }

    fn finish(mut self, t_us: u64) -> Vec<Span> {
        self.close(t_us);
        self.spans
    }
}

type Extract = fn(&TelemetryStreamResponse) -> Option<String>;

const PRESENCE: [(&str, Extract); 7] = [
    ("Vehicle", |f| f.vehicle.as_ref().map(|_| String::new())),
    ("Weapons", |f| f.weapons.as_ref().map(|_| String::new())),
    ("Turret", |f| f.turret.as_ref().map(|_| String::new())),
    ("Actor", |f| f.actor.as_ref().map(|_| String::new())),
    ("Force feedback", |f| f.force_feedback.as_ref().map(|_| String::new())),
    ("Debug info", |f| {
        f.game.as_ref()?.debug.as_ref().map(|_| String::new())
    }),
    ("Contract", |f| {
        let c = f.actor.as_ref()?.state.as_ref()?.tracked_contract.as_ref()?;
        (c.revision != 0).then(String::new)
    }),
];

const STATES: [(&str, Extract); 5] = [
    ("Game state", |f| {
        let state = f.game.as_ref()?.state;
        Some(
            GameState::try_from(state)
                .map(|s| s.as_str_name().trim_start_matches("GAME_STATE_").to_owned())
                .unwrap_or_else(|_| format!("state {state}")),
        )
    }),
    ("Menu", |f| f.game.as_ref()?.menu_open.then(|| "open".to_owned())),
    ("Game mode", |f| {
        Some(f.game.as_ref()?.game_mode.clone()).filter(|m| !m.is_empty())
    }),
    ("Vehicle name", |f| {
        let state = f.vehicle.as_ref()?.state.as_ref()?;
        Some(state.name.clone()).filter(|n| !n.is_empty())
    }),
    ("Location", |f| {
        let location = f.actor.as_ref()?.state.as_ref()?.location.as_ref()?;
        location.hierarchy.last().map(|l| l.display_name.clone())
    }),
];

impl Overview {
    pub fn build(frames: &[Frame]) -> Self {
        let duration_us = frames.last().map_or(0, |f| f.t_us);
        let mut presence: Vec<SpanBuilder> = PRESENCE.iter().map(|_| SpanBuilder::new()).collect();
        let mut states: Vec<SpanBuilder> = STATES.iter().map(|_| SpanBuilder::new()).collect();
        let mut events = Vec::new();
        // Per catalog field: samples, first value, whether it changed.
        let mut seen: BTreeMap<&'static str, (usize, f64, bool)> = BTreeMap::new();

        for (index, frame) in frames.iter().enumerate() {
            let Some(msg) = decode(&frame.bytes) else {
                continue;
            };
            for ((_, extract), builder) in PRESENCE.iter().zip(&mut presence) {
                builder.push(frame.t_us, extract(&msg));
            }
            for ((_, extract), builder) in STATES.iter().zip(&mut states) {
                builder.push(frame.t_us, extract(&msg));
            }
            if let Some(e) = &msg.events {
                for event in &e.events {
                    let kind = GameEventType::try_from(event.r#type)
                        .map(|t| t.as_str_name().trim_start_matches("GAME_EVENT_TYPE_").to_owned())
                        .unwrap_or_else(|_| format!("event {}", event.r#type));
                    events.push(EventMark {
                        t_us: frame.t_us,
                        index,
                        kind,
                    });
                }
            }
            for def in FIELDS {
                let Some(value) = def.read(&msg).and_then(|v| number(def, v)) else {
                    continue;
                };
                let entry = seen.entry(def.id).or_insert((0, value, false));
                entry.0 += 1;
                entry.2 |= entry.1 != value;
            }
        }

        let mut lanes: Vec<Lane> = Vec::new();
        for ((name, _), builder) in STATES.iter().zip(states) {
            let spans = builder.finish(duration_us);
            if !spans.is_empty() {
                lanes.push(Lane {
                    name: (*name).to_owned(),
                    kind: "state",
                    spans,
                });
            }
        }
        for ((name, _), builder) in PRESENCE.iter().zip(presence) {
            let spans = builder.finish(duration_us);
            if !spans.is_empty() {
                lanes.push(Lane {
                    name: (*name).to_owned(),
                    kind: "presence",
                    spans,
                });
            }
        }

        let fields = FIELDS
            .iter()
            .filter_map(|def| {
                let (samples, _, varies) = *seen.get(def.id)?;
                Some(FieldInfo {
                    id: def.id,
                    label: def.label,
                    long_label: def.long_label,
                    unit: def.unit,
                    continuous: is_continuous(def),
                    samples,
                    varies,
                })
            })
            .collect();

        Self {
            duration_us,
            lanes,
            events,
            fields,
        }
    }
}

/// Values of catalog fields over time, ready for a chart: `t` in seconds, one column per field.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Series {
    pub t: Vec<f64>,
    pub columns: Vec<Vec<Option<f64>>>,
}

/// The values of the catalog fields `ids` in every frame. With more than `max_points` frames,
/// each bucket of frames gives two points, its lowest and highest values, so spikes survive.
/// Unknown ids give empty columns.
pub fn series(frames: &[Frame], ids: &[String], max_points: usize) -> Series {
    let defs: Vec<_> = ids.iter().map(|id| field(id)).collect();
    let values = |frame: &Frame| -> Vec<Option<f64>> {
        let msg = decode(&frame.bytes);
        defs.iter()
            .map(|def| {
                let def = (*def)?;
                number(def, def.read(msg.as_ref()?)?)
            })
            .collect()
    };

    let mut out = Series {
        t: Vec::new(),
        columns: vec![Vec::new(); ids.len()],
    };
    let max_points = max_points.max(2);
    if frames.len() <= max_points {
        for frame in frames {
            out.t.push(frame.t_us as f64 / 1e6);
            for (column, value) in out.columns.iter_mut().zip(values(frame)) {
                column.push(value);
            }
        }
        return out;
    }

    let bucket = frames.len().div_ceil(max_points / 2);
    for chunk in frames.chunks(bucket) {
        let mut low = vec![None::<f64>; ids.len()];
        let mut high = vec![None::<f64>; ids.len()];
        for frame in chunk {
            for (i, value) in values(frame).into_iter().enumerate() {
                if let Some(v) = value {
                    low[i] = Some(low[i].map_or(v, |l: f64| l.min(v)));
                    high[i] = Some(high[i].map_or(v, |h: f64| h.max(v)));
                }
            }
        }
        out.t.push(chunk[0].t_us as f64 / 1e6);
        out.t.push(chunk[chunk.len() - 1].t_us as f64 / 1e6);
        for (i, column) in out.columns.iter_mut().enumerate() {
            column.push(low[i]);
            column.push(high[i]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use prost::Message;
    use sc_telemetry_mock::sample_frames;
    use sc_telemetry_proto::v1::{EventsFrame, GameEvent, GameFrame, VehicleFrame};

    fn frames() -> Vec<Frame> {
        sample_frames(10)
            .into_iter()
            .enumerate()
            .map(|(i, mut f)| {
                f.game = Some(GameFrame {
                    menu_open: (3..5).contains(&i),
                    ..GameFrame::default()
                });
                if (2..6).contains(&i) {
                    f.vehicle = Some(VehicleFrame::default());
                }
                if i == 7 {
                    f.events = Some(EventsFrame {
                        events: vec![GameEvent {
                            r#type: GameEventType::ActorDead.into(),
                        }],
                    });
                }
                Frame::new(i as u64 * 100_000, Bytes::from(f.encode_to_vec()))
            })
            .collect()
    }

    #[test]
    fn lanes_events_and_fields() {
        let overview = Overview::build(&frames());
        let vehicle = overview.lanes.iter().find(|l| l.name == "Vehicle").unwrap();
        assert_eq!(
            vehicle.spans,
            vec![Span {
                t_start_us: 200_000,
                t_end_us: 600_000,
                label: String::new()
            }]
        );
        let menu = overview.lanes.iter().find(|l| l.name == "Menu").unwrap();
        assert_eq!(menu.spans.len(), 1);
        assert_eq!(menu.spans[0].t_start_us, 300_000);
        assert_eq!(overview.events.len(), 1);
        assert_eq!(overview.events[0].kind, "ACTOR_DEAD");
        let heart = overview.fields.iter().find(|f| f.id == "heart_rate").unwrap();
        assert_eq!(heart.samples, 10);
        assert!(heart.varies);
    }

    #[test]
    fn series_keeps_every_frame_or_buckets_min_and_max() {
        let frames = frames();
        let all = series(&frames, &["heart_rate".into(), "nope".into()], 100);
        assert_eq!(all.t.len(), 10);
        assert_eq!(all.columns[0][3], Some(63.0));
        assert!(all.columns[1].iter().all(Option::is_none));

        let few = series(&frames, &["heart_rate".into()], 4);
        assert_eq!(few.t.len(), 4); // two buckets of 5, two points each
        assert_eq!(few.columns[0], vec![Some(60.0), Some(64.0), Some(65.0), Some(69.0)]);
    }
}
