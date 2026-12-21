//! `bb bookmarks` and `bb rules`, and reading times typed on the command line.

use std::path::Path;

use anyhow::{bail, Context, Result};
use bb_format::{bookmarks, Bookmark, Recording};
use bb_rules::RuleSet;

use crate::format_us;

/// A time in a recording: `1:23.5`, `1:02:03`, `83.5s`, `1500ms`, `2m`, or plain milliseconds.
pub fn parse_time_us(text: &str) -> Result<u64> {
    let t = text.trim();
    if t.contains(':') {
        let mut total = 0.0f64;
        for part in t.split(':') {
            let v: f64 = part
                .parse()
                .with_context(|| format!("can't read the time {text:?}"))?;
            total = total * 60.0 + v;
        }
        return Ok((total * 1e6).round() as u64);
    }
    bb_rules::parse_duration_us(t).map_err(anyhow::Error::msg)
}

/// `10s-20s` or `1:00-1:30`: two times, in order.
pub fn parse_range(text: &str) -> Result<(u64, u64)> {
    let (a, b) = text
        .split_once('-')
        .with_context(|| format!("write a range as <start>-<end>, such as 10s-20s, not {text:?}"))?;
    let (a, b) = (parse_time_us(a)?, parse_time_us(b)?);
    Ok((a.min(b), a.max(b)))
}

/// A bookmark of `rec` by id or label.
pub fn find<'a>(rec: &'a Recording, which: &str) -> Result<&'a Bookmark> {
    let by_id = which.parse::<i64>().ok();
    rec.bookmarks
        .iter()
        .find(|b| Some(b.id) == by_id)
        .or_else(|| rec.bookmarks.iter().find(|b| b.label.eq_ignore_ascii_case(which.trim())))
        .with_context(|| format!("the recording has no bookmark {which:?}; `bb bookmarks` lists them"))
}

pub fn describe(b: &Bookmark) -> String {
    let when = match b.t_end_us {
        Some(end) => format!("{} - {}", format_us(b.t_start_us), format_us(end)),
        None => format_us(b.t_start_us),
    };
    let mut line = format!("{:>5}  {:<23}  {:<18}  {}", b.id, when, b.source, b.label);
    if let Some(color) = &b.color {
        line.push_str(&format!("  [{color}]"));
    }
    if !b.note.is_empty() {
        line.push_str(&format!("  -- {}", b.note));
    }
    line
}

pub fn list(file: &Path, json: bool) -> Result<()> {
    let marks = bookmarks::list(file).with_context(|| format!("reading {}", file.display()))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&marks)?);
    } else if marks.is_empty() {
        eprintln!("No bookmarks. Add one with `bb bookmarks <file> add <time>`, or run `bb rules`.");
    } else {
        for b in &marks {
            println!("{}", describe(b));
        }
    }
    Ok(())
}

pub fn add(file: &Path, at: &str, to: Option<&str>, label: String, note: String, color: Option<String>) -> Result<()> {
    let start = parse_time_us(at)?;
    let mut b = match to {
        Some(to) => Bookmark::range(start, parse_time_us(to)?, label, bookmarks::source::MANUAL),
        None => Bookmark::point(start, label, bookmarks::source::MANUAL),
    };
    b.note = note;
    b.color = color;
    let added = bookmarks::add(file, &b)?;
    println!("{}", describe(&added));
    Ok(())
}

pub fn delete(file: &Path, id: i64) -> Result<()> {
    if !bookmarks::delete(file, id)? {
        bail!("there is no bookmark {id}");
    }
    eprintln!("Deleted bookmark {id}.");
    Ok(())
}

/// Runs a rule file over a recording and replaces the bookmarks rules made before.
pub fn run_rules(file: &Path, rules: &Path, dry_run: bool) -> Result<()> {
    let text = std::fs::read_to_string(rules).with_context(|| format!("reading {}", rules.display()))?;
    let set = RuleSet::parse(&text).with_context(|| format!("checking {}", rules.display()))?;
    let rec = Recording::open(file).with_context(|| format!("opening {}", file.display()))?;
    let found = bb_rules::run(&set, &rec);
    for b in &found {
        println!("{}", describe(b));
    }
    if dry_run {
        eprintln!("{} bookmark(s) from {} rule(s). Nothing written (--dry-run).", found.len(), set.len());
        return Ok(());
    }
    let replaced = bookmarks::replace_rule_bookmarks(file, &found)?;
    eprintln!(
        "Wrote {} bookmark(s) from {} rule(s), replacing {replaced} made by rules before.",
        found.len(),
        set.len()
    );
    Ok(())
}

pub fn clear_rules(file: &Path) -> Result<()> {
    let removed = bookmarks::replace_rule_bookmarks(file, &[])?;
    eprintln!("Removed {removed} bookmark(s) made by rules.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_times_and_ranges() {
        assert_eq!(parse_time_us("1:23.5").unwrap(), 83_500_000);
        assert_eq!(parse_time_us("1:00:00").unwrap(), 3_600_000_000);
        assert_eq!(parse_time_us("2s").unwrap(), 2_000_000);
        assert_eq!(parse_time_us("1500").unwrap(), 1_500_000);
        assert_eq!(parse_range("20s-10s").unwrap(), (10_000_000, 20_000_000));
        assert!(parse_range("10s").is_err());
        assert!(parse_time_us("soon").is_err());
    }
}
