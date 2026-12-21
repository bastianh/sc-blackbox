//! Checked conditions and how a frame is tested against them.

use prost_reflect::{DynamicMessage, FieldDescriptor, Kind, MessageDescriptor};
use sc_field_catalog::{FieldDef, Surface, Value as CatValue};
use sc_telemetry_proto::v1::{game_event::GameEventType, TelemetryStreamResponse};

use crate::spec::CondSpec;

/// The stream markers a `marker` condition may name.
pub(crate) const MARKERS: [&str; 7] = [
    bb_format::marker::CONNECTED,
    bb_format::marker::DISCONNECTED,
    bb_format::marker::UNAUTHENTICATED,
    bb_format::marker::SEQUENCE_RESET,
    bb_format::marker::STALL,
    bb_format::marker::UNDECODABLE,
    bb_format::marker::NOTE,
];

/// A value read from a frame.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Val {
    Num(f64),
    Bool(bool),
    Text(String),
    Enum { number: i32, name: String },
}

/// A literal from the rule file.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Lit {
    Num(f64),
    Bool(bool),
    Text(String),
}

/// A value and the text to show for it.
struct Reading {
    val: Option<Val>,
    text: Option<String>,
}

/// Where a `field` comes from.
#[derive(Clone, Debug)]
pub(crate) enum Source {
    Catalog(&'static FieldDef),
    /// A proto path such as `vehicle.state.name`, as field descriptors from the frame down.
    Path(Vec<FieldDescriptor>),
}

#[derive(Clone, Debug)]
pub(crate) enum Test {
    Equals(Lit),
    NotEquals(Lit),
    /// True above `limit`; once true, stays true until the value drops below `limit - hysteresis`.
    Above { limit: f64, hysteresis: f64 },
    /// True below `limit`; once true, stays true until the value rises above `limit + hysteresis`.
    Below { limit: f64, hysteresis: f64 },
}

/// A condition with the state it carries from frame to frame.
#[derive(Clone, Debug)]
pub(crate) enum Cond {
    Event { code: i32, name: String },
    Marker(String),
    Present(Vec<FieldDescriptor>),
    Compare { source: Source, test: Test, active: bool },
    Changes { source: Source, last: Option<Val> },
    All(Vec<Cond>),
    Any(Vec<Cond>),
    Not(Box<Cond>),
}

/// What a condition is tested against.
pub(crate) struct Ctx<'a> {
    pub msg: &'a TelemetryStreamResponse,
    /// Decoded only when some rule reads a proto path.
    pub dynamic: Option<&'a DynamicMessage>,
}

