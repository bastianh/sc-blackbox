//! `bb info --frames`: decodes every frame and prints timing and content statistics.

use std::collections::BTreeMap;

use bb_format::Recording;
use prost::Message;
use sc_telemetry_proto::v1::{game_event::GameEventType, TelemetryStreamResponse};

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let i = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[i]
}

fn summary(label: &str, mut values: Vec<f64>, unit: &str) {
    if values.is_empty() {
        println!("{label:<22} -");
        return;
    }
    values.sort_by(f64::total_cmp);
    println!(
        "{label:<22} min {:.1}  median {:.1}  p95 {:.1}  max {:.1} {unit}",
        values[0],
        percentile(&values, 0.5),
        percentile(&values, 0.95),
        values[values.len() - 1],
    );
}

pub fn print(rec: &Recording) {
    let frames = &rec.frames;
    println!();
    println!("Frame statistics");

    let intervals: Vec<f64> = frames
        .windows(2)
        .map(|w| (w[1].t_us.saturating_sub(w[0].t_us)) as f64 / 1000.0)
        .collect();
    summary("Receive interval", intervals.clone(), "ms");
    let stalls = intervals.iter().filter(|&&ms| ms > 250.0).count();
    println!("{:<22} {stalls} (> 250 ms between frames)", "Stalls");

    let seq_steps: Vec<f64> = frames
        .windows(2)
        .filter(|w| w[0].sequence != 0 && w[1].sequence != 0)
        .map(|w| w[1].sequence as f64 - w[0].sequence as f64)
        .collect();
    let non_increasing = seq_steps.iter().filter(|&&d| d <= 0.0).count();
    summary("Sequence step", seq_steps.clone(), "");
    println!("{:<22} {non_increasing}", "Sequence not rising");
    // If sequence counts game frames, steps per second is the game's frame rate.
    let seq_per_s: Vec<f64> = frames
        .windows(2)
        .filter(|w| w[1].t_us > w[0].t_us && w[0].sequence != 0)
        .map(|w| (w[1].sequence as f64 - w[0].sequence as f64) / ((w[1].t_us - w[0].t_us) as f64 / 1e6))
        .collect();
    summary("Sequence per second", seq_per_s, "/s");

    let game_steps: Vec<f64> = frames
        .windows(2)
        .filter(|w| w[0].game_time_unix_ms != 0 && w[1].game_time_unix_ms != 0)
        .map(|w| (w[1].game_time_unix_ms - w[0].game_time_unix_ms) as f64)
        .collect();
    summary("Game time step", game_steps, "ms");
    if let (Some(first), Some(last)) = (frames.first(), frames.last()) {
        if first.game_time_unix_ms != 0 && last.game_time_unix_ms != 0 {
            let game_span = (last.game_time_unix_ms - first.game_time_unix_ms) as f64 / 1000.0;
            let recv_span = (last.t_us - first.t_us) as f64 / 1e6;
            println!(
                "{:<22} game {game_span:.2} s vs received {recv_span:.2} s",
                "Time span"
            );
        }
    }

    let mut presence: BTreeMap<&str, usize> = BTreeMap::new();
    let mut events: BTreeMap<String, usize> = BTreeMap::new();
    let mut fps = Vec::new();
    let mut undecodable = 0;
    let mut re_encoded_differs = 0;
    let mut sizes = Vec::new();
    for frame in frames {
        sizes.push(frame.bytes.len() as f64);
        let Ok(msg) = TelemetryStreamResponse::decode(frame.bytes.as_ref()) else {
            undecodable += 1;
            continue;
        };
        // prost drops unknown fields: a shorter re-encoding means the game sent fields this
        // schema doesn't know (or encoded something non-canonically).
        if msg.encoded_len() != frame.bytes.len() {
            re_encoded_differs += 1;
        }
        for (name, present) in [
            ("header", msg.header.is_some()),
            ("game", msg.game.is_some()),
            ("game.debug", msg.game.as_ref().is_some_and(|g| g.debug.is_some())),
            ("vehicle", msg.vehicle.is_some()),
            ("weapons", msg.weapons.is_some()),
            ("turret", msg.turret.is_some()),
            ("actor", msg.actor.is_some()),
            ("events", msg.events.as_ref().is_some_and(|e| !e.events.is_empty())),
            ("force_feedback", msg.force_feedback.is_some()),
        ] {
            if present {
                *presence.entry(name).or_default() += 1;
            }
        }
        if let Some(e) = &msg.events {
            for event in &e.events {
                let name = GameEventType::try_from(event.r#type)
                    .map(|t| t.as_str_name().trim_start_matches("GAME_EVENT_TYPE_").to_owned())
                    .unwrap_or_else(|_| format!("unknown {}", event.r#type));
                *events.entry(name).or_default() += 1;
            }
        }
        if let Some(debug) = msg.game.as_ref().and_then(|g| g.debug.as_ref()) {
            fps.push(debug.fps as f64);
        }
    }
    summary("Frame size", sizes, "bytes");
    summary("Game FPS (debug)", fps, "");
    println!("{:<22} {undecodable}", "Undecodable");
    println!(
        "{:<22} {re_encoded_differs} of {} (unknown fields or non-canonical encoding)",
        "Re-encoding differs",
        frames.len()
    );
    println!("Sub-frames present:");
    for (name, count) in &presence {
        println!(
            "  {name:<20} {count:>7}  {:5.1}%",
            *count as f64 * 100.0 / frames.len().max(1) as f64
        );
    }
    if !events.is_empty() {
        println!("Events:");
        for (name, count) in &events {
            println!("  {name:<20} {count:>7}");
        }
    }
}
