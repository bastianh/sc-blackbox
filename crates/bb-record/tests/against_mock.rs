use std::time::Duration;

use bb_format::{marker, Meta, Recording, Writer};
use bb_record::{record, LinkState, RecordOptions, RecordStats};
use sc_telemetry_client::Passphrase;
use sc_telemetry_mock::{sample_frame_heart_rate, sample_frames, MockServer};
use sc_telemetry_proto::v1::TelemetryStreamResponse;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

fn temp_path(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("bb-record-{}-{name}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    path
}

#[tokio::test]
async fn records_every_frame_of_the_mock_stream() {
    let mock = MockServer::builder()
        .frames(sample_frames(60))
        .interval(Duration::from_millis(2))
        .passphrase("secret")
        .actions([("v_toggle_landing_system", "spaceship_general")])
        .end_stream()
        .start()
        .await;

    let path = temp_path("mock.bbrec");
    let writer = Writer::create(&path, &Meta::new()).unwrap();
    let (stats_tx, stats_rx) = watch::channel(RecordStats::default());
    let summary = record(
        RecordOptions {
            addr: mock.addr().to_string(),
            passphrase: Passphrase::parse("secret").unwrap(),
            reconnect: false,
            ..RecordOptions::default()
        },
        writer,
        CancellationToken::new(),
        stats_tx,
    )
    .await
    .expect("record");

    assert_eq!(summary.frames, 60);
    assert_eq!(stats_rx.borrow().state, LinkState::Stopped);

    let rec = Recording::open(&path).unwrap();
    let rates: Vec<f32> = rec
        .frames
        .iter()
        .map(|f| {
            let decoded: TelemetryStreamResponse = prost::Message::decode(f.bytes.as_ref()).unwrap();
            sample_frame_heart_rate(&decoded).unwrap()
        })
        .collect();
    let expected: Vec<f32> = (0..60).map(|i| 60.0 + i as f32).collect();
    assert_eq!(rates, expected, "no frame may be lost or reordered");
    assert!(rec.frames.windows(2).all(|w| w[0].t_us <= w[1].t_us));
    let kinds: Vec<_> = rec.markers.iter().map(|m| m.kind.as_str()).collect();
    assert_eq!(kinds, [marker::CONNECTED, marker::DISCONNECTED]);
    assert_eq!(rec.actions.len(), 1, "the action list is snapshotted");
    std::fs::remove_file(&path).ok();
}

#[tokio::test]
async fn game_like_sequence_steps_are_normal_and_only_a_reset_is_marked() {
    // The game's sequence counts its own frames: steps of about 4 at 75 FPS.
    let mut sequences: Vec<u64> = (1..=20).map(|i| 1000 + i * 4).collect();
    sequences.extend((1..=5).map(|i| i * 4)); // the game restarted its counter
    let frames = sequences.iter().map(|&sequence| TelemetryStreamResponse {
        header: Some(sc_telemetry_proto::v1::FrameHeader {
            sequence,
            game_time_unix_ms: 0,
        }),
        ..TelemetryStreamResponse::default()
    });
    let mock = MockServer::builder()
        .frames(frames)
        .interval(Duration::from_millis(2))
        .end_stream()
        .start()
        .await;

    let path = temp_path("sequence.bbrec");
    let writer = Writer::create(&path, &Meta::new()).unwrap();
    let (stats_tx, stats_rx) = watch::channel(RecordStats::default());
    record(
        RecordOptions {
            addr: mock.addr().to_string(),
            passphrase: None,
            reconnect: false,
            ..RecordOptions::default()
        },
        writer,
        CancellationToken::new(),
        stats_tx,
    )
    .await
    .unwrap();

    assert_eq!(stats_rx.borrow().sequence_resets, 1);
    let rec = Recording::open(&path).unwrap();
    let resets: Vec<_> = rec
        .markers
        .iter()
        .filter(|m| m.kind == marker::SEQUENCE_RESET)
        .collect();
    assert_eq!(resets.len(), 1);
    assert_eq!(resets[0].detail, "1080 then 4");
    assert!(rec.markers.iter().all(|m| m.kind != marker::SEQUENCE_GAP));
    std::fs::remove_file(&path).ok();
}

#[tokio::test]
async fn a_wrong_passphrase_stops_the_recorder() {
    let mock = MockServer::builder()
        .frames(sample_frames(5))
        .passphrase("right")
        .start()
        .await;
    let path = temp_path("wrong.bbrec");
    let writer = Writer::create(&path, &Meta::new()).unwrap();
    let (stats_tx, stats_rx) = watch::channel(RecordStats::default());
    let summary = tokio::time::timeout(
        Duration::from_secs(10),
        record(
            RecordOptions {
                addr: mock.addr().to_string(),
                passphrase: Passphrase::parse("wrong").unwrap(),
                reconnect: true,
                ..RecordOptions::default()
            },
            writer,
            CancellationToken::new(),
            stats_tx,
        ),
    )
    .await
    .expect("the recorder must not retry a rejected passphrase")
    .expect("record");
    assert_eq!(summary.frames, 0);
    assert_eq!(stats_rx.borrow().state, LinkState::Unauthenticated);
    std::fs::remove_file(&path).ok();
}

#[tokio::test]
async fn stop_ends_a_live_recording() {
    let mock = MockServer::builder()
        .frames(sample_frames(3))
        .interval(Duration::from_millis(5))
        .start()
        .await; // freezes on the last frame: an endless stream
    let path = temp_path("stop.bbrec");
    let writer = Writer::create(&path, &Meta::new()).unwrap();
    let (stats_tx, mut stats_rx) = watch::channel(RecordStats::default());
    let stop = CancellationToken::new();
    let task = tokio::spawn(record(
        RecordOptions {
            addr: mock.addr().to_string(),
            passphrase: None,
            reconnect: true,
            ..RecordOptions::default()
        },
        writer,
        stop.clone(),
        stats_tx,
    ));
    stats_rx.wait_for(|s| s.frames >= 20).await.unwrap();
    stop.cancel();
    let summary = task.await.unwrap().unwrap();
    assert!(summary.frames >= 20);
    assert_eq!(Recording::open(&path).unwrap().frames.len() as u64, summary.frames);
    std::fs::remove_file(&path).ok();
}
