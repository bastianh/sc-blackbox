//! `bb`: record, replay, inspect and convert telemetry recordings without the app.

mod console;
mod stats;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{bail, Context, Result};
use bb_format::{capture, Info, Meta, Recording, Writer};
use bb_record::{record, LinkState, RecordOptions, RecordStats};
use bb_replay::{
    ActionMode, Bus, Command, Conditions, HeaderMode, Player, ReplayServer, ServerOptions, Timing,
};
use clap::{Parser, Subcommand};
use prost::Message;
use sc_telemetry_client::Passphrase;
use sc_telemetry_proto::v1::ListTriggerableActionsResponse;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(name = "bb", version, about = "Record and replay Star Citizen telemetry (unofficial)")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Record the game's telemetry stream until Ctrl+C.
    Record {
        /// Output file (.bbrec). Must not exist.
        #[arg(short, long)]
        output: PathBuf,
        /// Address of the game's telemetry service.
        #[arg(long, default_value = "127.0.0.1:2942")]
        addr: String,
        /// The passphrase from Options > Comms, FOIP, VR & Head Tracking.
        /// Prefer the environment variable, which stays out of your shell history.
        #[arg(long, env = "SC_TELEMETRY_PASSPHRASE", hide_env_values = true)]
        passphrase: Option<String>,
        /// The game version, stored in the recording's metadata.
        #[arg(long)]
        game_version: Option<String>,
        /// A note stored in the recording's metadata.
        #[arg(long)]
        note: Option<String>,
        /// Stop at the first disconnect instead of reconnecting.
        #[arg(long)]
        no_reconnect: bool,
    },
    /// Serve a recording as if it were the game, until Ctrl+C. Type `help` for faults to inject.
    Play {
        file: PathBuf,
        /// Address to listen on. The default stands in for the game.
        #[arg(long, default_value = "127.0.0.1:2942")]
        addr: String,
        /// Passphrase that clients must send. `BB_PLAY_PASSPHRASE` keeps it off the command line.
        #[arg(long, env = "BB_PLAY_PASSPHRASE", hide_env_values = true, default_value = "test", conflicts_with = "any_passphrase")]
        passphrase: String,
        /// Accept every call, with or without a passphrase.
        #[arg(long)]
        any_passphrase: bool,
        #[arg(long, default_value_t = 1.0)]
        speed: f64,
        /// Start again at the end.
        #[arg(long = "loop", conflicts_with = "until_end")]
        looping: bool,
        /// Start paused at the first frame.
        #[arg(long)]
        paused: bool,
        /// "recorded" for the recorded gaps, or a fixed interval in milliseconds (50 is the
        /// game's default).
        #[arg(long, default_value = "recorded")]
        timing: String,
        /// "continuous": sequence keeps rising across seek, loop and pause, as the game's does.
        /// "now": the same, and game time is the current time.
        /// "original": the recorded bytes, unchanged.
        #[arg(long, default_value = "continuous")]
        header: String,
        /// Don't hand joining clients the contract details they missed.
        #[arg(long)]
        no_prime: bool,
        /// How TriggerGameAction is answered: "game" (the game's rules), "accept" (always OK),
        /// or one status for every call, such as "rate-limited" or "filtered".
        #[arg(long, default_value = "game")]
        actions: String,
        /// Lose this share of frames, 0 to 100.
        #[arg(long, default_value_t = 0.0)]
        drop: f64,
        /// Hold frames back by up to this many milliseconds.
        #[arg(long, default_value_t = 0)]
        jitter: u32,
        /// Run a command at a recording time, such as `--at 10s=disconnect` or
        /// `--at "20s=stall 2s"`. Repeatable. Commands are the ones `help` lists.
        #[arg(long = "at", value_name = "TIME=COMMAND")]
        at: Vec<String>,
        /// Stay paused at the first frame until a client connects.
        #[arg(long, conflicts_with = "paused")]
        wait_for_client: bool,
        /// Exit after the last frame. Exits with code 3 if no client got a frame.
        #[arg(long)]
        until_end: bool,
        /// Write the server's statistics and trigger log as JSON to this file on exit.
        #[arg(long)]
        summary: Option<PathBuf>,
    },
    /// Show what a recording holds.
    Info {
        file: PathBuf,
        /// Also decode every frame: timing, sequence steps, sub-frame presence, events.
        #[arg(long)]
        frames: bool,
    },
    /// Print one frame as JSON, with its catalog readings.
    Frame {
        file: PathBuf,
        /// Frame index, from 0. Negative counts from the end.
        #[arg(allow_hyphen_values = true, default_value_t = 0)]
        index: i64,
        /// Print the catalog readings instead of the JSON.
        #[arg(long)]
        catalog: bool,
        /// Print the timeline overview of the whole recording instead.
        #[arg(long, conflicts_with = "catalog")]
        overview: bool,
    },
    /// Convert an SDK capture file (.pb) into a recording.
    Import {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        /// Time between frames: SDK captures have no timestamps.
        #[arg(long, default_value_t = 50)]
        interval_ms: u64,
    },
    /// Write a recording as an SDK capture file, for `MockServer::builder().replay_file()`.
    Export {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();

    match Cli::parse().command {
        Cmd::Record {
            output,
            addr,
            passphrase,
            game_version,
            note,
            no_reconnect,
        } => cmd_record(output, addr, passphrase, game_version, note, !no_reconnect).await,
        Cmd::Play {
            file,
            addr,
            passphrase,
            any_passphrase,
            speed,
            looping,
            paused,
            timing,
            header,
            no_prime,
            actions,
            drop,
            jitter,
            at,
            wait_for_client,
            until_end,
            summary,
        } => {
            let passphrase = (!any_passphrase).then_some(passphrase);
            let timing = match timing.as_str() {
                "recorded" => Timing::Recorded,
                ms => Timing::FixedMs(
                    ms.trim_end_matches("ms")
                        .parse()
                        .context("--timing is \"recorded\" or a number of milliseconds")?,
                ),
            };
            let header = match header.as_str() {
                "continuous" => HeaderMode::Continuous,
                "now" => HeaderMode::ContinuousNow,
                "original" => HeaderMode::Original,
                other => bail!("--header is continuous, now or original, not {other:?}"),
            };
            let settings = [
                Command::Speed(speed),
                Command::Loop(looping),
                Command::Timing(timing),
                Command::HeaderMode(header),
                Command::Prime(!no_prime),
            ];
            if !(0.0..=100.0).contains(&drop) {
                bail!("--drop is a percentage from 0 to 100");
            }
            let schedule = at
                .iter()
                .map(|a| console::Scheduled::parse(a))
                .collect::<Result<Vec<_>, _>>()
                .map_err(anyhow::Error::msg)?;
            let options = PlayOptions {
                settings: settings.to_vec(),
                start: if paused {
                    Start::Paused
                } else if wait_for_client {
                    Start::OnFirstClient
                } else {
                    Start::Now
                },
                action_mode: console::parse_action_mode(&actions).map_err(anyhow::Error::msg)?,
                conditions: Conditions {
                    drop_percent: drop,
                    jitter_ms: jitter,
                    no_passphrase_yet: false,
                },
                schedule,
                until_end,
                summary,
            };
            cmd_play(&file, addr, passphrase, options).await
        }
        Cmd::Frame {
            file,
            index,
            catalog,
            overview,
        } => cmd_frame(&file, index, catalog, overview),
        Cmd::Info { file, frames } => {
            cmd_info(&file)?;
            if frames {
                stats::print(&Recording::open(&file)?);
            }
            Ok(())
        }
        Cmd::Import {
            input,
            output,
            interval_ms,
        } => cmd_import(&input, &output, interval_ms),
        Cmd::Export { input, output } => cmd_export(&input, &output),
    }
}

