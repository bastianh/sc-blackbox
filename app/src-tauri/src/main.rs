// No console window in release builds on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod hotkeys;
mod passphrase;

use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};

use bb_format::{bookmarks, Bookmark, Frame, Meta, Recording, Writer};
use bb_inspect::{ContractSources, Overview, Reading, Series};
use bb_record::{RecordOptions, Recorder};
use bb_replay::{
    ActionMode, Bus, Command, Conditions, Fault, HeaderMode, PlayState, Player, ReplayServer,
    ServerOptions, ServerStats, SkipIdle, Timing,
};
use bb_rules::RuleSet;
use prost::Message;
use sc_telemetry_client::Passphrase;
use sc_telemetry_proto::v1::ListTriggerableActionsResponse;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
#[cfg(not(windows))]
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
use tokio::sync::Mutex;

type CmdResult<T> = Result<T, String>;

/// Everything the app runs. The bus outlives recordings, so the server keeps serving when you
/// open another one.
struct AppState {
    bus: Bus,
    loaded: Mutex<Option<Loaded>>,
    server: Mutex<Option<ReplayServer>>,
    recorder: Mutex<Option<ActiveRecording>>,
    /// Where the save-replay hotkey puts files; `None` for the default.
    replay_dir: Mutex<Option<PathBuf>>,
    /// Polls the hotkeys; replaced when they change.
    #[cfg(windows)]
    hotkeys: std::sync::Mutex<Option<hotkeys::Poller>>,
}

struct Loaded {
    path: PathBuf,
    player: Player,
    frames: Arc<Vec<Frame>>,
    /// Where each frame's contract details come from.
    contracts: Arc<ContractSources>,
    actions: ListTriggerableActionsResponse,
}

struct ActiveRecording {
    /// `None` when only the instant-replay buffer is kept.
    path: Option<String>,
    recorder: Recorder,
    meta: Meta,
    rules: usize,
}

/// Runs blocking work (SQLite, decoding every frame) off the async runtime.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> CmdResult<T> {
    tokio::task::spawn_blocking(work).await.map_err(|e| e.to_string())
}

async fn loaded_frames(state: &AppState) -> CmdResult<Arc<Vec<Frame>>> {
    state
        .loaded
        .lock()
        .await
        .as_ref()
        .map(|l| Arc::clone(&l.frames))
        .ok_or_else(|| "Open a recording first.".to_owned())
}

async fn loaded_contracts(state: &AppState) -> CmdResult<(Arc<Vec<Frame>>, Arc<ContractSources>)> {
    state
        .loaded
        .lock()
        .await
        .as_ref()
        .map(|l| (Arc::clone(&l.frames), Arc::clone(&l.contracts)))
        .ok_or_else(|| "Open a recording first.".to_owned())
}

async fn loaded_path(state: &AppState) -> CmdResult<PathBuf> {
    state
        .loaded
        .lock()
        .await
        .as_ref()
        .map(|l| l.path.clone())
        .ok_or_else(|| "Open a recording first.".to_owned())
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
    bookmarks: Vec<Bookmark>,
    overview: Overview,
}

#[tauri::command]
async fn open_recording(state: State<'_, AppState>, path: String) -> CmdResult<RecordingInfo> {
    let file = PathBuf::from(&path);
    let (rec, overview, contracts) = {
        let file = file.clone();
        blocking(move || {
            let rec = Recording::open(file)?;
            let overview = Overview::build(&rec.frames);
            let contracts = ContractSources::build(&rec.frames);
            Ok::<_, bb_format::FormatError>((rec, overview, contracts))
        })
        .await?
        .map_err(|e| format!("Couldn't open {path}: {e}"))?
    };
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
        bookmarks: rec.bookmarks.clone(),
        overview,
    };

    let frames = Arc::new(rec.frames);
    let player = Player::spawn(Arc::clone(&frames), state.bus.clone());
    *state.loaded.lock().await = Some(Loaded {
        path: file,
        player,
        frames,
        contracts: Arc::new(contracts),
        actions,
    });
    Ok(info)
}

/// A recording named on the command line (`sc-blackbox session.bbrec`), to open at start.
#[tauri::command]
fn startup_file() -> Option<String> {
    std::env::args()
        .skip(1)
        .find(|a| !a.starts_with('-') && a.ends_with(".bbrec"))
}

