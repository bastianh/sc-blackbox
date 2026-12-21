use std::{sync::Arc, time::Duration};

use bb_format::{wire, Frame};
use bb_replay::{
    ActionMode, ActionStatus, Bus, Command, Conditions, Fault, HeaderMode, Player, ReplayServer,
    ServerOptions, SkipIdle, Timing,
};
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
            ..ServerOptions::default()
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
async fn actions_come_from_the_recording_and_triggers_follow_the_game_rules() {
    use sc_telemetry_proto::v1::TriggerGameActionStatus as S;
    let (player, server) = start(Some("test"), frames(3)).await;
    player.watch().wait_for(|s| s.frames_sent > 0).await.unwrap();
    let link = connect(&server, "test").await;
    let listed = sc_telemetry_client::list_triggerable_actions(&link).await.unwrap();
    assert_eq!(listed, actions().actions);

    let trigger = |name: &'static str, hold| {
        let link = link.clone();
        async move { sc_telemetry_client::trigger_game_action(&link, name, hold).await.unwrap() }
    };
    assert_eq!(trigger("v_toggle_landing_system", Some(500)).await, S::HoldNotAllowed);
    assert_eq!(trigger("v_toggle_landing_system", None).await, S::Ok);
    assert_eq!(trigger("v_toggle_landing_system", None).await, S::RateLimited);
    assert_eq!(trigger("v_self_destruct", None).await, S::UnknownAction);

    server.set_action_mode(ActionMode::Accept);
    assert_eq!(trigger("v_self_destruct", Some(1)).await, S::Ok);
    server.set_action_mode(ActionMode::Always(ActionStatus::Filtered));
    assert_eq!(trigger("v_toggle_landing_system", None).await, S::Filtered);

    let triggers = server.stats().triggers;
    assert_eq!(triggers.len(), 6);
    assert_eq!(triggers[0].action_name, "v_toggle_landing_system");
    assert_eq!(triggers[0].hold_ms, Some(500));
    assert_eq!(triggers[0].status, ActionStatus::HoldNotAllowed);
    assert!(triggers[0].t_us.is_some(), "the playhead is logged");
    assert!(triggers[0].peer.as_deref().is_some_and(|p| p.starts_with("127.0.0.1:")));
    server.stop().await;
}

#[tokio::test]
async fn triggers_are_filtered_while_the_played_frame_has_a_menu_open() {
    use sc_telemetry_proto::v1::{GameFrame, TriggerGameActionStatus as S};
    let menu = Arc::new(
        (0..3u64)
            .map(|i| {
                let f = TelemetryStreamResponse {
                    header: Some(FrameHeader { sequence: i + 1, game_time_unix_ms: 0 }),
                    game: Some(GameFrame { menu_open: true, state: 3, ..GameFrame::default() }),
                    ..TelemetryStreamResponse::default()
                };
                Frame::new(i * 50_000, Bytes::from(f.encode_to_vec()))
            })
            .collect::<Vec<_>>(),
    );
    let (player, server) = start(None, menu).await;
    player.watch().wait_for(|s| s.frames_sent > 1).await.unwrap();
    let link = connect(&server, "").await;
    let status = sc_telemetry_client::trigger_game_action(&link, "v_toggle_landing_system", None)
        .await
        .unwrap();
    assert_eq!(status, S::Filtered);
    server.stop().await;
}

async fn connect(server: &ReplayServer, passphrase: &str) -> sc_telemetry_client::Link {
    sc_telemetry_client::connect(
        &server.addr().to_string(),
        Passphrase::parse(passphrase).unwrap().as_ref(),
    )
    .await
    .unwrap()
}

async fn stream_with(
    server: &ReplayServer,
    passphrase: &str,
) -> Result<tonic::Streaming<TelemetryStreamResponse>, tonic::Status> {
    let link = connect(server, passphrase).await;
    let mut client = sc_telemetry_client::service_client(&link);
    let mut stream = client.telemetry_stream(TelemetryStreamRequest {}).await?.into_inner();
    // The server answers a rejected call with headers only; the first read shows it.
    match stream.message().await? {
        Some(_) => Ok(stream),
        None => Err(tonic::Status::unknown("stream ended at once")),
    }
}

