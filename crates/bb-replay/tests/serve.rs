use std::{sync::Arc, time::Duration};

use bb_format::{wire, Frame};
use bb_replay::{Bus, Command, Player, ReplayServer, ServerOptions};
use bytes::Bytes;
use prost::Message;
use sc_telemetry_client::Passphrase;
use sc_telemetry_mock::{sample_frame_heart_rate, sample_frames};
use sc_telemetry_proto::v1::{
    FrameHeader, ListTriggerableActionsResponse, TelemetryStreamRequest, TelemetryStreamResponse,
    TriggerableAction,
};
use tonic::Code;

const UNKNOWN_FIELD: [u8; 3] = [0x98, 0x06, 0x01];

fn frames(count: usize) -> Arc<Vec<Frame>> {
    Arc::new(
        sample_frames(count)
            .into_iter()
            .enumerate()
            .map(|(i, mut f)| {
                f.header = Some(FrameHeader {
                    sequence: i as u64 + 1,
                    game_time_unix_ms: 0,
                });
                let mut bytes = f.encode_to_vec();
                bytes.extend_from_slice(&UNKNOWN_FIELD);
                Frame::new(i as u64 * 50_000, Bytes::from(bytes))
            })
            .collect(),
    )
}

fn actions() -> ListTriggerableActionsResponse {
    ListTriggerableActionsResponse {
        actions: vec![TriggerableAction {
            action_name: "v_toggle_landing_system".into(),
            category: "spaceship_general".into(),
            holdable: false,
        }],
    }
}

async fn start(passphrase: Option<&str>, frames: Arc<Vec<Frame>>) -> (Player, ReplayServer) {
    let bus = Bus::new();
    let player = Player::spawn(frames, bus.clone());
    let server = ReplayServer::start(
        ServerOptions {
            addr: "127.0.0.1:0".into(),
            passphrase: passphrase.map(str::to_owned),
            actions: actions(),
        },
        bus,
    )
    .await
    .expect("bind");
    (player, server)
}

#[tokio::test]
async fn the_sdk_client_receives_the_recording_in_order() {
    let (player, server) = start(Some("test"), frames(40)).await;
    let link = sc_telemetry_client::connect(
        &server.addr().to_string(),
        Passphrase::parse("test").unwrap().as_ref(),
    )
    .await
    .unwrap();
    let mut client = sc_telemetry_client::service_client(&link);
    let mut stream = client
        .telemetry_stream(TelemetryStreamRequest {})
        .await
        .unwrap()
        .into_inner();

    // Paused at frame 0: the frame repeats, like a game where nothing changes.
    let first = stream.message().await.unwrap().unwrap();
    assert_eq!(sample_frame_heart_rate(&first), Some(60.0));
    assert_eq!(server.stats().clients, 1);

    player.send(Command::Speed(20.0));
    player.send(Command::Play);
    let mut seen = vec![1u64];
    while *seen.last().unwrap() < 40 {
        let frame = tokio::time::timeout(Duration::from_secs(5), stream.message())
            .await
            .expect("frames keep coming")
            .unwrap()
            .unwrap();
        let seq = frame.header.unwrap().sequence;
        if seq != *seen.last().unwrap() {
            seen.push(seq);
        }
    }
    assert_eq!(seen, (1..=40).collect::<Vec<_>>(), "every frame, in order");
    assert!(!player.state().playing || player.state().index == 39);
    server.stop().await;
}

#[tokio::test]
async fn the_bytes_on_the_wire_are_the_recorded_bytes() {
    let recorded = frames(5);
    let (player, server) = start(None, Arc::clone(&recorded)).await;
    player.send(Command::Seek(3));

    let link = sc_telemetry_client::connect(&server.addr().to_string(), None)
        .await
        .unwrap();
    let mut grpc = tonic::client::Grpc::new(link);
    grpc.ready().await.unwrap();
    let mut stream = grpc
        .server_streaming(
            tonic::Request::new(Bytes::new()),
            http::uri::PathAndQuery::from_static(wire::TELEMETRY_STREAM_PATH),
            wire::RawCodec,
        )
        .await
        .unwrap()
        .into_inner();
    let bytes = stream.message().await.unwrap().unwrap();
    assert_eq!(bytes, recorded[3].bytes, "unknown fields included");
    assert!(bytes.ends_with(&UNKNOWN_FIELD));
    let decoded = TelemetryStreamResponse::decode(bytes).unwrap();
    assert_eq!(decoded.header.unwrap().sequence, 4);
    server.stop().await;
}

#[tokio::test]
async fn a_wrong_passphrase_is_rejected_like_the_game_does() {
    let (_player, server) = start(Some("right"), frames(3)).await;
    let link = sc_telemetry_client::connect(
        &server.addr().to_string(),
        Passphrase::parse("wrong").unwrap().as_ref(),
    )
    .await
    .unwrap();
    let mut client = sc_telemetry_client::service_client(&link);
    let error = match client.telemetry_stream(TelemetryStreamRequest {}).await {
        Err(status) => status,
        Ok(response) => response.into_inner().message().await.expect_err("rejected"),
    };
    assert_eq!(error.code(), Code::Unauthenticated);
    assert_eq!(server.stats().rejected_calls, 1);
    server.stop().await;
}

#[tokio::test]
async fn actions_come_from_the_recording_and_triggers_are_only_logged() {
    let (_player, server) = start(Some("test"), frames(3)).await;
    let link = sc_telemetry_client::connect(
        &server.addr().to_string(),
        Passphrase::parse("test").unwrap().as_ref(),
    )
    .await
    .unwrap();
    let listed = sc_telemetry_client::list_triggerable_actions(&link).await.unwrap();
    assert_eq!(listed, actions().actions);

    let status = sc_telemetry_client::trigger_game_action(&link, "v_toggle_landing_system", Some(500))
        .await
        .unwrap();
    assert_eq!(status, sc_telemetry_proto::v1::TriggerGameActionStatus::Ok);
    let triggers = server.stats().triggers;
    assert_eq!(triggers.len(), 1);
    assert_eq!(triggers[0].action_name, "v_toggle_landing_system");
    assert_eq!(triggers[0].hold_ms, Some(500));
    server.stop().await;
}

#[tokio::test]
async fn seek_step_and_loop_move_the_shared_playhead() {
    let recorded = frames(10);
    let bus = Bus::new();
    let mut rx = bus.subscribe();
    let player = Player::spawn(Arc::clone(&recorded), bus);

    let next_seq = |bytes: Bytes| TelemetryStreamResponse::decode(bytes).unwrap().header.unwrap().sequence;
    assert_eq!(next_seq(rx.recv().await.unwrap()), 1);

    player.send(Command::Seek(7));
    let mut state = player.watch();
    state.wait_for(|s| s.index == 7).await.unwrap();
    // Skip a repeat of the old frame that may already be queued.
    let mut seq = next_seq(rx.recv().await.unwrap());
    if seq == 1 {
        seq = next_seq(rx.recv().await.unwrap());
    }
    assert_eq!(seq, 8);

    player.send(Command::Step(-2));
    state.wait_for(|s| s.index == 5 && !s.playing).await.unwrap();

    player.send(Command::SeekTime(450_000));
    state.wait_for(|s| s.index == 9).await.unwrap();

    player.send(Command::Loop(true));
    player.send(Command::Speed(50.0));
    player.send(Command::Play);
    tokio::time::timeout(Duration::from_secs(5), state.wait_for(|s| s.playing && s.index < 3))
        .await
        .expect("looping wraps to the start")
        .unwrap();
}
