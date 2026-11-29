//! Conditions, as HA's `helpers/condition/` evaluates and traces them: `state`, `numeric_state`,
//! `template`, `trigger`, `and`/`or`/`not`, and the shorthands (a template string, `- and: [...]`).

use std::sync::Arc;

use chrono::{DateTime, Datelike, NaiveTime, Utc};
use serde_json::{Map, Value, json};

use crate::config::{Core, Zone};
use crate::script::{render_complex, signed_time_period, time_period};
use crate::state::{States, iso};
use crate::sun::{self, SunEvent};
use crate::template;
use crate::trace::{ElementRef, Recorder};

pub const WEEKDAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

#[derive(Debug, Clone)]
pub enum TimeBound {
    Fixed(NaiveTime),
    Entity(String),
}

#[derive(Debug, Clone)]
pub enum Condition {
    And(Vec<Condition>),
    Or(Vec<Condition>),
    Not(Vec<Condition>),
    State {
        entity_ids: Vec<String>,
        states: Vec<Value>,
        attribute: Option<String>,
        match_any: bool,
        /// `for:`, a duration or a template of one.
        for_: Option<Value>,
    },
    NumericState {
        entity_ids: Vec<String>,
        above: Option<Value>,
        below: Option<Value>,
        attribute: Option<String>,
        value_template: Option<String>,
    },
    Template(String),
    /// The automation's trigger has one of these ids.
    Trigger(Vec<String>),
    Time {
        after: Option<TimeBound>,
        before: Option<TimeBound>,
        weekdays: Option<Vec<String>>,
    },
    Sun {
        before: Option<SunEvent>,
        after: Option<SunEvent>,
        before_offset: chrono::Duration,
        after_offset: chrono::Duration,
    },
    Zone {
        entity_ids: Vec<String>,
        zones: Vec<String>,
    },
}

/// `cv.entity_ids`: a list, or a comma-separated string.
pub fn entity_ids(v: &Value) -> Vec<String> {
    match v {
        Value::String(s) => s
            .split(',')
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect(),
        Value::Array(a) => a
            .iter()
            .filter_map(|x| x.as_str().map(|s| s.trim().to_lowercase()))
            .collect(),
        _ => vec![],
    }
}

impl Condition {
    pub fn parse(v: &Value) -> Result<Self, String> {
        if let Some(t) = v.as_str() {
            return Ok(Self::Template(t.into()));
        }
        let m = v.as_object().ok_or("expected a condition")?;
        let list = |key: &str| -> Result<Vec<Condition>, String> {
            match m.get(key) {
                Some(Value::Array(a)) => a.iter().map(Self::parse).collect(),
                Some(single) => Ok(vec![Self::parse(single)?]),
                None => Ok(vec![]),
            }
        };
        // `- and: [...]` shorthand
        for (key, make) in [
            ("and", Self::And as fn(_) -> _),
            ("or", Self::Or),
            ("not", Self::Not),
        ] {
            if m.contains_key(key) && !m.contains_key("condition") {
                return Ok(make(list(key)?));
            }
        }
        let kind = m
            .get("condition")
            .and_then(Value::as_str)
            .ok_or("condition: required key missing")?;
        let opt_str = |k: &str| m.get(k).and_then(Value::as_str).map(String::from);
        Ok(match kind {
            "and" => Self::And(list("conditions")?),
            "or" => Self::Or(list("conditions")?),
            "not" => Self::Not(list("conditions")?),
            "state" => {
                let states = match m.get("state") {
                    Some(Value::Array(a)) => a.clone(),
                    Some(s) => vec![s.clone()],
                    None => return Err("state condition: required key 'state' missing".into()),
                };
                Self::State {
                    entity_ids: entity_ids(m.get("entity_id").unwrap_or(&Value::Null)),
                    states,
                    attribute: opt_str("attribute"),
                    match_any: m.get("match").and_then(Value::as_str) == Some("any"),
                    for_: m.get("for").cloned(),
                }
            }
            "numeric_state" => {
                if !m.contains_key("above") && !m.contains_key("below") {
                    return Err(
                        "numeric_state condition: must contain at least one of below, above".into(),
                    );
                }
                Self::NumericState {
                    entity_ids: entity_ids(m.get("entity_id").unwrap_or(&Value::Null)),
                    above: m.get("above").cloned(),
                    below: m.get("below").cloned(),
                    attribute: opt_str("attribute"),
                    value_template: opt_str("value_template"),
                }
            }
            "template" => Self::Template(
                opt_str("value_template")
                    .ok_or("template condition: required key 'value_template' missing")?,
            ),
            "trigger" => Self::Trigger(match m.get("id") {
                Some(Value::Array(a)) => a.iter().map(id_string).collect(),
                Some(id) => vec![id_string(id)],
                None => return Err("trigger condition: required key 'id' missing".into()),
            }),
            "time" => {
                let after = m.get("after").map(parse_time_bound).transpose()?;
                let before = m.get("before").map(parse_time_bound).transpose()?;
                let weekdays = m.get("weekday").map(parse_weekdays).transpose()?;
                if after.is_none() && before.is_none() && weekdays.is_none() {
                    return Err(
                        "time condition: must contain at least one of after, before, weekday"
                            .into(),
                    );
                }
                Self::Time {
                    after,
                    before,
                    weekdays,
                }
            }
            "sun" => {
                let parse_event = |k: &str| -> Result<Option<SunEvent>, String> {
                    m.get(k)
                        .map(|v| {
                            v.as_str()
                                .ok_or_else(|| format!("sun condition: '{k}' must be a string"))
                                .and_then(SunEvent::parse)
                        })
                        .transpose()
                };
                let parse_offset = |k: &str| -> Result<chrono::Duration, String> {
                    match m.get(k) {
                        None | Some(Value::Null) => Ok(chrono::Duration::zero()),
                        Some(v) => signed_time_period(v)
                            .map(|s| chrono::Duration::microseconds((s * 1e6).round() as i64))
                            .map_err(|e| format!("sun condition: {e}")),
                    }
                };
                let before = parse_event("before")?;
                let after = parse_event("after")?;
                if before.is_none() && after.is_none() {
                    return Err("sun condition: must contain at least one of before, after".into());
                }
                Self::Sun {
                    before,
                    after,
                    before_offset: parse_offset("before_offset")?,
                    after_offset: parse_offset("after_offset")?,
                }
            }
            "zone" => {
                let ents = entity_ids(
                    m.get("entity_id")
                        .ok_or("zone condition: required key 'entity_id' missing")?,
                );
                let zones = entity_ids(
                    m.get("zone")
                        .ok_or("zone condition: required key 'zone' missing")?,
                );
                if ents.is_empty() {
                    return Err("zone condition: entity_id cannot be empty".into());
                }
                if zones.is_empty() {
                    return Err("zone condition: zone cannot be empty".into());
                }
                Self::Zone {
                    entity_ids: ents,
                    zones,
                }
            }
            // shortcut: device… conditions come with the configs that use them.
            other => return Err(format!("condition type '{other}' is not supported yet")),
        })
    }
}

