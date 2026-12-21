use std::time::Duration;

use bb_format::{bookmarks::source, Meta, Recording, Writer};
use bb_record::{LinkState, RecordOptions, Recorder};
use bb_rules::RuleSet;
use prost::Message;
use sc_telemetry_mock::{sample_frames, MockServer};
use sc_telemetry_proto::v1::{
    game_event::GameEventType, ActorContract, ActorState, ContractDetails, EventsFrame, GameEvent,
    TelemetryStreamResponse,
};

fn temp_path(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("bb-recorder-{}-{name}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    path
}

#[tokio::test]
async fn rules_and_hotkeys_bookmark_a_live_recording() {
    let frames = sample_frames(30).into_iter().enumerate().map(|(i, mut f)| {
        if i == 5 {
            f.events = Some(EventsFrame {
                events: vec![GameEvent {
                    r#type: GameEventType::ActorDead.into(),
                }],
            });
        }
        f
    });
    let mock = MockServer::builder()
        .frames(frames)
        .interval(Duration::from_millis(3))
        .start()
        .await; // freezes on the last frame: an endless stream

    let path = temp_path("live.bbrec");
    let rules = RuleSet::parse("[[rule]]\nname = \"Died\"\nevent = \"ACTOR_DEAD\"").unwrap();
    let recorder = Recorder::start(
        RecordOptions {
            addr: mock.addr().to_string(),
            reconnect: true,
            rules: Some(rules),
            ..RecordOptions::default()
        },
        Some(Writer::create(&path, &Meta::new()).unwrap()),
    );
    let mut stats = recorder.watch();
    stats.wait_for(|s| s.frames >= 40).await.unwrap();
    let point = recorder.bookmark("  ");
    assert_eq!(point.label, "Bookmark");
    assert!(recorder.toggle_range("Fight").is_none(), "the first press opens the range");
    assert!(recorder.stats().range_open_since_us.is_some());
    tokio::time::sleep(Duration::from_millis(30)).await;
    let range = recorder.toggle_range("ignored").expect("the second press closes it");
    assert_eq!(range.label, "Fight");
    assert!(range.t_end_us.unwrap() >= range.t_start_us + 20_000);
    recorder.toggle_range(""); // left open: stop closes it
    assert_eq!(recorder.stats().bookmarks, 3, "Died, the point and the range");

    let summary = recorder.stop().await.unwrap().expect("a file was written");
    assert!(summary.frames >= 40);
    let rec = Recording::open(&path).unwrap();
    let marks: Vec<(&str, &str)> = rec
        .bookmarks
        .iter()
        .map(|b| (b.label.as_str(), b.source.as_str()))
        .collect();
    assert_eq!(
        marks,
        [
            ("Died", "rule:Died"),
            ("Bookmark", source::HOTKEY),
            ("Fight", source::HOTKEY),
            ("Range", source::HOTKEY)
        ]
    );
    let died = &rec.bookmarks[0];
    assert_eq!(died.t_start_us, rec.frames[5].t_us, "the rule marks the frame with the event");
    std::fs::remove_file(&path).ok();
}

#[tokio::test]
async fn instant_replay_keeps_the_window_and_saves_it_primed() {
    // Contract details come only with the first frame, which falls out of the window.
    let frames = sample_frames(60).into_iter().enumerate().map(|(i, mut f)| {
        f.actor.as_mut().unwrap().state = Some(ActorState {
            tracked_contract: Some(ActorContract {
                revision: 7,
                details: (i == 0).then(ContractDetails::default),
            }),
            ..ActorState::default()
        });
        f
    });
    let mock = MockServer::builder()
        .frames(frames)
        .interval(Duration::from_millis(4))
        .end_stream()
        .start()
        .await;

    let recorder = Recorder::start(
        RecordOptions {
            addr: mock.addr().to_string(),
            reconnect: false,
            replay_window: Some(Duration::from_millis(60)),
            ..RecordOptions::default()
        },
        None,
    );
    let mut stats = recorder.watch();
    stats.wait_for(|s| s.state == LinkState::Stopped).await.unwrap();
    let snapshot = recorder.replay().expect("a buffer");
    assert!(snapshot.frame_count() > 3 && snapshot.frame_count() < 60, "{}", snapshot.frame_count());
    assert!(snapshot.duration_us() <= 60_000);
    assert!(recorder.stats().replay_us <= 60_000);

    let path = temp_path("replay.bbrec");
    let summary = snapshot.save(&path, &Meta::new().with("note", "clip")).unwrap();
    assert_eq!(summary.frames as usize, snapshot.frame_count());
    let rec = Recording::open(&path).unwrap();
    assert_eq!(rec.frames[0].t_us, 0, "the clip starts at 0");
    assert_eq!(rec.meta.get("instant_replay"), Some("1"));
    assert_eq!(rec.meta.get("primed_first_frame"), Some("1"));
    let first = TelemetryStreamResponse::decode(rec.frames[0].bytes.as_ref()).unwrap();
    let contract = first.actor.unwrap().state.unwrap().tracked_contract.unwrap();
    assert_eq!(contract.revision, 7);
    assert!(contract.details.is_some(), "the first frame carries the details it would miss");
    let second = TelemetryStreamResponse::decode(rec.frames[1].bytes.as_ref()).unwrap();
    assert!(second.actor.unwrap().state.unwrap().tracked_contract.unwrap().details.is_none());

    assert!(recorder.stop().await.unwrap().is_none(), "no file without a writer");
    std::fs::remove_file(&path).ok();
}