#[derive(Serialize)]
struct FrameDetail {
    index: usize,
    t_us: u64,
    sequence: u64,
    game_time_unix_ms: i64,
    size: usize,
    json: Option<serde_json::Value>,
    /// The previous frame's JSON, for a diff.
    previous: Option<serde_json::Value>,
    readings: Vec<Reading>,
    previous_readings: Vec<Reading>,
    error: Option<String>,
}

#[tauri::command]
async fn frame_detail(state: State<'_, AppState>, index: usize) -> CmdResult<FrameDetail> {
    let (frames, contracts) = loaded_contracts(&state).await?;
    blocking(move || {
        let frame = frames.get(index).ok_or("No such frame.")?;
        let (json, error) = match bb_inspect::frame_json(&frame.bytes) {
            Ok(json) => (Some(json), None),
            Err(e) => (None, Some(e)),
        };
        let previous_frame = index.checked_sub(1).and_then(|i| frames.get(i));
        let previous = previous_frame.and_then(|f| bb_inspect::frame_json(&f.bytes).ok());
        // Catalog and contract readings, with the contract details the frame left out.
        let readings_of = |i: usize| {
            contracts
                .frame(&frames, i)
                .map(|m| bb_inspect::all_readings(&m))
                .unwrap_or_default()
        };
        let readings = readings_of(index);
        let previous_readings = index.checked_sub(1).map(readings_of).unwrap_or_default();
        Ok(FrameDetail {
            index,
            t_us: frame.t_us,
            sequence: frame.sequence,
            game_time_unix_ms: frame.game_time_unix_ms,
            size: frame.bytes.len(),
            json,
            previous,
            readings,
            previous_readings,
            error,
        })
    })
    .await?
}

/// The next frame after `from` (or the last before it) where a reading changes, ignoring `ignore`.
#[tauri::command]
async fn find_change(
    state: State<'_, AppState>,
    from: usize,
    forward: bool,
    ignore: Vec<String>,
) -> CmdResult<Option<usize>> {
    let (frames, contracts) = loaded_contracts(&state).await?;
    blocking(move || bb_inspect::find_change(&frames, &contracts, from, forward, &ignore)).await
}

#[derive(Serialize)]
struct SkipSummary {
    /// Frames where something changes (or that carry events).
    changes: usize,
    /// Recorded time that playing the whole recording would skip.
    skippable_us: u64,
}

/// Turns skipping idle stretches on (playing `keep_ms` after each change, with the readings in
/// `ignore` not counting) or off with `keep_ms` null.
#[tauri::command]
async fn skip_idle(
    state: State<'_, AppState>,
    keep_ms: Option<u64>,
    ignore: Vec<String>,
) -> CmdResult<Option<SkipSummary>> {
    let skip = match keep_ms {
        None => None,
        Some(ms) => {
            let (frames, contracts) = loaded_contracts(&state).await?;
            let computed = Arc::clone(&frames);
            let changes = blocking(move || bb_inspect::change_frames(&computed, &contracts, &ignore)).await?;
            Some((frames, SkipIdle {
                changes: Arc::from(changes),
                keep: Duration::from_millis(ms.max(1)),
            }))
        }
    };
    let loaded = state.loaded.lock().await;
    let loaded = loaded.as_ref().ok_or("Open a recording first.")?;
    match skip {
        None => {
            loaded.player.send(Command::SkipIdle(None));
            Ok(None)
        }
        // Another recording was opened meanwhile: its changes are different.
        Some((frames, _)) if !Arc::ptr_eq(&frames, &loaded.frames) => Err("The recording changed; try again.".into()),
        Some((frames, skip)) => {
            let summary = SkipSummary {
                changes: skip.changes.len(),
                skippable_us: skip.skippable_us(&frames, 0, frames.len() - 1),
            };
            loaded.player.send(Command::SkipIdle(Some(skip)));
            Ok(Some(summary))
        }
    }
}

#[tauri::command]
async fn series(state: State<'_, AppState>, ids: Vec<String>, max_points: usize) -> CmdResult<Series> {
    let frames = loaded_frames(&state).await?;
    blocking(move || bb_inspect::series(&frames, &ids, max_points)).await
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
    Timing(Timing),
    HeaderMode(HeaderMode),
    Prime(bool),
    Range(Option<(u64, u64)>),
    PlayUntil(usize),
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
        Transport::Timing(t) => Command::Timing(t),
        Transport::HeaderMode(m) => Command::HeaderMode(m),
        Transport::Prime(p) => Command::Prime(p),
        Transport::Range(r) => Command::Range(r),
        Transport::PlayUntil(i) => Command::PlayUntil(i),
    });
    Ok(())
}