async fn cmd_record(
    output: PathBuf,
    addr: String,
    passphrase: Option<String>,
    game_version: Option<String>,
    note: Option<String>,
    reconnect: bool,
) -> Result<()> {
    let passphrase = match Passphrase::parse(passphrase.as_deref().unwrap_or_default()) {
        Ok(Some(p)) => p,
        Ok(None) => bail!(
            "give the passphrase with --passphrase or SC_TELEMETRY_PASSPHRASE. \
             Copy it from Options > Comms, FOIP, VR & Head Tracking in the game."
        ),
        Err(e) => bail!("check the passphrase: {e}"),
    };

    let mut meta = Meta::new()
        .with("source", format!("live {addr}"))
        .with("app", concat!("bb-cli ", env!("CARGO_PKG_VERSION")));
    if let Some(v) = game_version {
        meta = meta.with("game_version", v);
    }
    if let Some(n) = note {
        meta = meta.with("note", n);
    }
    let writer = Writer::create(&output, &meta)
        .with_context(|| format!("creating {}", output.display()))?;

    let stop = CancellationToken::new();
    let (stats_tx, mut stats_rx) = watch::channel(RecordStats::default());
    let task = tokio::spawn(record(
        RecordOptions {
            addr: addr.clone(),
            passphrase: Some(passphrase),
            reconnect,
        },
        writer,
        stop.clone(),
        stats_tx,
    ));

    eprintln!("Recording {addr} to {}. Press Ctrl+C to stop.", output.display());
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                stop.cancel();
                break;
            }
            _ = tick.tick() => {
                let s = stats_rx.borrow_and_update().clone();
                eprintln!(
                    "{:>8}  {:?}  frames {}  seq {}  stalls {}  resets {}  disconnects {}{}",
                    format_us(s.elapsed_us), s.state, s.frames, s.last_sequence,
                    s.stalls, s.sequence_resets, s.disconnects,
                    s.last_error.as_deref().map(|e| format!("  ({e})")).unwrap_or_default(),
                );
                if matches!(s.state, LinkState::Stopped | LinkState::Unauthenticated) {
                    break;
                }
            }
        }
    }

    let summary = task.await??;
    let final_state = stats_rx.borrow().state;
    eprintln!(
        "Saved {} frames, {} ({} raw, {} stored).",
        summary.frames,
        format_us(summary.duration_us),
        format_bytes(summary.raw_bytes),
        format_bytes(summary.stored_bytes)
    );
    if final_state == LinkState::Unauthenticated {
        bail!("{}", sc_telemetry_client::PASSPHRASE_HINT);
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Start {
    Now,
    Paused,
    OnFirstClient,
}

struct PlayOptions {
    settings: Vec<Command>,
    start: Start,
    action_mode: ActionMode,
    conditions: Conditions,
    schedule: Vec<console::Scheduled>,
    until_end: bool,
    summary: Option<PathBuf>,
}

async fn cmd_play(
    file: &Path,
    addr: String,
    passphrase: Option<String>,
    mut options: PlayOptions,
) -> Result<()> {
    let rec = Recording::open(file).with_context(|| format!("opening {}", file.display()))?;
    if rec.frames.is_empty() {
        bail!("{} holds no frames", file.display());
    }
    let actions = rec
        .actions
        .last()
        .and_then(|a| ListTriggerableActionsResponse::decode(a.data.as_ref()).ok())
        .unwrap_or_default();

    let bus = Bus::new();
    let player = Player::spawn(Arc::new(rec.frames), bus.clone());
    for command in &options.settings {
        player.send(*command);
    }
    let server = ReplayServer::start(
        ServerOptions {
            addr,
            passphrase: passphrase.clone(),
            actions,
            action_mode: options.action_mode,
        },
        bus,
    )
    .await?;
    server.set_conditions(options.conditions.clone());
    let mut started = options.start == Start::Now;
    if started {
        player.send(Command::Play);
    }

    eprintln!(
        "Serving {} on {} ({}). Type `help` for faults to inject; Ctrl+C stops.",
        file.display(),
        server.addr(),
        // Never print the passphrase: it may be the player's real one.
        match &passphrase {
            Some(_) => "passphrase required",
            None => "any passphrase",
        }
    );
    if options.start == Start::OnFirstClient {
        eprintln!("Waiting for a client to connect.");
    }

    // Commands typed on stdin. A closed stdin (as in CI) just stops this. A plain thread, not
    // Tokio's stdin: the runtime waits for its blocking read at shutdown, so Ctrl+C would hang.
    let (lines_tx, mut lines) = tokio::sync::mpsc::channel::<String>(16);
    std::thread::spawn(move || {
        for line in std::io::stdin().lines() {
            let Ok(line) = line else { break };
            if lines_tx.blocking_send(line).is_err() {
                break;
            }
        }
    });

    let mut status = tokio::time::interval(Duration::from_secs(1));
    let mut check = tokio::time::interval(Duration::from_millis(20));
    let mut triggers_shown = 0;
    let mut last_t_us = 0;
    let mut exit_code = 0;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            Some(line) = lines.recv() => {
                let line = line.trim();
                if !line.is_empty() {
                    match console::Console::parse(line) {
                        Ok(command) => run_console(&command, &server, &player),
                        Err(e) => eprintln!("  {e}"),
                    }
                }
            }
            _ = check.tick() => {
                let p = player.state();
                if !started && server.stats().clients > 0 {
                    eprintln!("A client connected: playing.");
                    player.send(Command::Play);
                    started = true;
                }
                // A seek back or a loop makes earlier commands due again.
                if p.t_us < last_t_us {
                    for s in options.schedule.iter_mut().filter(|s| s.t_us > p.t_us) {
                        s.done = false;
                    }
                }
                last_t_us = p.t_us;
                if started {
                    for s in options.schedule.iter_mut().filter(|s| !s.done && s.t_us <= p.t_us) {
                        s.done = true;
                        eprintln!("  at {}: {:?}", format_us(s.t_us), s.command);
                        run_console(&s.command, &server, &player);
                    }
                }
                if options.until_end && started && !p.playing && p.index + 1 == p.frame_count {
                    eprintln!("Played to the end.");
                    if server.stats().frames_sent == 0 {
                        eprintln!("No client received a frame.");
                        exit_code = 3;
                    }
                    break;
                }
            }
            _ = status.tick() => {
                let p = player.state();
                let s = server.stats();
                eprintln!(
                    "{:>8} / {}  frame {}/{}  {}{}  clients {}{}{}{}",
                    format_us(p.t_us), format_us(p.duration_us), p.index + 1, p.frame_count,
                    if p.playing { "playing" } else { "paused" },
                    if p.looping { " loop" } else { "" },
                    s.clients,
                    if s.outage { "  OUTAGE" } else { "" },
                    if s.stalled { "  STALLED" } else { "" },
                    if s.locked_out { "  LOCKED OUT" } else { "" },
                );
                let new = (s.triggers_total - triggers_shown).min(s.triggers.len() as u64) as usize;
                for t in &s.triggers[s.triggers.len() - new..] {
                    eprintln!(
                        "  TriggerGameAction {}{} -> {} ({})",
                        t.action_name,
                        t.hold_ms.map(|ms| format!(" hold {ms} ms")).unwrap_or_default(),
                        t.status.name(),
                        t.message,
                    );
                }
                triggers_shown = s.triggers_total;
            }
        }
    }

    if let Some(path) = &options.summary {
        let report = serde_json::json!({
            "player": player.state(),
            "server": server.stats(),
        });
        std::fs::write(path, serde_json::to_vec_pretty(&report)?)
            .with_context(|| format!("writing {}", path.display()))?;
    }
    server.stop().await;
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
    Ok(())
}