/// What a condition is evaluated against.
pub struct Eval<'a> {
    pub states: &'a Arc<States>,
    pub vars: &'a Map<String, Value>,
    pub trace: Option<&'a Recorder>,
    pub core: Option<&'a Core>,
}

impl Eval<'_> {
    fn element(&self, path: &str) -> Option<ElementRef> {
        self.trace.map(|t| t.element(path, Some(self.vars)))
    }

    fn set(&self, at: &Option<ElementRef>, result: Value) {
        if let (Some(t), Some(at)) = (self.trace, at) {
            t.set_result(at, result);
        }
    }

    fn update(&self, at: &Option<ElementRef>, result: Value) {
        if let (Some(t), Some(at)) = (self.trace, at) {
            t.update_result(at, result);
        }
    }

    fn error(&self, at: &Option<ElementRef>, e: &str) {
        if let (Some(t), Some(at)) = (self.trace, at) {
            t.set_error(at, e);
        }
    }
}

impl Condition {
    /// Check, tracing at `path` (HA's `ConditionChecker.async_check`). `reuse`: the element of a
    /// `condition` step, which the condition writes its result into instead of a new one.
    /// `Err` is HA's `ConditionError`: nothing decided and something failed.
    pub fn check(&self, ev: &Eval, path: &str, reuse: Option<ElementRef>) -> Result<bool, String> {
        let at = reuse.or_else(|| ev.element(path));
        let r = self.check_inner(ev, path, &at);
        match &r {
            Ok(b) => ev.update(&at, json!({"result": b})),
            Err(e) => ev.error(&at, e),
        }
        r
    }