// --- Bookmarks of the open recording --------------------------------------------------------

async fn change_bookmarks(
    state: &AppState,
    change: impl FnOnce(&std::path::Path) -> Result<(), bb_format::FormatError> + Send + 'static,
) -> CmdResult<Vec<Bookmark>> {
    let path = loaded_path(state).await?;
    blocking(move || {
        change(&path)?;
        bookmarks::list(&path)
    })
    .await?
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn bookmark_add(state: State<'_, AppState>, bookmark: Bookmark) -> CmdResult<Vec<Bookmark>> {
    change_bookmarks(&state, move |p| bookmarks::add(p, &bookmark).map(|_| ())).await
}

#[tauri::command]
async fn bookmark_update(state: State<'_, AppState>, bookmark: Bookmark) -> CmdResult<Vec<Bookmark>> {
    change_bookmarks(&state, move |p| bookmarks::update(p, &bookmark)).await
}

#[tauri::command]
async fn bookmark_delete(state: State<'_, AppState>, id: i64) -> CmdResult<Vec<Bookmark>> {
    change_bookmarks(&state, move |p| bookmarks::delete(p, id).map(|_| ())).await
}

#[tauri::command]
fn rules_example() -> &'static str {
    bb_rules::EXAMPLE
}

/// Checks a rule file; returns the names of the enabled rules.
#[tauri::command]
fn rules_check(text: String) -> CmdResult<Vec<String>> {
    RuleSet::parse(&text).map(|s| s.names()).map_err(|e| e.to_string())
}

#[derive(Serialize)]
struct RulesRun {
    found: usize,
    replaced: usize,
    bookmarks: Vec<Bookmark>,
}

/// Runs rules over the open recording and replaces the bookmarks rules made before.
#[tauri::command]
async fn rules_run(state: State<'_, AppState>, text: String) -> CmdResult<RulesRun> {
    let set = RuleSet::parse(&text).map_err(|e| e.to_string())?;
    let path = loaded_path(&state).await?;
    blocking(move || {
        let rec = Recording::open(&path)?;
        let found = bb_rules::run(&set, &rec);
        let replaced = bookmarks::replace_rule_bookmarks(&path, &found)?;
        Ok::<_, bb_format::FormatError>(RulesRun {
            found: found.len(),
            replaced,
            bookmarks: bookmarks::list(&path)?,
        })
    })
    .await?
    .map_err(|e| e.to_string())
}

// --- Replay server ----------------------------------------------------------------------------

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
            ..ServerOptions::default()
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
async fn server_fault(state: State<'_, AppState>, fault: Fault) -> CmdResult<()> {
    let server = state.server.lock().await;
    server.as_ref().ok_or("Start the replay server first.")?.fault(fault)
}

#[tauri::command]
async fn server_conditions(state: State<'_, AppState>, conditions: Conditions) -> CmdResult<()> {
    let server = state.server.lock().await;
    server
        .as_ref()
        .ok_or("Start the replay server first.")?
        .set_conditions(conditions);
    Ok(())
}

#[tauri::command]
async fn server_action_mode(state: State<'_, AppState>, mode: ActionMode) -> CmdResult<()> {
    let server = state.server.lock().await;
    server
        .as_ref()
        .ok_or("Start the replay server first.")?
        .set_action_mode(mode);
    Ok(())
}

#[tauri::command]
async fn server_stop(state: State<'_, AppState>) -> CmdResult<()> {
    if let Some(server) = state.server.lock().await.take() {
        server.stop().await;
    }
    Ok(())
}

// --- Recording --------------------------------------------------------------------------------

#[tauri::command]
async fn passphrase_saved() -> CmdResult<bool> {
    blocking(|| passphrase::load().map(|p| p.is_some())).await?
}

