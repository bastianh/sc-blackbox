//! `bb`: record, replay, inspect and convert telemetry recordings without the app.

mod stats;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{bail, Context, Result};
use bb_format::{capture, Info, Meta, Recording, Writer};
use bb_record::{record, LinkState, RecordOptions, RecordStats};
use bb_replay::{Bus, Command, HeaderMode, Player, ReplayServer, ServerOptions, Timing};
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
    /// Serve a recording as if it were the game, until Ctrl+C.
    Play {
        file: PathBuf,
        /// Address to listen on. The default stands in for the game.
        #[arg(long, default_value = "127.0.0.1:2942")]
        addr: String,
        /// Passphrase that clients must send.
        #[arg(long, default_value = "test", conflicts_with = "any_passphrase")]
        passphrase: String,
        /// Accept every call, with or without a passphrase.
        #[arg(long)]
        any_passphrase: bool,
        #[arg(long, default_value_t = 1.0)]
        speed: f64,
        /// Start again at the end.
        #[arg(long = "loop")]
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
            cmd_play(&file, addr, passphrase, &settings, paused).await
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

async fn cmd_play(
    file: &Path,
    addr: String,
    passphrase: Option<String>,
    settings: &[Command],
    paused: bool,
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
    for command in settings {
        player.send(*command);
    }
    if !paused {
        player.send(Command::Play);
    }
    let server = ReplayServer::start(
        ServerOptions {
            addr,
            passphrase: passphrase.clone(),
            actions,
        },
        bus,
    )
    .await?;

    eprintln!(
        "Serving {} on {} ({}). Press Ctrl+C to stop.",
        file.display(),
        server.addr(),
        match &passphrase {
            Some(p) => format!("passphrase \"{p}\""),
            None => "any passphrase".into(),
        }
    );
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut triggers_shown = 0;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = tick.tick() => {
                let p = player.state();
                let s = server.stats();
                eprintln!(
                    "{:>8} / {}  frame {}/{}  {}{}  clients {}",
                    format_us(p.t_us), format_us(p.duration_us), p.index + 1, p.frame_count,
                    if p.playing { "playing" } else { "paused" },
                    if p.looping { " loop" } else { "" },
                    s.clients,
                );
                for t in s.triggers.iter().skip(triggers_shown) {
                    eprintln!("  TriggerGameAction {} hold_ms={:?} (logged, not sent)", t.action_name, t.hold_ms);
                }
                triggers_shown = s.triggers.len();
            }
        }
    }
    server.stop().await;
    Ok(())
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