    fn check_inner(&self, ev: &Eval, path: &str, at: &Option<ElementRef>) -> Result<bool, String> {
        match self {
            Self::And(cs) | Self::Or(cs) | Self::Not(cs) => {
                let (name, stop_on, stop_value) = match self {
                    Self::And(_) => ("and", false, false),
                    Self::Or(_) => ("or", true, true),
                    _ => ("not", true, false),
                };
                let mut errors = vec![];
                for (i, c) in cs.iter().enumerate() {
                    match c.check(ev, &format!("{path}/conditions/{i}"), None) {
                        Ok(b) if b == stop_on => return Ok(stop_value),
                        Ok(_) => {}
                        Err(e) => errors.push(format!(
                            "In '{name}' (item {} of {}):\n  {e}",
                            i + 1,
                            cs.len()
                        )),
                    }
                }
                if !errors.is_empty() {
                    return Err(errors.join("\n"));
                }
                Ok(!stop_value)
            }
            Self::State {
                entity_ids,
                states,
                attribute,
                match_any,
                for_,
            } => {
                let mut result = !match_any;
                let mut errors = vec![];
                for (i, id) in entity_ids.iter().enumerate() {
                    let el = ev.element(&format!("{path}/entity_id/{i}"));
                    match state(ev, &el, id, states, attribute.as_deref(), for_.as_ref()) {
                        Ok(true) => result = true,
                        Ok(false) if !match_any => return Ok(false),
                        Ok(false) => {}
                        Err(e) => {
                            ev.error(&el, &e);
                            errors.push(format!(
                                "In 'state' (item {} of {}):\n  {e}",
                                i + 1,
                                entity_ids.len()
                            ));
                        }
                    }
                }
                if !errors.is_empty() {
                    return Err(errors.join("\n"));
                }
                Ok(result)
            }
            Self::NumericState {
                entity_ids,
                above,
                below,
                attribute,
                value_template,
            } => {
                let mut errors = vec![];
                for (i, id) in entity_ids.iter().enumerate() {
                    let el = ev.element(&format!("{path}/entity_id/{i}"));
                    match numeric_state(
                        ev,
                        &el,
                        id,
                        above,
                        below,
                        attribute.as_deref(),
                        value_template.as_deref(),
                    ) {
                        Ok(true) => {}
                        Ok(false) => return Ok(false),
                        Err(e) => {
                            ev.error(&el, &e);
                            errors.push(format!(
                                "In 'numeric_state' (item {} of {}):\n  {e}",
                                i + 1,
                                entity_ids.len()
                            ));
                        }
                    }
                }
                if !errors.is_empty() {
                    return Err(errors.join("\n"));
                }
                Ok(true)
            }
            Self::Template(tpl) => {
                let vars = Value::Object(ev.vars.clone());
                let (text, listeners) = template::render(ev.states, tpl, &vars, false)
                    .map_err(|e| format!("In 'template' condition: {e}"))?;
                let result = text.to_lowercase() == "true";
                ev.set(
                    at,
                    json!({"result": result, "entities": listeners.entities}),
                );
                Ok(result)
            }
            Self::Trigger(ids) => Ok(ev.vars.get("trigger").is_some_and(|t| {
                t.get("id")
                    .is_some_and(|id| ids.iter().any(|i| *id == Value::String(i.clone())))
            })),
            Self::Time {
                after,
                before,
                weekdays,
            } => time_condition(
                ev,
                at,
                after.as_ref(),
                before.as_ref(),
                weekdays.as_deref(),
                template::now_utc(),
                &template::local_tz(),
            ),
            Self::Sun {
                before,
                after,
                before_offset,
                after_offset,
            } => Ok(eval_sun(
                ev,
                at,
                Utc::now(),
                *before,
                *after,
                *before_offset,
                *after_offset,
            )),
            Self::Zone { entity_ids, zones } => Ok(eval_zone(ev, at, entity_ids, zones)),
        }
    }
}

/// HA's `components/zone/condition.py` `zone()`.
fn eval_zone(ev: &Eval, at: &Option<ElementRef>, entity_ids: &[String], zones: &[String]) -> bool {
    let pass = entity_ids.iter().all(|eid| {
        let Some(ent) = ev.states.get(eid) else {
            return false;
        };
        if matches!(ent.state.as_str(), "unknown" | "unavailable") {
            return false;
        }
        zones.iter().any(|zid| {
            let Some(z) = ev.states.get(zid) else {
                return false;
            };
            if let (Some(lat), Some(lon), Some(z_lat), Some(z_lon), Some(z_rad)) = (
                ent.attributes.get("latitude").and_then(Value::as_f64),
                ent.attributes.get("longitude").and_then(Value::as_f64),
                z.attributes.get("latitude").and_then(Value::as_f64),
                z.attributes.get("longitude").and_then(Value::as_f64),
                z.attributes.get("radius").and_then(Value::as_f64),
            ) {
                let acc = ent
                    .attributes
                    .get("gps_accuracy")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                return crate::zone::in_zone(z_lat, z_lon, z_rad, lat, lon, acc);
            }
            if zid == "zone.home" && ent.state == "home" {
                return true;
            }
            if z.attributes
                .get("friendly_name")
                .and_then(Value::as_str)
                .is_some_and(|n| n == ent.state)
            {
                return true;
            }
            ent.attributes
                .get("in_zones")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|x| x.as_str() == Some(zid.as_str())))
        })
    });
    ev.set(at, json!({"result": pass}));
    pass
}