fn run_console(command: &console::Console, server: &ReplayServer, player: &Player) {
    use console::Console as C;
    let mut conditions = server.stats().conditions;
    let result = match command {
        C::Fault(fault) => server.fault(fault.clone()),
        C::Drop(p) => {
            conditions.drop_percent = *p;
            server.set_conditions(conditions);
            Ok(())
        }
        C::Jitter(ms) => {
            conditions.jitter_ms = *ms;
            server.set_conditions(conditions);
            Ok(())
        }
        C::NoPassphrase(on) => {
            conditions.no_passphrase_yet = *on;
            server.set_conditions(conditions);
            Ok(())
        }
        C::Actions(mode) => {
            server.set_action_mode(*mode);
            Ok(())
        }
        C::Play => {
            player.send(Command::Play);
            Ok(())
        }
        C::Pause => {
            player.send(Command::Pause);
            Ok(())
        }
        C::Seek { t_us } => {
            player.send(Command::SeekTime(*t_us));
            Ok(())
        }
        C::Clients => {
            let clients = server.stats().client_list;
            if clients.is_empty() {
                eprintln!("  No clients.");
            }
            for c in clients {
                eprintln!(
                    "  {:>3}  {:<22} {:<24} sent {} skipped {} dropped {}",
                    c.id,
                    c.peer.unwrap_or_default(),
                    c.user_agent.unwrap_or_default(),
                    c.frames_sent,
                    c.frames_skipped,
                    c.frames_dropped
                );
            }
            Ok(())
        }
        C::Help => {
            eprintln!("{}", console::HELP);
            Ok(())
        }
    };
    if let Err(e) = result {
        eprintln!("  {e}");
    }
}