async fn ended(stream: &mut tonic::Streaming<TelemetryStreamResponse>) -> Result<(), tonic::Status> {
    loop {
        match tokio::time::timeout(Duration::from_secs(5), stream.message())
            .await
            .expect("the stream ends")?
        {
            Some(_) => continue,
            None => return Ok(()),
        }
    }
}

#[tokio::test]
async fn disconnect_drops_the_connection_and_the_client_can_reconnect() {
    let (_player, server) = start(None, frames(10)).await;
    let mut stream = stream_with(&server, "").await.unwrap();
    server.fault(Fault::Disconnect).unwrap();
    let error = ended(&mut stream).await.expect_err("a dropped connection is an error");
    assert_ne!(error.code(), Code::Ok);
    assert!(stream_with(&server, "").await.is_ok(), "a new connection works");
    server.stop().await;
}

#[tokio::test]
async fn outage_refuses_connections_until_it_ends() {
    let (_player, server) = start(None, frames(10)).await;
    let mut stream = stream_with(&server, "").await.unwrap();
    server.fault(Fault::Outage { ms: 600 }).unwrap();
    assert!(ended(&mut stream).await.is_err());
    assert!(server.stats().outage);
    let refused = sc_telemetry_client::connect(&server.addr().to_string(), None).await;
    let during = match refused {
        Err(_) => true,
        Ok(link) => sc_telemetry_client::list_triggerable_actions(&link).await.is_err(),
    };
    assert!(during, "calls fail during the outage");
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(stream_with(&server, "").await.is_ok(), "the game is back");
    server.stop().await;
}

#[tokio::test]
async fn end_streams_finishes_them_normally() {
    let (_player, server) = start(None, frames(10)).await;
    let mut stream = stream_with(&server, "").await.unwrap();
    server.fault(Fault::EndStreams).unwrap();
    ended(&mut stream).await.expect("status OK");
    server.stop().await;
}

#[tokio::test]
async fn regenerating_the_passphrase_ends_streams_and_only_the_new_one_works() {
    let (_player, server) = start(Some("old"), frames(10)).await;
    let mut stream = stream_with(&server, "old").await.unwrap();
    server
        .fault(Fault::RegeneratePassphrase { passphrase: "new".into() })
        .unwrap();
    let error = ended(&mut stream).await.expect_err("UNAUTHENTICATED");
    assert_eq!(error.code(), Code::Unauthenticated);
    assert_eq!(stream_with(&server, "old").await.unwrap_err().code(), Code::Unauthenticated);
    assert!(stream_with(&server, "new").await.is_ok());
    server.stop().await;
}

#[tokio::test]
async fn a_burst_of_wrong_passphrases_locks_everyone_out_for_a_second() {
    let (_player, server) = start(Some("right"), frames(10)).await;
    for _ in 0..5 {
        assert_eq!(stream_with(&server, "wrong").await.unwrap_err().code(), Code::Unauthenticated);
    }
    assert_eq!(
        stream_with(&server, "right").await.unwrap_err().code(),
        Code::ResourceExhausted,
        "even the right passphrase"
    );
    assert!(server.stats().locked_out);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(stream_with(&server, "right").await.is_ok());

    server.fault(Fault::Lockout).unwrap();
    assert_eq!(stream_with(&server, "right").await.unwrap_err().code(), Code::ResourceExhausted);
    server.stop().await;
}

#[tokio::test]
async fn no_passphrase_yet_is_unavailable() {
    let (_player, server) = start(Some("right"), frames(10)).await;
    server.set_conditions(Conditions { no_passphrase_yet: true, ..Conditions::default() });
    assert_eq!(stream_with(&server, "right").await.unwrap_err().code(), Code::Unavailable);
    server.set_conditions(Conditions::default());
    assert!(stream_with(&server, "right").await.is_ok());
    server.stop().await;
}