/// HA's `components/sun/condition.py` `sun()` evaluated at `now`.
fn eval_sun(
    ev: &Eval,
    at: &Option<ElementRef>,
    now: DateTime<Utc>,
    before: Option<SunEvent>,
    after: Option<SunEvent>,
    before_offset: chrono::Duration,
    after_offset: chrono::Duration,
) -> bool {
    let default_core = Core::default();
    let core = ev.core.unwrap_or(&default_core);
    let obs = sun::Observer::from_core(core);
    let today = (now + core.tz.offset(now)).date_naive();
    let local_date = |dt: DateTime<Utc>| (dt + core.tz.offset(dt)).date_naive();

    let has_sunrise = before == Some(SunEvent::Sunrise) || after == Some(SunEvent::Sunrise);
    let has_sunset = before == Some(SunEvent::Sunset) || after == Some(SunEvent::Sunset);

    let mut sunrise = has_sunrise.then(|| sun::sunrise(obs, today)).flatten();
    let mut sunset = has_sunset.then(|| sun::sunset(obs, today)).flatten();

    if has_sunrise && sunrise.is_some_and(|sr| today > local_date(sr)) {
        sunrise = today
            .succ_opt()
            .and_then(|tomorrow| sun::sunrise(obs, tomorrow));
    }
    if has_sunset && sunset.is_some_and(|ss| today > local_date(ss)) {
        sunset = today
            .succ_opt()
            .and_then(|tomorrow| sun::sunset(obs, tomorrow));
    }

    if has_sunrise && sunrise.is_none() {
        ev.set(at, json!({"result": false, "message": "no sunrise today"}));
        return false;
    }
    if has_sunset && sunset.is_none() {
        ev.set(at, json!({"result": false, "message": "no sunset today"}));
        return false;
    }

    let event_time = |e: SunEvent| match e {
        SunEvent::Sunrise => sunrise.unwrap(),
        SunEvent::Sunset => sunset.unwrap(),
    };

    if before == Some(SunEvent::Sunrise) && after == Some(SunEvent::Sunset) {
        let wanted_before = event_time(SunEvent::Sunrise) + before_offset;
        let wanted_after = event_time(SunEvent::Sunset) + after_offset;
        ev.set(
            at,
            json!({
                "wanted_time_before": iso(wanted_before),
                "wanted_time_after": iso(wanted_after),
            }),
        );
        return now < wanted_before || now > wanted_after;
    }

    let mut trace_obj = Map::new();
    let mut pass = true;
    if let Some(b) = before {
        let wanted_before = event_time(b) + before_offset;
        trace_obj.insert("wanted_time_before".into(), iso(wanted_before).into());
        if now > wanted_before {
            pass = false;
        }
    }
    if pass && let Some(a) = after {
        let wanted_after = event_time(a) + after_offset;
        trace_obj.insert("wanted_time_after".into(), iso(wanted_after).into());
        if now < wanted_after {
            pass = false;
        }
    }
    if !trace_obj.is_empty() {
        ev.set(at, Value::Object(trace_obj));
    }
    pass
}

/// `cv.string`: a trigger id written as a number is its text.
pub fn id_string(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), String::from)
}

/// HA's `condition.state` for one entity.
fn state(
    ev: &Eval,
    at: &Option<ElementRef>,
    entity_id: &str,
    wanted: &[Value],
    attribute: Option<&str>,
    for_: Option<&Value>,
) -> Result<bool, String> {
    let s = ev
        .states
        .get(entity_id)
        .ok_or_else(|| format!("In 'state' condition: unknown entity {entity_id}"))?;
    let value = match attribute {
        Some(a) => match s.attributes.get(a) {
            Some(v) => v.clone(),
            None => {
                ev.set(at, json!({"result": false, "message": format!("attribute '{a}' of entity {entity_id} does not exist")}));
                return Ok(false);
            }
        },
        None => Value::String(s.state.clone()),
    };
    let mut is_state = false;
    let mut wanted_value = Value::Null;
    for w in wanted {
        wanted_value = w.clone();
        // A wanted state naming an input entity (`input_select.x`) means that entity's state.
        if let Some(id) = w
            .as_str()
            .filter(|id| id.starts_with("input_") && id.contains('.'))
        {
            let other = ev.states.get(id).ok_or_else(|| {
                format!("In 'state' condition: the 'state' entity {id} is unavailable")
            })?;
            wanted_value = Value::String(other.state.clone());
        }
        is_state = value == wanted_value;
        if is_state {
            break;
        }
    }
    let Some(for_) = for_.filter(|_| is_state) else {
        ev.set(
            at,
            json!({"result": is_state, "state": value, "wanted_state": wanted_value}),
        );
        return Ok(is_state);
    };
    let secs = render_complex(ev.states, for_, ev.vars)
        .map_err(|e| format!("In 'state' condition: template error: {e}"))
        .and_then(|v| {
            time_period(&v).map_err(|e| format!("In 'state' condition: schema error: {e}"))
        })?;
    // HA traces the instant the state must have changed before, as `duration`.
    let since = chrono::Utc::now() - chrono::Duration::microseconds((secs * 1e6) as i64);
    let ok = since > s.last_changed;
    ev.set(
        at,
        json!({"result": ok, "state": value, "duration": iso(since)}),
    );
    Ok(ok)
}