#[tauri::command]
async fn passphrase_forget() -> CmdResult<()> {
    blocking(passphrase::forget).await?
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn record_start(
    state: State<'_, AppState>,
    addr: String,
    passphrase: Option<String>,
    remember: bool,
    path: Option<String>,
    game_version: Option<String>,
    note: Option<String>,
    rules: Option<String>,
    replay_minutes: Option<f64>,
) -> CmdResult<()> {
    let mut recorder = state.recorder.lock().await;
    if let Some(active) = recorder.as_ref() {
        if !active.recorder.is_finished() {
            return Err("A recording is already running.".into());
        }
    }
    let replay_window = replay_minutes
        .filter(|m| *m > 0.0)
        .map(|m| Duration::from_secs_f64(m.min(120.0) * 60.0));
    if path.is_none() && replay_window.is_none() {
        return Err("Choose a file, or keep some minutes for instant replay.".into());
    }
    let rules = match rules.filter(|r| !r.trim().is_empty()) {
        Some(text) => Some(RuleSet::parse(&text).map_err(|e| format!("Check the rules: {e}"))?),
        None => None,
    };

    // A typed passphrase wins; an empty field uses the saved one.
    let typed = passphrase.filter(|p| !p.trim().is_empty());
    let text = match &typed {
        Some(p) => p.clone(),
        None => blocking(passphrase::load).await??.ok_or(
            "Enter the passphrase. Copy it from Options > Comms, FOIP, VR & Head Tracking in the game.",
        )?,
    };
    let passphrase = match Passphrase::parse(&text) {
        Ok(Some(p)) => p,
        Ok(None) => return Err("Enter the passphrase.".into()),
        Err(e) => return Err(format!("Check the passphrase: {e}.")),
    };
    if remember && typed.is_some() {
        let trimmed = text.trim().to_owned();
        blocking(move || passphrase::save(&trimmed)).await??;
    }

    let mut meta = Meta::new()
        .with("source", format!("live {addr}"))
        .with("app", concat!("sc-blackbox ", env!("CARGO_PKG_VERSION")));
    if let Some(v) = game_version {
        meta = meta.with("game_version", v);
    }
    if let Some(n) = note {
        meta = meta.with("note", n);
    }
    let writer = match &path {
        Some(path) => {
            // The save dialog already asked before replacing a file; SQLite must start from an
            // empty one.
            let file = PathBuf::from(path);
            if file.exists() {
                std::fs::remove_file(&file).map_err(|e| format!("Couldn't replace {path}: {e}"))?;
            }
            Some(Writer::create(&file, &meta).map_err(|e| e.to_string())?)
        }
        None => None,
    };

    let rule_count = rules.as_ref().map_or(0, RuleSet::len);
    let started = Recorder::start(
        RecordOptions {
            addr,
            passphrase: Some(passphrase),
            reconnect: true,
            rules,
            replay_window,
        },
        writer,
    );
    *recorder = Some(ActiveRecording {
        path,
        recorder: started,
        meta,
        rules: rule_count,
    });
    Ok(())
}

#[derive(Serialize)]
struct RecordSummary {
    path: Option<String>,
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
    let stats = active.recorder.stats();
    let summary = active.recorder.stop().await.map_err(|e| e.to_string())?;
    Ok(match summary {
        Some(s) => RecordSummary {
            path: active.path,
            frames: s.frames,
            duration_us: s.duration_us,
            raw_bytes: s.raw_bytes,
            stored_bytes: s.stored_bytes,
        },
        None => RecordSummary {
            path: None,
            frames: stats.frames,
            duration_us: stats.elapsed_us,
            raw_bytes: stats.bytes,
            stored_bytes: 0,
        },
    })
}

/// Bookmarks the present moment of the live recording.
#[tauri::command]
async fn record_mark(state: State<'_, AppState>, label: String) -> CmdResult<Bookmark> {
    let active = state.recorder.lock().await;
    let active = active.as_ref().ok_or("No recording is running.")?;
    Ok(active.recorder.bookmark(&label))
}

/// Starts a range bookmark, or ends the open one.
#[tauri::command]
async fn record_range(state: State<'_, AppState>, label: String) -> CmdResult<Option<Bookmark>> {
    let active = state.recorder.lock().await;
    let active = active.as_ref().ok_or("No recording is running.")?;
    Ok(active.recorder.toggle_range(&label))
}


async fn default_replay_dir(app: &AppHandle, state: &AppState) -> CmdResult<PathBuf> {
    if let Some(dir) = state.replay_dir.lock().await.clone() {
        return Ok(dir);
    }
    if let Some(path) = state.recorder.lock().await.as_ref().and_then(|a| a.path.clone()) {
        if let Some(parent) = PathBuf::from(path).parent() {
            return Ok(parent.to_path_buf());
        }
    }
    let docs = app.path().document_dir().map_err(|e| e.to_string())?;
    Ok(docs.join("sc-blackbox"))
}

/// Saves the instant-replay buffer to `path`, or to the replay folder when `path` is `None`.
#[tauri::command]
async fn replay_save(
    app: AppHandle,
    state: State<'_, AppState>,
    path: Option<String>,
    name: Option<String>,
) -> CmdResult<RecordSummary> {
    save_replay(&app, &state, path, name).await
}

async fn save_replay(
    app: &AppHandle,
    state: &AppState,
    path: Option<String>,
    name: Option<String>,
) -> CmdResult<RecordSummary> {
    let (snapshot, meta) = {
        let active = state.recorder.lock().await;
        let active = active.as_ref().ok_or("No recording is running.")?;
        let snapshot = active
            .recorder
            .replay()
            .ok_or("This recording keeps no instant replay.")?;
        (snapshot, active.meta.clone())
    };
    if snapshot.is_empty() {
        return Err("The instant replay is empty: no frames yet.".into());
    }
    let file = match path {
        Some(p) => PathBuf::from(p),
        None => {
            let dir = default_replay_dir(app, state).await?;
            std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
            dir.join(name.filter(|n| !n.trim().is_empty()).unwrap_or_else(bb_record::replay_file_name))
        }
    };
    let shown = file.display().to_string();
    let summary = blocking(move || {
        if file.exists() {
            std::fs::remove_file(&file)?;
        }
        snapshot.save(&file, &meta)
    })
    .await?
    .map_err(|e| format!("Couldn't save {shown}: {e}"))?;
    Ok(RecordSummary {
        path: Some(shown),
        frames: summary.frames,
        duration_us: summary.duration_us,
        raw_bytes: summary.raw_bytes,
        stored_bytes: summary.stored_bytes,
    })
}

// --- Global hotkeys ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize)]
struct Hotkeys {
    mark: String,
    range: String,
    save: String,
}

#[derive(Clone, Copy, Debug)]
enum HotkeyAction {
    Mark,
    Range,
    Save,
}

/// What a hotkey did, for the window to show.
#[derive(Clone, Serialize)]
struct HotkeyEvent {
    ok: bool,
    message: String,
}

async fn run_hotkey(app: AppHandle, action: HotkeyAction) {
    let state = app.state::<AppState>();
    let result: CmdResult<String> = match action {
        HotkeyAction::Mark => {
            let active = state.recorder.lock().await;
            match active.as_ref() {
                Some(a) => {
                    let b = a.recorder.bookmark("Hotkey");
                    Ok(format!("Bookmark at {}.", format_us(b.t_start_us)))
                }
                None => Err("Bookmark hotkey: no recording is running.".into()),
            }
        }
        HotkeyAction::Range => {
            let active = state.recorder.lock().await;
            match active.as_ref() {
                Some(a) => Ok(match a.recorder.toggle_range("Hotkey range") {
                    None => "Range started. Press the range hotkey again to end it.".into(),
                    Some(b) => format!(
                        "Range {} – {}.",
                        format_us(b.t_start_us),
                        format_us(b.t_end_us.unwrap_or_default())
                    ),
                }),
                None => Err("Range hotkey: no recording is running.".into()),
            }
        }
        HotkeyAction::Save => save_replay(&app, &state, None, None)
            .await
            .map(|s| format!("Saved the instant replay to {}.", s.path.unwrap_or_default())),
    };
    let event = match result {
        Ok(message) => HotkeyEvent { ok: true, message },
        Err(message) => HotkeyEvent { ok: false, message },
    };
    let _ = app.emit("hotkey", event);
}

/// Sets the global hotkeys (empty ones are left out) and the folder for saved replays.
/// Returns the problems, such as a hotkey that doesn't parse.
#[tauri::command]
async fn hotkeys_set(
    app: AppHandle,
    state: State<'_, AppState>,
    hotkeys: Hotkeys,
    replay_dir: Option<String>,
) -> CmdResult<Vec<String>> {
    *state.replay_dir.lock().await = replay_dir
        .map(|d| d.trim().to_owned())
        .filter(|d| !d.is_empty())
        .map(PathBuf::from);
    let mut problems = Vec::new();
    let mut bindings = Vec::new();
    for (keys, action, what) in [
        (&hotkeys.mark, HotkeyAction::Mark, "Bookmark"),
        (&hotkeys.range, HotkeyAction::Range, "Range"),
        (&hotkeys.save, HotkeyAction::Save, "Save replay"),
    ] {
        let keys = keys.trim();
        if keys.is_empty() {
            continue;
        }
        match hotkeys::parse(keys) {
            Ok(combo) if bindings.iter().any(|(c, _, _)| *c == combo) => {
                problems.push(format!("{what} hotkey {keys:?} is already used for another action."))
            }
            Ok(combo) => bindings.push((combo, action, keys.to_owned())),
            Err(e) => problems.push(format!("{what} hotkey: {e}")),
        }
    }
    install_hotkeys(&app, &state, bindings, &mut problems)?;
    Ok(problems)
}

#[cfg(windows)]
fn install_hotkeys(
    app: &AppHandle,
    state: &AppState,
    bindings: Vec<(hotkeys::Combo, HotkeyAction, String)>,
    _problems: &mut Vec<String>,
) -> CmdResult<()> {
    let mut poller = state.hotkeys.lock().map_err(|e| e.to_string())?;
    // Stop the old thread before the new one starts, so a held key doesn't fire twice.
    *poller = None;
    if bindings.is_empty() {
        return Ok(());
    }
    let app = app.clone();
    let bindings = bindings.into_iter().map(|(c, a, _)| (c, a)).collect();
    *poller = Some(hotkeys::Poller::start(bindings, move |action| {
        tauri::async_runtime::spawn(run_hotkey(app.clone(), action));
    }));
    Ok(())
}

#[cfg(not(windows))]
fn install_hotkeys(
    app: &AppHandle,
    _state: &AppState,
    bindings: Vec<(hotkeys::Combo, HotkeyAction, String)>,
    problems: &mut Vec<String>,
) -> CmdResult<()> {
    let shortcuts = app.global_shortcut();
    shortcuts.unregister_all().map_err(|e| e.to_string())?;
    for (_, action, keys) in bindings {
        let registered = shortcuts.on_shortcut(keys.as_str(), move |app, _shortcut, event| {
            if event.state == ShortcutState::Pressed {
                tauri::async_runtime::spawn(run_hotkey(app.clone(), action));
            }
        });
        if let Err(e) = registered {
            problems.push(format!("Hotkey {keys:?}: {e}"));
        }
    }
    Ok(())
}

fn format_us(us: u64) -> String {
    let total = us / 1_000_000;
    let tenths = (us / 100_000) % 10;
    format!("{}:{:02}:{:02}.{tenths}", total / 3600, (total / 60) % 60, total % 60)
}

// --- Status -----------------------------------------------------------------------------------

#[derive(Serialize)]
struct RecorderStatus {
    path: Option<String>,
    state: String,
    frames: u64,
    bytes: u64,
    elapsed_us: u64,
    stalls: u64,
    sequence_resets: u64,
    disconnects: u64,
    last_sequence: u64,
    last_error: Option<String>,
    rules: usize,
    bookmarks: u64,
    last_bookmark: Option<(String, u64)>,
    range_open_since_us: Option<u64>,
    /// `None` without an instant-replay buffer.
    replay_us: Option<u64>,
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
        let s = r.recorder.stats();
        let has_buffer = r.recorder.replay().is_some();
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
            rules: r.rules,
            bookmarks: s.bookmarks,
            last_bookmark: s.last_bookmark.clone(),
            range_open_since_us: s.range_open_since_us,
            replay_us: has_buffer.then_some(s.replay_us),
        }
    });
    Ok(Status {
        player,
        server,
        recorder,
    })
}

fn main() {
    let builder = tauri::Builder::default().plugin(tauri_plugin_dialog::init());
    #[cfg(not(windows))]
    let builder = builder.plugin(tauri_plugin_global_shortcut::Builder::new().build());
    builder
        .manage(AppState {
            bus: Bus::new(),
            loaded: Mutex::new(None),
            server: Mutex::new(None),
            recorder: Mutex::new(None),
            replay_dir: Mutex::new(None),
            #[cfg(windows)]
            hotkeys: std::sync::Mutex::new(None),
        })
        .invoke_handler(tauri::generate_handler![
            open_recording,
            startup_file,
            frame_detail,
            find_change,
            skip_idle,
            series,
            transport,
            bookmark_add,
            bookmark_update,
            bookmark_delete,
            rules_example,
            rules_check,
            rules_run,
            server_start,
            server_fault,
            server_conditions,
            server_action_mode,
            server_stop,
            passphrase_saved,
            passphrase_forget,
            record_start,
            record_stop,
            record_mark,
            record_range,
            replay_save,
            hotkeys_set,
            status
        ])
        .run(tauri::generate_context!())
        .expect("error while running sc-blackbox");
}
