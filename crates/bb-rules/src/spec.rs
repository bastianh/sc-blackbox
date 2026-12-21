//! The TOML form of a rule file, before it is checked.

use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileSpec {
    #[serde(default)]
    pub rule: Vec<RuleSpec>,
}

/// One `[[rule]]`: its options and its condition keys side by side.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuleSpec {
    pub name: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    pub label: Option<String>,
    pub color: Option<String>,
    #[serde(default)]
    pub range: bool,
    pub cooldown: Option<DurationSpec>,
    pub min_duration: Option<DurationSpec>,
    pub join_within: Option<DurationSpec>,

    pub event: Option<String>,
    pub marker: Option<String>,
    pub present: Option<String>,
    pub field: Option<String>,
    pub equals: Option<toml::Value>,
    pub not_equals: Option<toml::Value>,
    pub above: Option<f64>,
    pub below: Option<f64>,
    pub hysteresis: Option<f64>,
    pub changes: Option<bool>,
    pub all: Option<Vec<CondSpec>>,
    pub any: Option<Vec<CondSpec>>,
    pub not: Option<Box<CondSpec>>,
}

fn yes() -> bool {
    true
}

/// A condition inside `all`, `any` or `not`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CondSpec {
    pub event: Option<String>,
    pub marker: Option<String>,
    pub present: Option<String>,
    pub field: Option<String>,
    pub equals: Option<toml::Value>,
    pub not_equals: Option<toml::Value>,
    pub above: Option<f64>,
    pub below: Option<f64>,
    pub hysteresis: Option<f64>,
    pub changes: Option<bool>,
    pub all: Option<Vec<CondSpec>>,
    pub any: Option<Vec<CondSpec>>,
    pub not: Option<Box<CondSpec>>,
}

impl RuleSpec {
    /// The rule's condition keys, as a condition.
    pub fn condition(&mut self) -> CondSpec {
        CondSpec {
            event: self.event.take(),
            marker: self.marker.take(),
            present: self.present.take(),
            field: self.field.take(),
            equals: self.equals.take(),
            not_equals: self.not_equals.take(),
            above: self.above.take(),
            below: self.below.take(),
            hysteresis: self.hysteresis.take(),
            changes: self.changes.take(),
            all: self.all.take(),
            any: self.any.take(),
            not: self.not.take(),
        }
    }
}

/// A duration: a number of milliseconds, or text such as `"500ms"`, `"2s"` or `"1.5m"`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(crate) enum DurationSpec {
    Ms(u64),
    Text(String),
}

impl DurationSpec {
    pub fn micros(&self) -> Result<u64, String> {
        match self {
            Self::Ms(ms) => Ok(ms * 1000),
            Self::Text(text) => parse_duration_us(text),
        }
    }
}

/// Parses `"250"` (milliseconds), `"250ms"`, `"2s"`, `"1.5s"` or `"2m"` into microseconds.
pub fn parse_duration_us(text: &str) -> Result<u64, String> {
    let t = text.trim();
    let (number, scale) = if let Some(n) = t.strip_suffix("ms") {
        (n, 1_000.0)
    } else if let Some(n) = t.strip_suffix('s') {
        (n, 1_000_000.0)
    } else if let Some(n) = t.strip_suffix('m') {
        (n, 60_000_000.0)
    } else {
        (t, 1_000.0)
    };
    let value: f64 = number
        .trim()
        .parse()
        .map_err(|_| format!("{text:?} is not a duration such as \"500ms\", \"2s\" or \"1m\""))?;
    if !value.is_finite() || value < 0.0 {
        return Err(format!("{text:?} is not a duration"));
    }
    Ok((value * scale).round() as u64)
}