/// HA's `condition.async_numeric_state` for one entity.
fn numeric_state(
    ev: &Eval,
    at: &Option<ElementRef>,
    entity_id: &str,
    above: &Option<Value>,
    below: &Option<Value>,
    attribute: Option<&str>,
    value_template: Option<&str>,
) -> Result<bool, String> {
    let err = |m: String| format!("In 'numeric_state' condition: {m}");
    let s = ev
        .states
        .get(entity_id)
        .ok_or_else(|| err(format!("unknown entity {entity_id}")))?;
    if let Some(a) = attribute
        && !s.attributes.contains_key(a)
    {
        ev.set(at, json!({"result": false, "message": format!("attribute '{a}' of entity {entity_id} does not exist")}));
        return Ok(false);
    }
    let value: Value = match value_template {
        Some(tpl) => {
            let mut vars = ev.vars.clone();
            vars.insert("state".into(), s.json());
            let (text, _) = template::render(ev.states, tpl, &Value::Object(vars), false)
                .map_err(|e| err(format!("template error: {e}")))?;
            template::result(tpl, &text)
        }
        None => match attribute {
            Some(a) => s.attributes.get(a).cloned().unwrap_or(Value::Null),
            None => Value::String(s.state.clone()),
        },
    };
    if value.is_null() || value == "unavailable" || value == "unknown" {
        let shown = value
            .as_str()
            .map_or_else(|| "None".to_string(), String::from);
        ev.set(at, json!({"result": false, "message": format!("value '{shown}' is non-numeric and treated as False")}));
        return Ok(false);
    }
    let fvalue = match &value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        Value::Bool(b) => Some(*b as u8 as f64),
        _ => None,
    }
    .ok_or_else(|| {
        err(format!(
            "entity {entity_id} state '{}' cannot be processed as a number",
            value.as_str().unwrap_or(&value.to_string())
        ))
    })?;
    // A bound is a number, or an entity whose state is the bound.
    let bound = |b: &Value, which: &str| -> Result<Option<f64>, String> {
        match b {
            Value::Number(n) => Ok(n.as_f64()),
            Value::String(id) => {
                let s = ev
                    .states
                    .get(id)
                    .ok_or_else(|| err(format!("unknown '{which}' entity {id}")))?;
                if s.state == "unavailable" || s.state == "unknown" {
                    return Ok(None);
                }
                s.state.parse().map(Some).map_err(|_| {
                    err(format!(
                        "the '{which}' entity {id} state '{}' cannot be processed as a number",
                        s.state
                    ))
                })
            }
            _ => Ok(None),
        }
    };
    if let Some(b) = below {
        match bound(b, "below")? {
            None => return Ok(false),
            Some(b) if fvalue >= b => {
                ev.set(
                    at,
                    json!({"result": false, "state": fvalue, "wanted_state_below": b}),
                );
                return Ok(false);
            }
            _ => {}
        }
    }
    if let Some(a) = above {
        match bound(a, "above")? {
            None => return Ok(false),
            Some(a) if fvalue <= a => {
                ev.set(
                    at,
                    json!({"result": false, "state": fvalue, "wanted_state_above": a}),
                );
                return Ok(false);
            }
            _ => {}
        }
    }
    ev.set(at, json!({"result": true, "state": fvalue}));
    Ok(true)
}

fn parse_naive_time(s: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(s, "%H:%M:%S%.f")
        .or_else(|_| NaiveTime::parse_from_str(s, "%H:%M:%S"))
        .or_else(|_| NaiveTime::parse_from_str(s, "%H:%M"))
        .ok()
}

fn parse_time_bound(v: &Value) -> Result<TimeBound, String> {
    match v {
        Value::String(s) => {
            if let Some(t) = parse_naive_time(s) {
                Ok(TimeBound::Fixed(t))
            } else if s.contains('.') {
                Ok(TimeBound::Entity(s.trim().to_lowercase()))
            } else {
                Err(format!("time condition: invalid time or entity_id '{s}'"))
            }
        }
        // YAML 1.1 turns unquoted `08:00:00` into seconds since midnight.
        Value::Number(n) => n
            .as_u64()
            .and_then(|s| u32::try_from(s).ok())
            .and_then(|s| NaiveTime::from_num_seconds_from_midnight_opt(s, 0))
            .map(TimeBound::Fixed)
            .ok_or_else(|| format!("time condition: invalid time value {v}")),
        _ => Err(format!("time condition: invalid time value {v}")),
    }
}

pub fn parse_weekdays(v: &Value) -> Result<Vec<String>, String> {
    let items = match v {
        Value::Array(a) => a.as_slice(),
        other => std::slice::from_ref(other),
    };
    items
        .iter()
        .map(|d| {
            let s = d
                .as_str()
                .map(|x| x.trim().to_lowercase())
                .ok_or_else(|| format!("time condition: invalid weekday {d}"))?;
            if !WEEKDAYS.iter().any(|w| *w == s) {
                return Err(format!("time condition: invalid weekday '{s}'"));
            }
            Ok(s)
        })
        .collect()
}

