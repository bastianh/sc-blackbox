use bb_format::{marker, Bookmark, Frame, Marker, Recording};
use bb_rules::{run, Engine, RuleSet, EXAMPLE};
use bytes::Bytes;
use prost::Message;
use sc_telemetry_mock::sample_frames;
use sc_telemetry_proto::v1::{
    game_event::GameEventType, EventsFrame, GameEvent, GameFrame, TelemetryStreamResponse, VehicleFrame,
};

/// Frames 100 ms apart, each changed by `edit(index, frame)`.
fn recording(count: usize, edit: impl Fn(usize, &mut TelemetryStreamResponse)) -> Recording {
    let frames = sample_frames(count)
        .into_iter()
        .enumerate()
        .map(|(i, mut f)| {
            edit(i, &mut f);
            Frame::new(i as u64 * 100_000, Bytes::from(f.encode_to_vec()))
        })
        .collect();
    Recording {
        frames,
        ..Recording::default()
    }
}

fn heart(f: &mut TelemetryStreamResponse, bpm: f32) {
    f.actor.as_mut().unwrap().vitals.as_mut().unwrap().heart_rate = bpm;
}

fn spans(bookmarks: &[Bookmark]) -> Vec<(u64, Option<u64>)> {
    bookmarks
        .iter()
        .map(|b| (b.t_start_us / 100_000, b.t_end_us.map(|t| t / 100_000)))
        .collect()
}

#[test]
fn the_example_file_checks_out() {
    let set = RuleSet::parse(EXAMPLE).expect("the example parses");
    assert!(set.names().contains(&"Quantum travel".to_owned()));
    assert!(!set.names().contains(&"Menu open in a vehicle".to_owned()), "disabled rules are left out");
}

#[test]
fn events_make_points_with_a_cooldown() {
    let rec = recording(10, |i, f| {
        if [2, 3, 5, 9].contains(&i) {
            f.events = Some(EventsFrame {
                events: vec![GameEvent {
                    r#type: GameEventType::ActorDead.into(),
                }],
            });
        }
    });
    let set = RuleSet::parse(
        r##"
        [[rule]]
        name = "Died"
        event = "actor_dead"
        color = "#f00"
        cooldown = "300ms"
        "##,
    )
    .unwrap();
    let hits = run(&set, &rec);
    // 2 starts it; 3 continues it (no new edge); 5 is within 300 ms of 2? no, 300 ms later: allowed.
    assert_eq!(spans(&hits), [(2, None), (5, None), (9, None)]);
    assert_eq!(hits[0].label, "Died");
    assert_eq!(hits[0].source, "rule:Died");
    assert_eq!(hits[0].color.as_deref(), Some("#f00"));
}

#[test]
fn thresholds_use_hysteresis_and_min_duration() {
    // 60, 80, 75, 69, 81, 60, 60, 90, 60, 60
    let bpm = [60.0, 80.0, 75.0, 69.0, 81.0, 60.0, 60.0, 90.0, 60.0, 60.0];
    let rec = recording(bpm.len(), |i, f| heart(f, bpm[i]));
    let set = RuleSet::parse(
        r#"
        [[rule]]
        name = "Racing"
        field = "heart_rate"
        above = 78
        hysteresis = 5
        range = true
        min_duration = "150ms"
        label = "{name} at {value}"
        "#,
    )
    .unwrap();
    let hits = run(&set, &rec);
    // On at 1 (80), stays on at 2 (75 >= 73), off at 3 (69): range 1..3. On at 4, off at 5:
    // 100 ms, too short. 7 alone: too short.
    assert_eq!(spans(&hits), [(1, Some(3))]);
    assert!(hits[0].label.starts_with("Racing at 80"), "{}", hits[0].label);
}

#[test]
fn presence_ranges_join_short_gaps_and_close_at_the_end() {
    let present = [false, true, true, false, true, true, false, false, false, true, true];
    let rec = recording(present.len(), |i, f| {
        if present[i] {
            f.vehicle = Some(VehicleFrame::default());
        }
    });
    let set = RuleSet::parse(
        r#"
        [[rule]]
        name = "Seated"
        present = "vehicle"
        range = true
        join_within = "100ms"
        "#,
    )
    .unwrap();
    // 1..3 and 4..6 join across one frame; the gap 6..9 is too long; 9.. runs to the end (10).
    assert_eq!(spans(&run(&set, &rec)), [(1, Some(6)), (9, Some(10))]);
}