fn cmd_info(file: &Path) -> Result<()> {
    let info = Info::read(file).with_context(|| format!("reading {}", file.display()))?;
    println!("File        {}", file.display());
    println!("Frames      {} in {} chunks", info.frames, info.chunks);
    println!("Duration    {}", format_us(info.duration_us));
    if info.frames > 0 {
        println!(
            "Rate        {:.1} frames/s",
            info.frames as f64 / (info.duration_us.max(1) as f64 / 1e6)
        );
        println!(
            "Size        {} raw, {} stored ({:.1}x), {:.0} bytes/frame",
            format_bytes(info.raw_bytes),
            format_bytes(info.stored_bytes),
            info.raw_bytes as f64 / info.stored_bytes.max(1) as f64,
            info.raw_bytes as f64 / info.frames as f64
        );
    }
    println!("Sequence    {} .. {}", info.seq_first, info.seq_last);
    for (kind, count) in &info.markers {
        println!("Marker      {kind}: {count}");
    }
    println!("Actions     {} snapshot(s)", info.action_snapshots);
    println!("Bookmarks   {}", info.bookmarks);
    for (key, value) in &info.meta.0 {
        println!("meta.{key:<12} {value}");
    }
    Ok(())
}

fn cmd_frame(file: &Path, index: i64, catalog: bool, overview: bool) -> Result<()> {
    let rec = Recording::open(file)?;
    if overview {
        println!("{}", serde_json::to_string_pretty(&bb_inspect::Overview::build(&rec.frames))?);
        return Ok(());
    }
    let len = rec.frames.len() as i64;
    let i = if index < 0 { len + index } else { index };
    let frame = usize::try_from(i)
        .ok()
        .and_then(|i| rec.frames.get(i))
        .with_context(|| format!("the recording has frames 0 to {}", len - 1))?;
    if catalog {
        let msg = bb_inspect::decode(&frame.bytes).context("the frame doesn't decode")?;
        for r in bb_inspect::readings(&msg) {
            println!("{:<24} {:<10} {}", r.id, r.label, r.text);
        }
    } else {
        let json = bb_inspect::frame_json(&frame.bytes).map_err(anyhow::Error::msg)?;
        println!("{}", serde_json::to_string_pretty(&json)?);
    }
    Ok(())
}

fn cmd_import(input: &Path, output: &Path, interval_ms: u64) -> Result<()> {
    let frames = capture::import(input, interval_ms * 1000)
        .with_context(|| format!("reading {}", input.display()))?;
    let meta = Meta::new()
        .with("source", format!("SDK capture {}", input.display()))
        .with("app", concat!("bb-cli ", env!("CARGO_PKG_VERSION")));
    let mut writer = Writer::create(output, &meta)?;
    for frame in frames {
        writer.push_frame(frame)?;
    }
    let summary = writer.finish()?;
    eprintln!("Imported {} frames into {}.", summary.frames, output.display());
    Ok(())
}

fn cmd_export(input: &Path, output: &Path) -> Result<()> {
    let rec = Recording::open(input)?;
    let count = capture::export(output, &rec.frames)?;
    eprintln!(
        "Wrote {count} frames to {}. Timestamps are dropped: the SDK format has none.",
        output.display()
    );
    Ok(())
}

fn format_us(us: u64) -> String {
    let total = us / 1_000_000;
    let tenths = (us / 100_000) % 10;
    format!("{}:{:02}:{:02}.{tenths}", total / 3600, (total / 60) % 60, total % 60)
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}