fn resolve_time_bound(
    ev: &Eval,
    bound: &TimeBound,
    which: &str,
    tz: &Zone,
) -> Result<Option<NaiveTime>, String> {
    match bound {
        TimeBound::Fixed(t) => Ok(Some(*t)),
        TimeBound::Entity(id) => {
            let s = ev
                .states
                .get(id)
                .ok_or_else(|| format!("In 'time' condition: unknown '{which}' entity {id}"))?;
            if s.state == "unavailable" || s.state == "unknown" {
                return Err(format!(
                    "In 'time' condition: '{which}' entity {id} is {}",
                    s.state
                ));
            }
            if id.starts_with("input_datetime.") {
                // HA's time condition checks `has_time` on input_datetime; without it, no bound.
                if s.attributes.get("has_time").and_then(Value::as_bool) != Some(true) {
                    return Ok(None);
                }
                let h = s
                    .attributes
                    .get("hour")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u32;
                let m = s
                    .attributes
                    .get("minute")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u32;
                let sec = s
                    .attributes
                    .get("second")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u32;
                return NaiveTime::from_hms_opt(h, m, sec)
                    .map(Some)
                    .ok_or_else(|| format!("In 'time' condition: invalid time on {id}"));
            }
            if let Ok(dt) = DateTime::parse_from_rfc3339(&s.state) {
                let utc = dt.with_timezone(&Utc);
                return Ok(Some((utc + tz.offset(utc)).time()));
            }
            parse_naive_time(&s.state).map(Some).ok_or_else(|| {
                format!(
                    "In 'time' condition: '{which}' entity {id} state '{}' is not a valid time",
                    s.state
                )
            })
        }
    }
}

