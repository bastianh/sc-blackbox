use std::{sync::Arc, time::Duration};

use bb_format::{wire, Frame};
use bb_replay::{Bus, Command, HeaderMode, Player, ReplayServer, ServerOptions, Timing};
use bytes::Bytes;
use prost::Message;
use sc_telemetry_client::Passphrase;
use sc_telemetry_mock::{sample_frame_heart_rate, sample_frames};
use sc_telemetry_proto::v1::{
    ActorContract, ActorFrame, ActorState, ContractDetails, FrameHeader,
    ListTriggerableActionsResponse, TelemetryStreamRequest, TelemetryStreamResponse,
    TriggerableAction,
};
use tonic::Code;

const UNKNOWN_FIELD: [u8; 3] = [0x98, 0x06, 0x01];

/// Frames 50 ms apart; sequence steps by 4 like the game's; heart rate 60 + index.
fn frames(count: usize) -> Arc<Vec<Frame>> {
    Arc::new(
        sample_frames(count)
            .into_iter()
            .enumerate()
            .map(|(i, mut f)| {
                f.header = Some(FrameHeader {
                    sequence: 1000 + i as u64 * 4,
                    game_time_unix_ms: 1_700_000_000_000 + i as i64 * 50,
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

async fn raw_stream(server: &ReplayServer) -> tonic::Streaming<Bytes> {
    let link = sc_telemetry_client::connect(&server.addr().to_string(), None)
        .await
        .unwrap();
    let mut grpc = tonic::client::Grpc::new(link);
    grpc.ready().await.unwrap();
    grpc.server_streaming(
        tonic::Request::new(Bytes::new()),
        http::uri::PathAndQuery::from_static(wire::TELEMETRY_STREAM_PATH),
        wire::RawCodec,
    )
    .await
    .unwrap()
    .into_inner()
}

async fn next(stream: &mut tonic::Streaming<Bytes>) -> TelemetryStreamResponse {
    let bytes = tokio::time::timeout(Duration::from_secs(5), stream.message())
        .await
        .expect("frames keep coming")
        .unwrap()
        .unwrap();
    TelemetryStreamResponse::decode(bytes).unwrap()
}

fn seq(frame: &TelemetryStreamResponse) -> u64 {
    frame.header.unwrap().sequence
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
    let mut seen = vec![60.0f32];
    while *seen.last().unwrap() < 99.0 {
        let frame = tokio::time::timeout(Duration::from_secs(5), stream.message())
            .await
            .expect("frames keep coming")
            .unwrap()
            .unwrap();
        let rate = sample_frame_heart_rate(&frame).unwrap();
        if rate != *seen.last().unwrap() {
            seen.push(rate);
        }
    }
    let expected: Vec<f32> = (0..40).map(|i| 60.0 + i as f32).collect();
    assert_eq!(seen, expected, "every frame, in order");
    server.stop().await;
}

#[tokio::test]
async fn original_mode_sends_the_recorded_bytes() {
    let recorded = frames(5);
    let (player, server) = start(None, Arc::clone(&recorded)).await;
    player.send(Command::HeaderMode(HeaderMode::Original));
    player.send(Command::Prime(false));
    player.send(Command::Seek(3));
    player.watch().wait_for(|s| s.index == 3).await.unwrap();

    let mut stream = raw_stream(&server).await;
    let bytes = stream.message().await.unwrap().unwrap();
    assert_eq!(bytes, recorded[3].bytes, "unknown fields included");
    server.stop().await;
}

#[tokio::test]
async fn continuous_mode_keeps_the_sequence_rising_and_the_rest_intact() {
    let recorded = frames(10);
    let (player, server) = start(None, Arc::clone(&recorded)).await;
    let mut stream = raw_stream(&server).await;

    let mut sequences = Vec::new();
    let mut last_payload = Vec::new();
    // Paused repeats, a seek back, steps and a loop: the sequence must rise throughout.
    for command in [
        Command::Seek(8),
        Command::Seek(2),
        Command::Step(1),
        Command::Step(-2),
        Command::Loop(true),
        Command::Speed(50.0),
        Command::Play,
    ] {
        player.send(command);
        for _ in 0..3 {
            let bytes = stream.message().await.unwrap().unwrap();
            let frame = TelemetryStreamResponse::decode(bytes.clone()).unwrap();
            sequences.push(seq(&frame));
            last_payload = bytes.to_vec();
        }
    }
    // Let the loop wrap at least once.
    for _ in 0..30 {
        let frame = next(&mut stream).await;
        sequences.push(seq(&frame));
    }
    assert!(
        sequences.windows(2).all(|w| w[1] > w[0]),
        "sequence went back: {sequences:?}"
    );
    assert!(last_payload.ends_with(&UNKNOWN_FIELD), "non-header bytes stay as recorded");
    server.stop().await;
}

#[tokio::test]
async fn continuous_mode_uses_the_recorded_steps_while_playing() {
    let (player, server) = start(None, frames(30)).await;
    player.send(Command::Timing(Timing::FixedMs(5)));
    player.send(Command::Play);
    let mut stream = raw_stream(&server).await;
    let mut previous = next(&mut stream).await;
    for _ in 0..10 {
        let frame = next(&mut stream).await;
        let rate_step = sample_frame_heart_rate(&frame).unwrap() - sample_frame_heart_rate(&previous).unwrap();
        if rate_step == 1.0 {
            assert_eq!(seq(&frame) - seq(&previous), 4, "the recording steps by 4");
        }
        previous = frame;
    }
    server.stop().await;
}

fn contract_frames() -> Arc<Vec<Frame>> {
    let details = ContractDetails {
        contract_id: "c-1".into(),
        title: "Deliver cargo".into(),
        objectives_total: 3,
        ..ContractDetails::default()
    };
    Arc::new(
        (0..20)
            .map(|i| {
                let frame = TelemetryStreamResponse {
                    header: Some(FrameHeader {
                        sequence: 1 + i * 4,
                        game_time_unix_ms: 0,
                    }),
                    actor: Some(ActorFrame {
                        state: Some(ActorState {
                            tracked_contract: Some(ActorContract {
                                revision: 1,
                                // Like the game: details only when the revision appears.
                                details: (i == 0).then(|| details.clone()),
                            }),
                            ..ActorState::default()
                        }),
                        ..ActorFrame::default()
                    }),
                    ..TelemetryStreamResponse::default()
                };
                Frame::new(i * 50_000, Bytes::from(frame.encode_to_vec()))
            })
            .collect(),
    )
}

fn contract_title(frame: &TelemetryStreamResponse) -> Option<String> {
    Some(
        frame
            .actor
            .as_ref()?
            .state
            .as_ref()?
            .tracked_contract
            .as_ref()?
            .details
            .as_ref()?
            .title
            .clone(),
    )
}

#[tokio::test]
async fn a_client_joining_mid_recording_gets_the_contract_details_once() {
    let (player, server) = start(None, contract_frames()).await;
    assert_eq!(
        player.watch().wait_for(|s| s.primable_frames > 0).await.unwrap().primable_frames,
        19
    );
    player.send(Command::Seek(10));
    player.watch().wait_for(|s| s.index == 10).await.unwrap();

    let mut stream = raw_stream(&server).await;
    let first = next(&mut stream).await;
    assert_eq!(contract_title(&first).as_deref(), Some("Deliver cargo"));
    let second = next(&mut stream).await;
    assert_eq!(contract_title(&second), None, "only the first frame is primed");

    // A seek is a discontinuity: connected clients get the details again.
    player.send(Command::Seek(15));
    let mut primed = false;
    for _ in 0..5 {
        let frame = next(&mut stream).await;
        if contract_title(&frame).is_some() {
            primed = true;
            break;
        }
    }
    assert!(primed, "the frame after a seek carries the details");

    // A single step forward continues the stream: no details.
    player.send(Command::Step(1));
    player.watch().wait_for(|s| s.index == 16).await.unwrap();
    for _ in 0..3 {
        assert_eq!(contract_title(&next(&mut stream).await), None);
    }
    server.stop().await;
}

#[tokio::test]
async fn priming_can_be_turned_off() {
    let (player, server) = start(None, contract_frames()).await;
    player.send(Command::Prime(false));
    player.send(Command::Seek(10));
    player.watch().wait_for(|s| s.index == 10 && !s.prime).await.unwrap();
    let mut stream = raw_stream(&server).await;
    assert_eq!(contract_title(&next(&mut stream).await), None);
    server.stop().await;
}

#[tokio::test]
async fn fixed_timing_ignores_the_recorded_gaps() {
    let (player, _server) = start(None, frames(200)).await; // 10 s at recorded timing
    player.send(Command::Timing(Timing::FixedMs(1)));
    player.send(Command::Play);
    tokio::time::timeout(
        Duration::from_secs(3),
        player.watch().wait_for(|s| s.index == 199),
    )
    .await
    .expect("1 ms per frame plays 200 frames well under 3 s")
    .unwrap();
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
    let bus = Bus::new();
    let player = Player::spawn(frames(10), bus);
    let mut state = player.watch();

    player.send(Command::Seek(7));
    state.wait_for(|s| s.index == 7).await.unwrap();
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
