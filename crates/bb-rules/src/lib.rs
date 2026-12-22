//! Auto-bookmark rules.
//!
//! A rule file is TOML with one `[[rule]]` table per rule. A rule names a condition; where the
//! condition holds, it makes a bookmark: a point where the condition becomes true, or with
//! `range = true` a range for as long as it stays true.
//!
//! ```toml
//! [[rule]]
//! name = "Died"
//! event = "ACTOR_DEAD"            # a game event in the frame
//! color = "#ff7b72"
//!
//! [[rule]]
//! name = "Quantum travel"
//! field = "qt_state"              # a catalog id, or a proto path such as vehicle.state.name
//! equals = "TRAVELING"
//! range = true
//!
//! [[rule]]
//! name = "Low health"
//! field = "health"
//! below = 30
//! hysteresis = 5                  # true below 30, false again above 35
//! range = true
//! min_duration = "300ms"
//!
//! [[rule]]
//! name = "Location"
//! field = "location"
//! changes = true
//! label = "{value}"
//!
//! [[rule]]
//! name = "Stream stall"
//! marker = "stall"                # a stream marker the recorder wrote
//! ```
//!
//! Conditions: `event`, `marker`, `present = "<proto path>"`, `field` with one of `equals`,
//! `not_equals`, `above`, `below` (both with optional `hysteresis`) or `changes = true`, and
//! `all = [...]`, `any = [...]`, `not = {...}` to combine them. Options: `label` (`{value}` is the
//! value that made the bookmark), `color`, `range`, `cooldown` (points: none closer than this),
//! `min_duration` (ranges: drop shorter ones), `join_within` (ranges: bridge gaps shorter than
//! this), `enabled = false`.
//!
//! [`Engine`] runs rules frame by frame, so the same rules work live while recording and over
//! a finished recording ([`run`]).

mod cond;
mod spec;

use bb_format::{bookmarks::source, marker, Bookmark, Recording};
use prost::Message;
use prost_reflect::DynamicMessage;
use sc_telemetry_proto::v1::TelemetryStreamResponse;

use cond::{Cond, Ctx};
pub use spec::parse_duration_us;

/// A rule file that didn't check out.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct RuleError(pub String);

/// Example rules, with a comment for every kind of condition.
pub const EXAMPLE: &str = include_str!("../rules.example.toml");

#[derive(Clone, Debug)]
struct Rule {
    name: String,
    label: Option<String>,
    color: Option<String>,
    range: bool,
    cooldown_us: u64,
    min_duration_us: u64,
    join_us: u64,
    cond: Cond,
    /// The label shows the changed value unless `label` says otherwise.
    value_in_label: bool,
}

/// Checked rules, ready to run.
#[derive(Clone, Debug, Default)]
pub struct RuleSet {
    rules: Vec<Rule>,
}