#[tokio::test]
async fn a_corrupt_frame_breaks_decoding_and_raw_clients_see_its_bytes() {
    let (_player, server) = start(None, frames(10)).await;
    let mut raw = raw_stream(&server).await;
    raw.message().await.unwrap().unwrap();
    let mut decoded = stream_with(&server, "").await.unwrap();
    server.fault(Fault::CorruptFrame).unwrap();

    let error = ended(&mut decoded).await.expect_err("the SDK client can't decode it");
    assert_eq!(error.code(), Code::Internal);
    let mut corrupt = false;
    for _ in 0..5 {
        let bytes = raw.message().await.unwrap().unwrap();
        if TelemetryStreamResponse::decode(bytes).is_err() {
            corrupt = true;
            break;
        }
    }
    assert!(corrupt);
    let _ = next(&mut raw).await; // and the stream goes on
    server.stop().await;
}

#[tokio::test]
async fn dropped_frames_and_stalls_are_counted_per_client() {
    let (player, server) = start(None, frames(10)).await;
    let mut raw = raw_stream(&server).await;
    raw.message().await.unwrap().unwrap();
    let id = server.stats().client_list[0].id;

    server.set_conditions(Conditions { drop_percent: 100.0, ..Conditions::default() });
    let before = player.state().frames_sent;
    player.watch().wait_for(|s| s.frames_sent >= before + 5).await.unwrap();
    let client = server.stats().client_list.into_iter().find(|c| c.id == id).unwrap();
    assert!(client.frames_dropped >= 4, "{client:?}");
    assert!(client.user_agent.is_some());

    server.set_conditions(Conditions::default());
    server.fault(Fault::Stall { ms: 300 }).unwrap();
    assert!(server.stats().stalled);
    let started = std::time::Instant::now();
    let _ = next(&mut raw).await;
    assert!(started.elapsed() >= Duration::from_millis(250), "nothing during the stall");
    server.stop().await;
}

#[tokio::test]
async fn kick_drops_one_client_and_leaves_the_others() {
    let (_player, server) = start(None, frames(10)).await;
    let mut first = stream_with(&server, "").await.unwrap();
    let mut second = stream_with(&server, "").await.unwrap();
    let ids: Vec<u64> = server.stats().client_list.iter().map(|c| c.id).collect();
    assert_eq!(ids.len(), 2);
    server.fault(Fault::Kick { client: ids[0] }).unwrap();
    assert!(ended(&mut first).await.is_err());
    assert!(second.message().await.unwrap().is_some(), "the other client keeps streaming");
    assert!(server.fault(Fault::Kick { client: 999 }).is_err());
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

#[tokio::test]
async fn a_range_limits_playback_and_loops_inside_it() {
    let bus = Bus::new();
    let mut rx = bus.subscribe();
    let player = Player::spawn(frames(20), bus);
    let mut state = player.watch();

    // 300..=600 ms is frames 6..=12; the playhead (0) is outside, so it moves to 6.
    player.send(Command::Range(Some((600_000, 300_000))));
    state.wait_for(|s| s.range == Some((6, 12)) && s.index == 6).await.unwrap();

    player.send(Command::Speed(20.0));
    player.send(Command::Play);
    state.wait_for(|s| s.playing).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), state.wait_for(|s| !s.playing))
        .await
        .expect("playing stops at the range's end")
        .unwrap();
    assert_eq!(state.borrow().index, 12);

    // Play again from the end: it starts over at the range's start, and looping stays inside.
    player.send(Command::Loop(true));
    player.send(Command::Play);
    let mut seen = std::collections::BTreeSet::new();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(e)) = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await {
            seen.insert(e.index);
        }
    }
    assert!(seen.contains(&6) && seen.contains(&12), "{seen:?}");
    assert!(seen.iter().all(|i| (6..=12).contains(i) || *i == 0), "only the range plays: {seen:?}");

    player.send(Command::Range(None));
    state.wait_for(|s| s.range.is_none()).await.unwrap();
}

