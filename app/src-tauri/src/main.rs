// No console window in release builds on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use bb_format::{Meta, Recording, Summary, Writer};
use bb_record::{record, RecordError, RecordOptions, RecordStats};
use bb_replay::{Bus, Command, PlayState, Player, ReplayServer, ServerOptions, ServerStats};
use prost::Message;
use sc_telemetry_client::Passphrase;
use sc_telemetry_proto::v1::ListTriggerableActionsResponse;
use serde::{Deserialize, Serialize};
use tauri::State;
use tokio::{
    sync::{watch, Mutex},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

type CmdResult<T> = Result<T, String>;

/// Everything the app runs. The bus outlives recordings, so the server keeps serving when you
/// open another one.
struct AppState {
    bus: Bus,
    loaded: Mutex<Option<Loaded>>,
    server: Mutex<Option<ReplayServer>>,
    recorder: Mutex<Option<ActiveRecording>>,
}

struct Loaded {
    player: Player,
    actions: ListTriggerableActionsResponse,
}

struct ActiveRecording {
    path: String,
    stop: CancellationToken,
    stats: watch::Receiver<RecordStats>,
    task: JoinHandle<Result<Summary, RecordError>>,
}

#[derive(Serialize)]
struct MarkerInfo {
    t_us: u64,
    kind: String,
    detail: String,
}

#[derive(Serialize)]
struct RecordingInfo {
    path: String,
    frames: usize,
    duration_us: u64,
    meta: BTreeMap<String, String>,
    markers: Vec<MarkerInfo>,
    actions: usize,
}

#[tauri::command]
async fn open_recording(state: State<'_, AppState>, path: String) -> CmdResult<RecordingInfo> {
    let file = PathBuf::from(&path);
    let rec = tokio::task::spawn_blocking(move || Recording::open(file))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("Couldn't open {path}: {e}"))?;
    if rec.frames.is_empty() {
        return Err(format!("{path} holds no frames."));
    }

    let actions = rec
        .actions
        .last()
        .and_then(|a| ListTriggerableActionsResponse::decode(a.data.as_ref()).ok())
        .unwrap_or_default();
    let info = RecordingInfo {
        path,
        frames: rec.frames.len(),
        duration_us: rec.duration_us(),
        meta: rec.meta.0.clone(),
        markers: rec
            .markers
            .iter()
            // bb 0.1.0 wrote a false sequence_gap for nearly every frame.
            .filter(|m| m.kind != bb_format::marker::SEQUENCE_GAP)
            .map(|m| MarkerInfo {
                t_us: m.t_us,
                kind: m.kind.clone(),
                detail: m.detail.clone(),
            })
            .collect(),
        actions: actions.actions.len(),
    };

    let player = Player::spawn(Arc::new(rec.frames), state.bus.clone());
    *state.loaded.lock().await = Some(Loaded { player, actions });
    Ok(info)
}

#[derive(Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
enum Transport {
    Play,
    Pause,
    Seek(usize),
    SeekTime(u64),
    Step(i64),
    Speed(f64),
    Loop(bool),
}

#[tauri::command]
async fn transport(state: State<'_, AppState>, command: Transport) -> CmdResult<()> {
    let loaded = state.loaded.lock().await;
    let loaded = loaded.as_ref().ok_or("Open a recording first.")?;
    loaded.player.send(match command {
        Transport::Play => Command::Play,
        Transport::Pause => Command::Pause,
        Transport::Seek(i) => Command::Seek(i),
        Transport::SeekTime(t) => Command::SeekTime(t),
        Transport::Step(n) => Command::Step(n),
        Transport::Speed(s) => Command::Speed(s),
        Transport::Loop(l) => Command::Loop(l),
    });
    Ok(())
}

#[tauri::command]
async fn server_start(
    state: State<'_, AppState>,
    addr: String,
    passphrase: Option<String>,
) -> CmdResult<ServerStats> {
    let mut server = state.server.lock().await;
    if let Some(running) = server.take() {
        running.stop().await;
    }
    let actions = state
        .loaded
        .lock()
        .await
        .as_ref()
        .map(|l| l.actions.clone())
        .unwrap_or_default();
    let passphrase = passphrase.map(|p| p.trim().to_owned()).filter(|p| !p.is_empty());
    let started = ReplayServer::start(
        ServerOptions {
            addr,
            passphrase,
            actions,
        },
        state.bus.clone(),
    )
    .await
    .map_err(|e| e.to_string())?;
    let stats = started.stats();
    *server = Some(started);
    Ok(stats)
}