fn time_condition(
    ev: &Eval,
    at: &Option<ElementRef>,
    after: Option<&TimeBound>,
    before: Option<&TimeBound>,
    weekdays: Option<&[String]>,
    now: DateTime<Utc>,
    tz: &Zone,
) -> Result<bool, String> {
    let local = now + tz.offset(now);
    if let Some(days) = weekdays {
        let today = WEEKDAYS[local.weekday().num_days_from_monday() as usize];
        if !days.iter().any(|d| d == today) {
            ev.set(at, json!({"result": false}));
            return Ok(false);
        }
    }
    let after_t = after
        .map(|b| resolve_time_bound(ev, b, "after", tz))
        .transpose()?
        .flatten();
    let before_t = before
        .map(|b| resolve_time_bound(ev, b, "before", tz))
        .transpose()?
        .flatten();
    let now_t = local.time();
    let result = match (after_t, before_t) {
        (Some(a), Some(b)) if a > b => now_t >= a || now_t < b,
        (Some(a), Some(b)) => now_t >= a && now_t < b,
        (Some(a), None) => now_t >= a,
        (None, Some(b)) => now_t < b,
        (None, None) => true,
    };
    ev.set(at, json!({"result": result}));
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Context;
    use crate::trace::Traces;

    fn states() -> Arc<States> {
        let s = Arc::new(States::default());
        let set = |id: &str, st: &str, a: Value| {
            s.set(id, st, a.as_object().unwrap().clone(), Context::new(None))
        };
        set("switch.fan", "off", json!({}));
        set("sensor.t", "21.5", json!({"unit": "C"}));
        set("sensor.limit", "22", json!({}));
        set("binary_sensor.door", "unavailable", json!({}));
        s
    }

    fn check(cond: Value) -> (Result<bool, String>, Value) {
        let s = states();
        let traces = Traces::default();
        let rec = traces.start("script", "t", json!({}), Context::new(None));
        let run = rec.run_id();
        let vars = Map::new();
        let ev = Eval {
            states: &s,
            vars: &vars,
            trace: Some(&rec),
            core: None,
        };
        let r = Condition::parse(&cond).unwrap().check(&ev, "c", None);
        rec.finish("finished", None);
        (r, traces.get("script", "t", &run).unwrap()["trace"].clone())
    }

    #[test]
    fn state_condition_traces_like_ha() {
        // The recorded blink choose: entity fan "off", wanted "on".
        let (r, t) = check(json!({"condition": "state", "entity_id": "switch.fan", "state": "on"}));
        assert_eq!(r, Ok(false));
        assert_eq!(t["c"][0]["result"], json!({"result": false}));
        assert_eq!(
            t["c/entity_id/0"][0]["result"],
            json!({"result": false, "state": "off", "wanted_state": "on"})
        );
        let (r, _) = check(
            json!({"condition": "state", "entity_id": ["switch.fan", "sensor.t"], "state": ["off", "21.5"]}),
        );
        assert_eq!(r, Ok(true));
        let (r, _) = check(
            json!({"condition": "state", "entity_id": "switch.fan, sensor.t", "state": "off", "match": "any"}),
        );
        assert_eq!(r, Ok(true));
        let (r, t) =
            check(json!({"condition": "state", "entity_id": "switch.nope", "state": "on"}));
        assert!(r.unwrap_err().contains("unknown entity switch.nope"));
        assert!(t["c/entity_id/0"][0]["error"].is_string());
    }

    #[test]
    fn numeric_template_and_compound() {
        let (r, t) = check(
            json!({"condition": "numeric_state", "entity_id": "sensor.t", "above": 21, "below": "sensor.limit"}),
        );
        assert_eq!(r, Ok(true));
        assert_eq!(
            t["c/entity_id/0"][0]["result"],
            json!({"result": true, "state": 21.5})
        );
        let (r, t) =
            check(json!({"condition": "numeric_state", "entity_id": "sensor.t", "above": 22}));
        assert_eq!(r, Ok(false));
        assert_eq!(
            t["c/entity_id/0"][0]["result"],
            json!({"result": false, "state": 21.5, "wanted_state_above": 22.0})
        );
        let (r, _) = check(
            json!({"condition": "numeric_state", "entity_id": "binary_sensor.door", "below": 1}),
        );
        assert_eq!(r, Ok(false));
        let (r, t) = check(json!("{{ is_state('switch.fan', 'off') }}"));
        assert_eq!(r, Ok(true));
        assert_eq!(
            t["c"][0]["result"],
            json!({"result": true, "entities": ["switch.fan"]})
        );
        let (r, t) = check(json!({"condition": "or", "conditions": [
            {"condition": "state", "entity_id": "switch.fan", "state": "on"},
            {"condition": "template", "value_template": "{{ true }}"}]}));
        assert_eq!(r, Ok(true));
        assert_eq!(
            t["c/conditions/1"][0]["result"],
            json!({"result": true, "entities": []})
        );
        let (r, _) = check(
            json!({"not": [{"condition": "state", "entity_id": "switch.fan", "state": "on"}]}),
        );
        assert_eq!(r, Ok(true));
        assert!(
            Condition::parse(
                &json!({"condition": "device", "device_id": "abc", "domain": "light", "entity_id": "light.a", "type": "is_on"})
            )
            .is_err()
        );
        assert!(
            Condition::parse(
                &json!({"condition": "zone", "entity_id": "person.a", "zone": "zone.home"})
            )
            .is_ok()
        );
        assert!(Condition::parse(&json!({"condition": "sun"})).is_err());
        assert!(Condition::parse(&json!({"condition": "sun", "after": "sunset"})).is_ok());

        let states = Arc::new(States::default());
        let obj = |v: Value| v.as_object().unwrap().clone();
        states.set(
            "zone.home",
            "0",
            obj(json!({"latitude": 51.5074, "longitude": -0.1278, "radius": 100.0, "friendly_name": "Home"})),
            crate::state::Context::new(None),
        );
        states.set(
            "person.alice",
            "home",
            obj(json!({"in_zones": ["zone.home"]})),
            crate::state::Context::new(None),
        );
        states.set(
            "device_tracker.gps",
            "not_home",
            obj(json!({"latitude": 51.5074, "longitude": -0.1278, "gps_accuracy": 10.0})),
            crate::state::Context::new(None),
        );
        states.set(
            "device_tracker.far",
            "not_home",
            obj(json!({"latitude": 51.6, "longitude": -0.3, "gps_accuracy": 10.0})),
            crate::state::Context::new(None),
        );
        let ev = Eval {
            states: &states,
            vars: &Map::new(),
            trace: None,
            core: None,
        };
        assert_eq!(
            Condition::parse(
                &json!({"condition": "zone", "entity_id": "person.alice", "zone": "zone.home"})
            )
            .unwrap()
            .check(&ev, "c/0", None),
            Ok(true)
        );
        assert_eq!(
            Condition::parse(
                &json!({"condition": "zone", "entity_id": "device_tracker.gps", "zone": "zone.home"})
            )
            .unwrap()
            .check(&ev, "c/1", None),
            Ok(true)
        );
        assert_eq!(
            Condition::parse(
                &json!({"condition": "zone", "entity_id": "device_tracker.far", "zone": "zone.home"})
            )
            .unwrap()
            .check(&ev, "c/2", None),
            Ok(false)
        );
    }

    #[test]
    fn sun_conditions_match_ha_fixture() {
        let raw = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../compat/fixtures/step2/pr5-sun.json"
        ))
        .expect("read pr5-sun.json");
        let fix: Value = serde_json::from_str(&raw).expect("parse pr5-sun.json");
        let core = Core {
            latitude: fix["location"]["latitude"].clone(),
            longitude: fix["location"]["longitude"].clone(),
            elevation: fix["location"]["elevation"].clone(),
            ..Default::default()
        };
        let s = states();
        let vars = Map::new();
        let ev = Eval {
            states: &s,
            vars: &vars,
            trace: None,
            core: Some(&core),
        };
        for case in fix["sun_conditions"].as_array().unwrap() {
            let cond = Condition::parse(&case["config"]).unwrap();
            let Condition::Sun {
                before,
                after,
                before_offset,
                after_offset,
            } = cond
            else {
                panic!("expected Sun condition");
            };
            for (ts, expected) in case["results"].as_object().unwrap() {
                let now: DateTime<Utc> = ts.parse().unwrap();
                let got = eval_sun(&ev, &None, now, before, after, before_offset, after_offset);
                assert_eq!(
                    got,
                    expected.as_bool().unwrap(),
                    "config={} at {ts}",
                    case["config"]
                );
            }
        }
    }

    #[test]
    fn trigger_and_state_for() {
        let s = states();
        let mut vars = Map::new();
        vars.insert("trigger".into(), json!({"id": "door", "idx": "0"}));
        let ev = Eval {
            states: &s,
            vars: &vars,
            trace: None,
            core: None,
        };
        let check = |c: Value| Condition::parse(&c).unwrap().check(&ev, "c", None);
        assert_eq!(
            check(json!({"condition": "trigger", "id": "door"})),
            Ok(true)
        );
        assert_eq!(
            check(json!({"condition": "trigger", "id": ["a", "door"]})),
            Ok(true)
        );
        assert_eq!(check(json!({"condition": "trigger", "id": "a"})), Ok(false));
        // switch.fan has been "off" for a moment, not for an hour
        let fan = |f: Value| json!({"condition": "state", "entity_id": "switch.fan", "state": "off", "for": f});
        assert_eq!(check(fan(json!({"hours": 1}))), Ok(false));
        assert_eq!(check(fan(json!(0))), Ok(true));
        assert_eq!(check(fan(json!("{{ 0 }}"))), Ok(true));
        assert!(
            check(fan(json!("nope")))
                .unwrap_err()
                .contains("schema error")
        );
    }

    #[test]
    fn time_condition_matches_ha_recording() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../compat/fixtures/step2/pr2-triggers-conditions.json"
        ))
        .unwrap();
        let s = Arc::new(States::default());
        s.set(
            "input_datetime.start",
            "08:00:00",
            Map::new(),
            Context::new(None),
        );
        s.set(
            "input_datetime.end",
            "17:00:00",
            Map::new(),
            Context::new(None),
        );
        let vars = Map::new();
        let ev = Eval {
            states: &s,
            vars: &vars,
            trace: None,
            core: None,
        };
        let utc = Zone::utc();
        for case in fixture["time_conditions"].as_array().unwrap() {
            let Condition::Time {
                after,
                before,
                weekdays,
            } = Condition::parse(&case["config"]).unwrap()
            else {
                panic!("expected time condition");
            };
            for (ts, expected) in case["results"].as_object().unwrap() {
                let now = ts.parse::<DateTime<Utc>>().unwrap();
                let got = time_condition(
                    &ev,
                    &None,
                    after.as_ref(),
                    before.as_ref(),
                    weekdays.as_deref(),
                    now,
                    &utc,
                )
                .unwrap();
                assert_eq!(
                    got,
                    expected.as_bool().unwrap(),
                    "case {} at {ts}",
                    case["config"]
                );
            }
        }

        // input_datetime with has_time=true and sensor timestamp
        s.set(
            "input_datetime.with_time",
            "08:30:00",
            json!({"has_time": true, "hour": 8, "minute": 30, "second": 0})
                .as_object()
                .unwrap()
                .clone(),
            Context::new(None),
        );
        s.set(
            "sensor.alarm",
            "2026-11-24T17:00:00+00:00",
            Map::new(),
            Context::new(None),
        );
        let Condition::Time {
            after,
            before,
            weekdays,
        } = Condition::parse(&json!({
            "condition": "time",
            "after": "input_datetime.with_time",
            "before": "sensor.alarm"
        }))
        .unwrap()
        else {
            unreachable!();
        };
        assert_eq!(
            time_condition(
                &ev,
                &None,
                after.as_ref(),
                before.as_ref(),
                weekdays.as_deref(),
                "2026-11-24T08:30:00Z".parse().unwrap(),
                &utc,
            ),
            Ok(true)
        );
        assert_eq!(
            time_condition(
                &ev,
                &None,
                after.as_ref(),
                before.as_ref(),
                weekdays.as_deref(),
                "2026-11-24T08:29:59Z".parse().unwrap(),
                &utc,
            ),
            Ok(false)
        );
        assert_eq!(
            time_condition(
                &ev,
                &None,
                after.as_ref(),
                before.as_ref(),
                weekdays.as_deref(),
                "2026-11-24T17:00:00Z".parse().unwrap(),
                &utc,
            ),
            Ok(false)
        );
    }
}