impl Cond {
    pub fn compile(spec: CondSpec, at_root: bool) -> Result<Self, String> {
        let CondSpec {
            event,
            marker,
            present,
            field,
            equals,
            not_equals,
            above,
            below,
            hysteresis,
            changes,
            all,
            any,
            not,
        } = spec;
        let kinds = [
            event.is_some(),
            marker.is_some(),
            present.is_some(),
            field.is_some(),
            all.is_some(),
            any.is_some(),
            not.is_some(),
        ];
        match kinds.iter().filter(|k| **k).count() {
            0 => {
                return Err(
                    "has no condition: give one of event, marker, present, field, all, any or not"
                        .into(),
                )
            }
            1 => {}
            _ => {
                return Err(
                    "has more than one condition: combine them with all = [...] or any = [...]".into(),
                )
            }
        }
        let tests = [
            equals.is_some(),
            not_equals.is_some(),
            above.is_some(),
            below.is_some(),
            changes == Some(true),
        ];
        let test_count = tests.iter().filter(|t| **t).count();
        if field.is_none() && (test_count > 0 || hysteresis.is_some()) {
            return Err("uses equals, not_equals, above, below or changes without a field".into());
        }
        if hysteresis.is_some() && above.is_none() && below.is_none() {
            return Err("uses hysteresis without above or below".into());
        }

        if let Some(name) = event {
            let upper = name.trim().to_ascii_uppercase();
            let full = if upper.starts_with("GAME_EVENT_TYPE_") {
                upper
            } else {
                format!("GAME_EVENT_TYPE_{upper}")
            };
            let code = GameEventType::from_str_name(&full)
                .filter(|t| *t != GameEventType::Unspecified)
                .ok_or_else(|| {
                    format!(
                        "names the event {name:?}; events are ACTOR_SPAWN, ACTOR_DEAD, \
                         ACTOR_ENTER_SEAT, ACTOR_LEAVE_SEAT, ACTOR_RESPAWN and ACTOR_DOWNED"
                    )
                })?;
            return Ok(Self::Event {
                code: code as i32,
                name: full.trim_start_matches("GAME_EVENT_TYPE_").to_owned(),
            });
        }
        if let Some(kind) = marker {
            if !at_root {
                return Err("uses marker inside all, any or not; a marker rule stands alone".into());
            }
            let kind = kind.trim().to_ascii_lowercase();
            if !MARKERS.contains(&kind.as_str()) {
                return Err(format!(
                    "names the marker {kind:?}; markers are {}",
                    MARKERS.join(", ")
                ));
            }
            return Ok(Self::Marker(kind));
        }
        if let Some(path) = present {
            return Ok(Self::Present(resolve_path(&path)?));
        }
        if let Some(list) = all {
            return Ok(Self::All(compile_list(list, "all")?));
        }
        if let Some(list) = any {
            return Ok(Self::Any(compile_list(list, "any")?));
        }
        if let Some(inner) = not {
            return Ok(Self::Not(Box::new(Self::compile(*inner, false)?)));
        }

        let field = field.expect("one condition kind is set");
        if test_count != 1 {
            return Err(format!(
                "field {field:?} needs exactly one of equals, not_equals, above, below or changes = true"
            ));
        }
        let source = resolve_source(&field)?;
        if changes == Some(true) {
            return Ok(Self::Changes { source, last: None });
        }
        let hysteresis = hysteresis.unwrap_or(0.0).abs();
        let test = if let Some(v) = equals {
            Test::Equals(literal(v)?)
        } else if let Some(v) = not_equals {
            Test::NotEquals(literal(v)?)
        } else if let Some(limit) = above {
            Test::Above { limit, hysteresis }
        } else {
            Test::Below {
                limit: below.expect("one test is set"),
                hysteresis,
            }
        };
        Ok(Self::Compare {
            source,
            test,
            active: false,
        })
    }

    /// Whether the condition reads proto paths, so frames must be decoded dynamically.
    pub fn needs_dynamic(&self) -> bool {
        match self {
            Self::Present(_) => true,
            Self::Compare { source, .. } | Self::Changes { source, .. } => {
                matches!(source, Source::Path(_))
            }
            Self::All(list) | Self::Any(list) => list.iter().any(Self::needs_dynamic),
            Self::Not(inner) => inner.needs_dynamic(),
            Self::Event { .. } | Self::Marker(_) => false,
        }
    }