#[tokio::test]
async fn play_until_sends_every_frame_and_pauses_there() {
    let bus = Bus::new();
    let mut rx = bus.subscribe();
    let player = Player::spawn(frames(20), bus);
    let mut state = player.watch();

    player.send(Command::Speed(20.0));
    player.send(Command::Seek(3));
    state.wait_for(|s| s.index == 3).await.unwrap();
    player.send(Command::PlayUntil(9));
    state.wait_for(|s| s.playing).await.unwrap();
    let mut seen = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while seen.last() != Some(&9) {
            let e = rx.recv().await.unwrap();
            if seen.last() != Some(&e.index) {
                seen.push(e.index);
            }
        }
    })
    .await
    .expect("playback reaches frame 9");
    state.wait_for(|s| !s.playing).await.unwrap();
    let s = state.borrow().clone();
    assert_eq!((s.index, s.stop_at), (9, None));
    let from = seen.iter().position(|i| *i == 3).expect("frame 3 went out");
    assert_eq!(seen[from..], [3, 4, 5, 6, 7, 8, 9], "no frame skipped");

    // A stop behind the playhead does nothing.
    player.send(Command::PlayUntil(2));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!state.borrow().playing);
}

#[tokio::test]
async fn skip_idle_jumps_to_the_frame_before_each_change() {
    let bus = Bus::new();
    let mut rx = bus.subscribe();
    let frames = frames(40);
    let player = Player::spawn(frames.clone(), bus);
    let mut state = player.watch();

    // Changes at 10 and 30; keep 200 ms, which is 4 frames at 50 ms.
    let skip = SkipIdle {
        changes: Arc::from(vec![10, 30]),
        keep: Duration::from_millis(200),
    };
    assert_eq!(skip.skippable_us(&frames, 0, 39), 1_100_000);
    player.send(Command::SkipIdle(Some(skip)));
    player.send(Command::Speed(20.0));
    player.send(Command::Play);
    let mut seen = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while seen.last() != Some(&39) {
            let e = rx.recv().await.unwrap();
            if seen.last() != Some(&e.index) {
                seen.push(e.index);
            }
        }
    })
    .await
    .expect("playback reaches the end");
    state.wait_for(|s| !s.playing).await.unwrap();
    assert_eq!(
        seen,
        [0, 1, 2, 3, 4, 9, 10, 11, 12, 13, 14, 29, 30, 31, 32, 33, 34, 39],
        "4 frames after each change, then the frame before the next"
    );
    let s = state.borrow().clone();
    assert_eq!((s.skip_idle_ms, s.skipped_us), (Some(200), 1_100_000));

    // Turned off, every frame plays again.
    player.send(Command::SkipIdle(None));
    player.send(Command::Seek(0));
    state.wait_for(|s| s.index == 0 && s.skip_idle_ms.is_none()).await.unwrap();
    player.send(Command::PlayUntil(12));
    let mut seen = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while seen.last() != Some(&12) {
            let e = rx.recv().await.unwrap();
            if seen.last() != Some(&e.index) {
                seen.push(e.index);
            }
        }
    })
    .await
    .expect("playback reaches frame 12");
    let from = seen.iter().position(|i| *i == 0).unwrap();
    assert_eq!(seen[from..], (0..=12).collect::<Vec<_>>()[..]);
}

#[tokio::test]
async fn skip_idle_stops_at_a_pending_stop() {
    let bus = Bus::new();
    let player = Player::spawn(frames(40), bus);
    let mut state = player.watch();
    player.send(Command::SkipIdle(Some(SkipIdle {
        changes: Arc::from(vec![30]),
        keep: Duration::from_millis(100),
    })));
    player.send(Command::Speed(20.0));
    player.send(Command::PlayUntil(20));
    state.wait_for(|s| s.playing).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), state.wait_for(|s| !s.playing))
        .await
        .expect("playing pauses")
        .unwrap();
    assert_eq!(state.borrow().index, 20, "the jump stops at the stop, not past it");
}