#[tauri::command]
async fn server_stop(state: State<'_, AppState>) -> CmdResult<()> {
    if let Some(server) = state.server.lock().await.take() {
        server.stop().await;
    }
    Ok(())
}

#[tauri::command]
async fn record_start(
    state: State<'_, AppState>,
    addr: String,
    passphrase: String,
    path: String,
    game_version: Option<String>,
    note: Option<String>,
) -> CmdResult<()> {
    let mut recorder = state.recorder.lock().await;
    if let Some(active) = recorder.as_ref() {
        if !active.task.is_finished() {
            return Err("A recording is already running.".into());
        }
    }
    let passphrase = match Passphrase::parse(&passphrase) {
        Ok(Some(p)) => p,
        Ok(None) => {
            return Err(
                "Enter the passphrase. Copy it from Options > Comms, FOIP, VR & Head Tracking in the game."
                    .into(),
            )
        }
        Err(e) => return Err(format!("Check the passphrase: {e}.")),
    };

    let mut meta = Meta::new()
        .with("source", format!("live {addr}"))
        .with("app", concat!("sc-blackbox ", env!("CARGO_PKG_VERSION")));
    if let Some(v) = game_version {
        meta = meta.with("game_version", v);
    }
    if let Some(n) = note {
        meta = meta.with("note", n);
    }
    // The save dialog already asked before replacing a file; SQLite must start from an empty one.
    let file = PathBuf::from(&path);
    if file.exists() {
        std::fs::remove_file(&file).map_err(|e| format!("Couldn't replace {path}: {e}"))?;
    }
    let writer = Writer::create(&file, &meta).map_err(|e| e.to_string())?;

    let stop = CancellationToken::new();
    let (stats_tx, stats) = watch::channel(RecordStats::default());
    let task = tokio::spawn(record(
        RecordOptions {
            addr,
            passphrase: Some(passphrase),
            reconnect: true,
        },
        writer,
        stop.clone(),
        stats_tx,
    ));
    *recorder = Some(ActiveRecording {
        path,
        stop,
        stats,
        task,
    });
    Ok(())
}

#[derive(Serialize)]
struct RecordSummary {
    path: String,
    frames: u64,
    duration_us: u64,
    raw_bytes: u64,
    stored_bytes: u64,
}

#[tauri::command]
async fn record_stop(state: State<'_, AppState>) -> CmdResult<RecordSummary> {
    let active = state
        .recorder
        .lock()
        .await
        .take()
        .ok_or("No recording is running.")?;
    active.stop.cancel();
    let summary = active
        .task
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    Ok(RecordSummary {
        path: active.path,
        frames: summary.frames,
        duration_us: summary.duration_us,
        raw_bytes: summary.raw_bytes,
        stored_bytes: summary.stored_bytes,
    })
}

#[derive(Serialize)]
struct RecorderStatus {
    path: String,
    state: String,
    frames: u64,
    bytes: u64,
    elapsed_us: u64,
    stalls: u64,
    sequence_resets: u64,
    disconnects: u64,
    last_sequence: u64,
    last_error: Option<String>,
}

#[derive(Serialize)]
struct Status {
    player: Option<PlayState>,
    server: Option<ServerStats>,
    recorder: Option<RecorderStatus>,
}

#[tauri::command]
async fn status(state: State<'_, AppState>) -> CmdResult<Status> {
    let player = state.loaded.lock().await.as_ref().map(|l| l.player.state());
    let server = state.server.lock().await.as_ref().map(ReplayServer::stats);
    let recorder = state.recorder.lock().await.as_ref().map(|r| {
        let s = r.stats.borrow();
        RecorderStatus {
            path: r.path.clone(),
            state: format!("{:?}", s.state),
            frames: s.frames,
            bytes: s.bytes,
            elapsed_us: s.elapsed_us,
            stalls: s.stalls,
            sequence_resets: s.sequence_resets,
            disconnects: s.disconnects,
            last_sequence: s.last_sequence,
            last_error: s.last_error.clone(),
        }
    });
    Ok(Status {
        player,
        server,
        recorder,
    })
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState {
            bus: Bus::new(),
            loaded: Mutex::new(None),
            server: Mutex::new(None),
            recorder: Mutex::new(None),
        })
        .invoke_handler(tauri::generate_handler![
            open_recording,
            transport,
            server_start,
            server_stop,
            record_start,
            record_stop,
            status
        ])
        .run(tauri::generate_context!())
        .expect("error while running sc-blackbox");
}