impl RuleSet {
    /// Parses and checks a rule file. Errors name the rule and what is wrong with it.
    pub fn parse(text: &str) -> Result<Self, RuleError> {
        // Windows editors may start the file with a byte order mark.
        let text = text.trim_start_matches('\u{feff}');
        let file: spec::FileSpec = toml::from_str(text).map_err(|e| RuleError(e.to_string()))?;
        let mut rules = Vec::new();
        for (i, mut r) in file.rule.into_iter().enumerate() {
            let name = r.name.trim().to_owned();
            let at = |what: String| {
                RuleError(if name.is_empty() {
                    format!("Rule {}: {what}", i + 1)
                } else {
                    format!("Rule {name:?}: {what}")
                })
            };
            if name.is_empty() {
                return Err(at("needs a name".into()));
            }
            if rules.iter().any(|x: &Rule| x.name == name) {
                return Err(at("has the same name as an earlier rule".into()));
            }
            let duration = |d: &Option<spec::DurationSpec>| -> Result<u64, RuleError> {
                d.as_ref().map_or(Ok(0), |d| d.micros().map_err(&at))
            };
            let cooldown_us = duration(&r.cooldown)?;
            let min_duration_us = duration(&r.min_duration)?;
            let join_us = duration(&r.join_within)?;
            let cond = Cond::compile(r.condition(), true).map_err(at)?;
            if matches!(cond, Cond::Marker(_)) && r.range {
                return Err(at("is a marker rule, and markers make points, not ranges".into()));
            }
            if !r.range && (r.min_duration.is_some() || r.join_within.is_some()) {
                return Err(at("uses min_duration or join_within, which need range = true".into()));
            }
            if r.range && r.cooldown.is_some() {
                return Err(at("uses cooldown, which is for points; ranges use join_within".into()));
            }
            if !r.enabled {
                continue;
            }
            rules.push(Rule {
                value_in_label: matches!(cond, Cond::Changes { .. }),
                name,
                label: r.label.filter(|l| !l.trim().is_empty()),
                color: r.color.filter(|c| !c.trim().is_empty()),
                range: r.range,
                cooldown_us,
                min_duration_us,
                join_us,
                cond,
            });
        }
        Ok(Self { rules })
    }

    /// The names of the enabled rules, in file order.
    pub fn names(&self) -> Vec<String> {
        self.rules.iter().map(|r| r.name.clone()).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn len(&self) -> usize {
        self.rules.len()
    }
}

struct Open {
    start_us: u64,
    value: Option<String>,
    /// When the condition last turned false, while a short gap may still be joined.
    false_since: Option<u64>,
}

struct State {
    rule: Rule,
    /// The condition held at the previous frame.
    was: bool,
    last_point_us: Option<u64>,
    open: Option<Open>,
}

impl State {
    fn bookmark(&self, start: u64, end: Option<u64>, value: Option<String>) -> Bookmark {
        let r = &self.rule;
        let label = match (&r.label, &value) {
            (Some(template), _) => template
                .replace("{value}", value.as_deref().unwrap_or(""))
                .replace("{name}", &r.name),
            (None, Some(v)) if r.value_in_label => format!("{}: {v}", r.name),
            (None, _) => r.name.clone(),
        };
        let mut b = match end {
            Some(end) => Bookmark::range(start, end, label, source::rule(&r.name)),
            None => Bookmark::point(start, label, source::rule(&r.name)),
        };
        b.color = r.color.clone();
        b
    }

    fn point(&mut self, t_us: u64, value: Option<String>, out: &mut Vec<Bookmark>) {
        let cooling = self
            .last_point_us
            .is_some_and(|last| t_us < last + self.rule.cooldown_us);
        if !cooling {
            self.last_point_us = Some(t_us);
            out.push(self.bookmark(t_us, None, value));
        }
    }

    fn close(&mut self, end_us: u64, out: &mut Vec<Bookmark>) {
        if let Some(open) = self.open.take() {
            let end = open.false_since.unwrap_or(end_us);
            if end.saturating_sub(open.start_us) >= self.rule.min_duration_us {
                out.push(self.bookmark(open.start_us, Some(end), open.value));
            }
        }
    }