    /// Tests a frame. Every part is tested, without short cuts, so hysteresis and change
    /// tracking see every frame. `value` gets the text of the first true part that has one.
    pub fn test(&mut self, ctx: &Ctx<'_>, value: &mut Option<String>) -> bool {
        match self {
            Self::Event { code, name } => {
                let hit = ctx
                    .msg
                    .events
                    .as_ref()
                    .is_some_and(|e| e.events.iter().any(|ev| ev.r#type == *code));
                if hit && value.is_none() {
                    *value = Some(name.clone());
                }
                hit
            }
            Self::Marker(_) => false,
            Self::Present(path) => ctx.dynamic.is_some_and(|m| present(m, path)),
            Self::Compare {
                source,
                test,
                active,
            } => {
                let reading = read(source, ctx);
                let hit = match (test, &reading.val) {
                    (Test::Equals(lit), Some(v)) => equals(v, lit, reading.text.as_deref()),
                    (Test::Equals(_), None) => false,
                    (Test::NotEquals(lit), Some(v)) => !equals(v, lit, reading.text.as_deref()),
                    (Test::NotEquals(_), None) => false,
                    (Test::Above { limit, hysteresis }, Some(v)) => match as_number(v) {
                        Some(n) if *active => n >= *limit - *hysteresis,
                        Some(n) => n > *limit,
                        None => false,
                    },
                    (Test::Below { limit, hysteresis }, Some(v)) => match as_number(v) {
                        Some(n) if *active => n <= *limit + *hysteresis,
                        Some(n) => n < *limit,
                        None => false,
                    },
                    (_, None) => false,
                };
                *active = hit;
                if hit && value.is_none() {
                    *value = reading.text;
                }
                hit
            }
            Self::Changes { source, last } => {
                let reading = read(source, ctx);
                let Some(now) = reading.val else {
                    return false; // gone for now; a change is judged when it comes back
                };
                let changed = last.as_ref().is_some_and(|l| *l != now);
                *last = Some(now);
                if changed && value.is_none() {
                    *value = reading.text;
                }
                changed
            }
            Self::All(list) => {
                let mut own = None;
                let mut all = true;
                for c in list.iter_mut() {
                    let mut v = None;
                    let hit = c.test(ctx, &mut v);
                    all &= hit;
                    if hit && own.is_none() {
                        own = v;
                    }
                }
                if all && value.is_none() {
                    *value = own;
                }
                all
            }
            Self::Any(list) => {
                let mut own = None;
                let mut any = false;
                for c in list.iter_mut() {
                    let mut v = None;
                    let hit = c.test(ctx, &mut v);
                    any |= hit;
                    if hit && own.is_none() {
                        own = v;
                    }
                }
                if any && value.is_none() {
                    *value = own;
                }
                any
            }
            Self::Not(inner) => !inner.test(ctx, &mut None),
        }
    }
}

fn compile_list(list: Vec<CondSpec>, key: &str) -> Result<Vec<Cond>, String> {
    if list.is_empty() {
        return Err(format!("has an empty {key} = []"));
    }
    list.into_iter().map(|c| Cond::compile(c, false)).collect()
}

fn literal(value: toml::Value) -> Result<Lit, String> {
    match value {
        toml::Value::Integer(i) => Ok(Lit::Num(i as f64)),
        toml::Value::Float(f) => Ok(Lit::Num(f)),
        toml::Value::Boolean(b) => Ok(Lit::Bool(b)),
        toml::Value::String(s) => Ok(Lit::Text(s)),
        other => Err(format!("compares with {other}; use a number, true, false or text")),
    }
}

/// A catalog id, or else a proto path from the frame down.
fn resolve_source(name: &str) -> Result<Source, String> {
    if let Some(def) = sc_field_catalog::field(name.trim()) {
        return Ok(Source::Catalog(def));
    }
    if !name.contains('.') && frame_desc().get_field_by_name(name.trim()).is_none() {
        return Err(format!(
            "names the field {name:?}, which is neither a catalog id (such as g_current or \
             qt_state) nor a proto path (such as vehicle.state.name)"
        ));
    }
    let path = resolve_path(name)?;
    let leaf = path.last().expect("a path has a field");
    if leaf.is_list() || leaf.is_map() || matches!(leaf.kind(), Kind::Message(_) | Kind::Bytes) {
        return Err(format!(
            "reads {name:?}, which is not a number, bool, enum or text; use present = {name:?} \
             to test that it is there"
        ));
    }
    Ok(Source::Path(path))
}

fn frame_desc() -> MessageDescriptor {
    bb_inspect::frame_descriptor()
}

/// Turns `a.b.c` into field descriptors. Every step but the last must be a single message.
fn resolve_path(path: &str) -> Result<Vec<FieldDescriptor>, String> {
    let mut message = frame_desc();
    let mut out = Vec::new();
    let parts: Vec<&str> = path.trim().split('.').collect();
    for (i, part) in parts.iter().enumerate() {
        let field = message.get_field_by_name(part).ok_or_else(|| {
            let names: Vec<String> = message.fields().map(|f| f.name().to_owned()).collect();
            format!(
                "names {path:?}, but {} has no field {part:?}; it has {}",
                message.name(),
                names.join(", ")
            )
        })?;
        if i + 1 < parts.len() {
            match field.kind() {
                Kind::Message(inner) if !field.is_list() && !field.is_map() => message = inner,
                _ => {
                    return Err(format!(
                        "names {path:?}, but {part:?} is not a message, so the path can't go on"
                    ))
                }
            }
        }
        out.push(field);
    }
    Ok(out)
}

/// Whether every message on the path is set, and the last field is set (non-empty for lists).
fn present(msg: &DynamicMessage, path: &[FieldDescriptor]) -> bool {
    let Some((first, rest)) = path.split_first() else {
        return true;
    };
    if !msg.has_field(first) {
        return false;
    }
    if rest.is_empty() {
        return true;
    }
    match msg.get_field(first).as_ref() {
        prost_reflect::Value::Message(inner) => present(inner, rest),
        _ => false,
    }
}

fn read(source: &Source, ctx: &Ctx<'_>) -> Reading {
    match source {
        Source::Catalog(def) => {
            let Some(value) = def.read(ctx.msg) else {
                return Reading { val: None, text: None };
            };
            let text = Some(sc_field_catalog::format(def, value, Surface::Title));
            let val = match value {
                CatValue::Bool(b) => Some(Val::Bool(b)),
                CatValue::Enum { ordinal, name } => Some(Val::Enum {
                    number: ordinal,
                    name: name.unwrap_or_default().to_owned(),
                }),
                CatValue::Str(s) if s.trim().is_empty() => None,
                CatValue::Str(s) => Some(Val::Text(s.to_owned())),
                CatValue::Availability { enabled, active } => enabled.then_some(Val::Bool(active)),
                other => bb_inspect::number(def, other).map(Val::Num),
            };
            Reading { val, text }
        }
        Source::Path(path) => {
            let Some(msg) = ctx.dynamic else {
                return Reading { val: None, text: None };
            };
            let val = leaf(msg, path);
            let text = val.as_ref().map(|v| match v {
                Val::Num(n) => format!("{n}"),
                Val::Bool(b) => b.to_string(),
                Val::Text(s) => s.clone(),
                Val::Enum { name, .. } => name.clone(),
            });
            Reading { val, text }
        }
    }
}

fn leaf(msg: &DynamicMessage, path: &[FieldDescriptor]) -> Option<Val> {
    let (first, rest) = path.split_first()?;
    if !rest.is_empty() {
        if !msg.has_field(first) {
            return None;
        }
        return match msg.get_field(first).as_ref() {
            prost_reflect::Value::Message(inner) => leaf(inner, rest),
            _ => None,
        };
    }
    use prost_reflect::Value as V;
    Some(match msg.get_field(first).as_ref() {
        V::F32(v) => Val::Num(f64::from(*v)),
        V::F64(v) => Val::Num(*v),
        V::I32(v) => Val::Num(f64::from(*v)),
        V::I64(v) => Val::Num(*v as f64),
        V::U32(v) => Val::Num(f64::from(*v)),
        V::U64(v) => Val::Num(*v as f64),
        V::Bool(v) => Val::Bool(*v),
        V::String(s) if s.is_empty() => return None,
        V::String(s) => Val::Text(s.clone()),
        V::EnumNumber(n) => {
            let name = match first.kind() {
                Kind::Enum(e) => e.get_value(*n).map(|v| v.name().to_owned()),
                _ => None,
            };
            Val::Enum {
                number: *n,
                name: name.unwrap_or_default(),
            }
        }
        _ => return None,
    })
}

fn as_number(v: &Val) -> Option<f64> {
    match v {
        Val::Num(n) => Some(*n),
        Val::Bool(b) => Some(f64::from(u8::from(*b))),
        Val::Enum { number, .. } => Some(f64::from(*number)),
        Val::Text(_) => None,
    }
}

/// Whether an enum member name matches `want`: the whole name, or its end after a `_`
/// (`QUANTUM_TRAVEL_STATE_TRAVELING` matches `TRAVELING`).
fn name_matches(name: &str, want: &str) -> bool {
    let name = name.to_ascii_uppercase();
    let want = want.trim().to_ascii_uppercase().replace(' ', "_");
    !want.is_empty() && (name == want || name.ends_with(&format!("_{want}")))
}

fn equals(v: &Val, lit: &Lit, text: Option<&str>) -> bool {
    let by_text = |want: &str| text.is_some_and(|t| t.trim().eq_ignore_ascii_case(want.trim()));
    match (v, lit) {
        (Val::Num(a), Lit::Num(b)) => (a - b).abs() < 1e-9,
        (Val::Num(a), Lit::Bool(b)) => (*a != 0.0) == *b,
        (Val::Bool(a), Lit::Bool(b)) => a == b,
        (Val::Bool(a), Lit::Num(b)) => f64::from(u8::from(*a)) == *b,
        (Val::Enum { number, .. }, Lit::Num(b)) => f64::from(*number) == *b,
        (Val::Enum { name, .. }, Lit::Text(want)) => name_matches(name, want) || by_text(want),
        (Val::Text(s), Lit::Text(want)) => s.trim().eq_ignore_ascii_case(want.trim()) || by_text(want),
        (_, Lit::Text(want)) => by_text(want),
        _ => false,
    }
}