#[test]
fn changes_proto_paths_and_combinations() {
    let rec = recording(8, |i, f| {
        let mut game = GameFrame {
            game_mode: if i < 4 { "SC_Default".into() } else { "EA_Arena".into() },
            menu_open: (2..5).contains(&i),
            ..GameFrame::default()
        };
        if i == 7 {
            game.game_mode = "SC_Default".into();
        }
        f.game = Some(game);
        heart(f, if i >= 3 { 100.0 } else { 60.0 });
    });
    let set = RuleSet::parse(
        r#"
        [[rule]]
        name = "Mode"
        field = "game.game_mode"
        changes = true

        [[rule]]
        name = "Menu and racing"
        range = true
        all = [{ field = "game.menu_open", equals = true }, { field = "heart_rate", above = 90 }]

        [[rule]]
        name = "Not in menu"
        range = true
        not = { field = "game.menu_open", equals = true }
        "#,
    )
    .unwrap();
    let hits = run(&set, &rec);
    let by = |name: &str| -> Vec<Bookmark> { hits.iter().filter(|b| b.source == format!("rule:{name}")).cloned().collect() };
    let mode = by("Mode");
    assert_eq!(spans(&mode), [(4, None), (7, None)]);
    assert_eq!(mode[0].label, "Mode: EA_Arena");
    assert_eq!(spans(&by("Menu and racing")), [(3, Some(5))]);
    assert_eq!(spans(&by("Not in menu")), [(0, Some(2)), (5, Some(7))]);
}

#[test]
fn enum_fields_match_by_member_name() {
    use sc_telemetry_proto::v1::{QuantumTravelState, VehicleQuantumTravel, VehicleState};
    let rec = recording(6, |i, f| {
        let state = if (2..4).contains(&i) {
            QuantumTravelState::Traveling
        } else {
            QuantumTravelState::Idle
        };
        f.vehicle = Some(VehicleFrame {
            state: Some(VehicleState {
                quantum_travel: Some(VehicleQuantumTravel {
                    state: state.into(),
                    ..Default::default()
                }),
                ..Default::default()
            }),
        });
    });
    for text in [
        r#"field = "qt_state"
           equals = "TRAVELING""#,
        r#"field = "vehicle.state.quantum_travel.state"
           equals = "traveling""#,
    ] {
        let set = RuleSet::parse(&format!("[[rule]]\nname = \"QT\"\nrange = true\n{text}")).unwrap();
        assert_eq!(spans(&run(&set, &rec)), [(2, Some(4))], "{text}");
    }
}

#[test]
fn markers_make_points_and_the_engine_runs_live() {
    let mut rec = recording(5, |_, _| {});
    rec.markers = vec![
        Marker {
            t_us: 150_000,
            kind: marker::STALL.into(),
            detail: "300 ms without a frame".into(),
        },
        Marker {
            t_us: 160_000,
            kind: marker::SEQUENCE_GAP.into(),
            detail: String::new(),
        },
    ];
    let set = RuleSet::parse(
        r#"
        [[rule]]
        name = "Stall"
        marker = "stall"
        label = "{value}"
        "#,
    )
    .unwrap();
    let hits = run(&set, &rec);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].t_start_us, 150_000);
    assert_eq!(hits[0].label, "300 ms without a frame");

    // Live: frames and markers as they come.
    let mut engine = Engine::new(&set);
    assert!(engine.frame(0, &rec.frames[0].bytes).is_empty());
    assert_eq!(engine.marker(42, "stall", "").len(), 1);
    assert!(engine.marker(43, "connected", "").is_empty());
    assert!(engine.finish(100).is_empty());
}

#[test]
fn mistakes_are_explained() {
    let error = |text: &str| RuleSet::parse(text).unwrap_err().to_string();
    let e = error("[[rule]]\nname = \"A\"\nfield = \"g_curent\"\nabove = 3");
    assert!(e.contains("Rule \"A\"") && e.contains("neither a catalog id"), "{e}");
    let e = error("[[rule]]\nname = \"A\"\nevent = \"ACTOR_DEAD\"\nmarker = \"stall\"");
    assert!(e.contains("more than one condition"), "{e}");
    let e = error("[[rule]]\nname = \"A\"\nmarker = \"stall\"\nrange = true");
    assert!(e.contains("markers make points"), "{e}");
    let e = error("[[rule]]\nname = \"A\"\nevent = \"EXPLODED\"");
    assert!(e.contains("ACTOR_DOWNED"), "{e}");
    let e = error("[[rule]]\nname = \"A\"\nfield = \"vehicle.nope\"\nequals = 1");
    assert!(e.contains("has no field \"nope\""), "{e}");
    let e = error("[[rule]]\nname = \"A\"\nevent = \"ACTOR_DEAD\"\ncolour = \"red\"");
    assert!(e.contains("colour") && e.contains("line"), "{e}");
    let e = error("[[rule]]\nname = \"A\"\nfield = \"heart_rate\"\nabove = 3\nbelow = 9");
    assert!(e.contains("exactly one"), "{e}");
    let e = error("[[rule]]\nname = \"A\"\nevent = \"ACTOR_DEAD\"\n[[rule]]\nname = \"A\"\nevent = \"ACTOR_DEAD\"");
    assert!(e.contains("same name"), "{e}");
}