    fn step(&mut self, t_us: u64, now: bool, value: Option<String>, out: &mut Vec<Bookmark>) {
        if !self.rule.range {
            if now && !self.was {
                self.point(t_us, value, out);
            }
            self.was = now;
            return;
        }
        let new_range = |value| Open {
            start_us: t_us,
            value,
            false_since: None,
        };
        match self.open.as_ref().map(|o| o.false_since) {
            None if now => self.open = Some(new_range(value)),
            None => {}
            Some(None) if !now => {
                if let Some(open) = &mut self.open {
                    open.false_since = Some(t_us);
                }
            }
            Some(None) => {}
            Some(Some(since)) => {
                let gap_over = t_us.saturating_sub(since) > self.rule.join_us;
                match (now, gap_over) {
                    (true, false) => {
                        if let Some(open) = &mut self.open {
                            open.false_since = None;
                        }
                    }
                    (true, true) => {
                        // Too long a gap: the old range ends where it turned false.
                        self.close(t_us, out);
                        self.open = Some(new_range(value));
                    }
                    (false, true) => self.close(t_us, out),
                    (false, false) => {}
                }
            }
        }
        self.was = now;
    }
}

/// Runs a rule set over frames and markers in time order, keeping each rule's state.
pub struct Engine {
    states: Vec<State>,
    needs_dynamic: bool,
    last_t_us: u64,
}

impl Engine {
    pub fn new(set: &RuleSet) -> Self {
        Self {
            needs_dynamic: set.rules.iter().any(|r| r.cond.needs_dynamic()),
            states: set
                .rules
                .iter()
                .map(|r| State {
                    rule: r.clone(),
                    was: false,
                    last_point_us: None,
                    open: None,
                })
                .collect(),
            last_t_us: 0,
        }
    }

    /// Tests a frame's raw bytes. Returns the bookmarks finished at this frame: points, and
    /// ranges that just ended. A frame that doesn't decode is skipped.
    pub fn frame(&mut self, t_us: u64, bytes: &[u8]) -> Vec<Bookmark> {
        let mut out = Vec::new();
        let Ok(msg) = TelemetryStreamResponse::decode(bytes) else {
            return out;
        };
        let dynamic = if self.needs_dynamic {
            DynamicMessage::decode(bb_inspect::frame_descriptor(), bytes).ok()
        } else {
            None
        };
        let ctx = Ctx {
            msg: &msg,
            dynamic: dynamic.as_ref(),
        };
        self.last_t_us = self.last_t_us.max(t_us);
        for state in &mut self.states {
            if matches!(state.rule.cond, Cond::Marker(_)) {
                continue;
            }
            let mut value = None;
            let now = state.rule.cond.test(&ctx, &mut value);
            state.step(t_us, now, value, &mut out);
        }
        out
    }

    /// Tests a stream marker, such as [`marker::STALL`].
    pub fn marker(&mut self, t_us: u64, kind: &str, detail: &str) -> Vec<Bookmark> {
        let mut out = Vec::new();
        self.last_t_us = self.last_t_us.max(t_us);
        for state in &mut self.states {
            if let Cond::Marker(want) = &state.rule.cond {
                if want == kind {
                    let value = (!detail.is_empty()).then(|| detail.to_owned());
                    state.point(t_us, value, &mut out);
                }
            }
        }
        out
    }

    /// Ends the ranges still open at `t_us` (or the last time seen, if later).
    pub fn finish(&mut self, t_us: u64) -> Vec<Bookmark> {
        let end = t_us.max(self.last_t_us);
        let mut out = Vec::new();
        for state in &mut self.states {
            state.close(end, &mut out);
        }
        out
    }
}

/// Runs `set` over a whole recording, frames and markers merged by time, and returns the
/// bookmarks by start time.
pub fn run(set: &RuleSet, rec: &Recording) -> Vec<Bookmark> {
    let mut engine = Engine::new(set);
    let mut out = Vec::new();
    // bb 0.1.0 wrote a false sequence_gap marker for nearly every frame.
    let mut markers = rec
        .markers
        .iter()
        .filter(|m| m.kind != marker::SEQUENCE_GAP)
        .peekable();
    for frame in &rec.frames {
        while let Some(m) = markers.next_if(|m| m.t_us <= frame.t_us) {
            out.extend(engine.marker(m.t_us, &m.kind, &m.detail));
        }
        out.extend(engine.frame(frame.t_us, &frame.bytes));
    }
    for m in markers {
        out.extend(engine.marker(m.t_us, &m.kind, &m.detail));
    }
    out.extend(engine.finish(rec.duration_us()));
    out.sort_by_key(|b| (b.t_start_us, b.t_end_us));
    out
}
