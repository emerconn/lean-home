//! HA's input helpers (`input_boolean`, `input_select`, `input_number`, `input_text`,
//! `input_datetime`): YAML config, `.storage/input_*` UI storage, WS CRUD (`*/list`, `*/create`,
//! `*/update`, `*/delete`), services, and state/attributes.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{Datelike, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::auth::write_store;
use crate::config::{Config, Zone};
use crate::registry::Registry;
use crate::restore::Restore;
use crate::state::{Context, States};

pub const DOMAINS: [&str; 5] = [
    "input_boolean",
    "input_select",
    "input_number",
    "input_text",
    "input_datetime",
];

pub struct Helpers {
    config_dir: PathBuf,
    tz: Zone,
    inner: Mutex<HelpersState>,
}

#[derive(Default)]
struct HelpersState {
    booleans: IndexMap<String, InputBoolean>,
    selects: IndexMap<String, InputSelect>,
    numbers: IndexMap<String, InputNumber>,
    texts: IndexMap<String, InputText>,
    datetimes: IndexMap<String, InputDatetime>,
}

#[derive(Clone)]
struct InputBoolean {
    id: String,
    name: Option<String>,
    icon: Option<String>,
    initial: Option<bool>,
    editable: bool,
    state: bool,
}

#[derive(Clone)]
struct InputSelect {
    id: String,
    name: Option<String>,
    options: Vec<String>,
    initial: Option<String>,
    icon: Option<String>,
    editable: bool,
    state: String,
}

#[derive(Clone)]
struct InputNumber {
    id: String,
    name: Option<String>,
    min: f64,
    max: f64,
    step: f64,
    mode: String,
    initial: Option<f64>,
    unit_of_measurement: Option<String>,
    icon: Option<String>,
    editable: bool,
    value: f64,
}

#[derive(Clone)]
struct InputText {
    id: String,
    name: Option<String>,
    min: usize,
    max: usize,
    mode: String,
    initial: Option<String>,
    pattern: Option<String>,
    icon: Option<String>,
    editable: bool,
    value: String,
}

#[derive(Clone)]
struct InputDatetime {
    id: String,
    name: Option<String>,
    has_date: bool,
    has_time: bool,
    initial: Option<String>,
    icon: Option<String>,
    editable: bool,
    date: Option<NaiveDate>,
    time: Option<NaiveTime>,
}

impl Helpers {
    pub fn load(
        config_dir: &Path,
        config: &Config,
        registry: &Registry,
        states: &States,
        restore: &Restore,
    ) -> Self {
        let mut inner = HelpersState::default();
        let tz = config.core.tz.clone();
        let ctx = Context::new(None);

        let restored = |eid: &str| {
            restore
                .last_state(eid, registry.entry_id(eid).as_deref())
                .and_then(|s| s["state"].as_str().map(String::from))
        };

        // Load YAML + storage for each domain.
        for (id, raw) in &config.input_booleans {
            if let Some(item) = InputBoolean::from_value(
                id,
                raw,
                false,
                restored(&format!("input_boolean.{id}")).as_deref(),
            ) {
                item.publish(states, &ctx);
                inner.booleans.insert(id.clone(), item);
            }
        }
        for raw in load_storage(config_dir, "input_boolean") {
            if let Some(id) = raw["id"].as_str().map(String::from)
                && !inner.booleans.contains_key(&id)
                && let Some(item) = InputBoolean::from_value(
                    &id,
                    &raw,
                    true,
                    restored(&format!("input_boolean.{id}")).as_deref(),
                )
            {
                item.publish(states, &ctx);
                inner.booleans.insert(id, item);
            }
        }

        for (id, raw) in &config.input_selects {
            if let Some(item) = InputSelect::from_value(
                id,
                raw,
                false,
                restored(&format!("input_select.{id}")).as_deref(),
            ) {
                item.publish(states, &ctx);
                inner.selects.insert(id.clone(), item);
            }
        }
        for raw in load_storage(config_dir, "input_select") {
            if let Some(id) = raw["id"].as_str().map(String::from)
                && !inner.selects.contains_key(&id)
                && let Some(item) = InputSelect::from_value(
                    &id,
                    &raw,
                    true,
                    restored(&format!("input_select.{id}")).as_deref(),
                )
            {
                item.publish(states, &ctx);
                inner.selects.insert(id, item);
            }
        }

        for (id, raw) in &config.input_numbers {
            if let Some(item) = InputNumber::from_value(
                id,
                raw,
                false,
                restored(&format!("input_number.{id}")).as_deref(),
            ) {
                item.publish(states, &ctx);
                inner.numbers.insert(id.clone(), item);
            }
        }
        for raw in load_storage(config_dir, "input_number") {
            if let Some(id) = raw["id"].as_str().map(String::from)
                && !inner.numbers.contains_key(&id)
                && let Some(item) = InputNumber::from_value(
                    &id,
                    &raw,
                    true,
                    restored(&format!("input_number.{id}")).as_deref(),
                )
            {
                item.publish(states, &ctx);
                inner.numbers.insert(id, item);
            }
        }

        for (id, raw) in &config.input_texts {
            if let Some(item) = InputText::from_value(
                id,
                raw,
                false,
                restored(&format!("input_text.{id}")).as_deref(),
            ) {
                item.publish(states, &ctx);
                inner.texts.insert(id.clone(), item);
            }
        }
        for raw in load_storage(config_dir, "input_text") {
            if let Some(id) = raw["id"].as_str().map(String::from)
                && !inner.texts.contains_key(&id)
                && let Some(item) = InputText::from_value(
                    &id,
                    &raw,
                    true,
                    restored(&format!("input_text.{id}")).as_deref(),
                )
            {
                item.publish(states, &ctx);
                inner.texts.insert(id, item);
            }
        }

        for (id, raw) in &config.input_datetimes {
            if let Some(item) = InputDatetime::from_value(
                id,
                raw,
                false,
                restored(&format!("input_datetime.{id}")).as_deref(),
            ) {
                item.publish(states, &tz, &ctx);
                inner.datetimes.insert(id.clone(), item);
            }
        }
        for raw in load_storage(config_dir, "input_datetime") {
            if let Some(id) = raw["id"].as_str().map(String::from)
                && !inner.datetimes.contains_key(&id)
                && let Some(item) = InputDatetime::from_value(
                    &id,
                    &raw,
                    true,
                    restored(&format!("input_datetime.{id}")).as_deref(),
                )
            {
                item.publish(states, &tz, &ctx);
                inner.datetimes.insert(id, item);
            }
        }

        Self {
            config_dir: config_dir.to_path_buf(),
            tz,
            inner: Mutex::new(inner),
        }
    }

    pub fn entity_ids(&self) -> Vec<String> {
        let g = self.inner.lock().unwrap();
        g.booleans
            .keys()
            .map(|id| format!("input_boolean.{id}"))
            .chain(g.selects.keys().map(|id| format!("input_select.{id}")))
            .chain(g.numbers.keys().map(|id| format!("input_number.{id}")))
            .chain(g.texts.keys().map(|id| format!("input_text.{id}")))
            .chain(g.datetimes.keys().map(|id| format!("input_datetime.{id}")))
            .collect()
    }

    /// Handle a WS command of the form `<domain>/<op>` if `domain` is one of the 5 helpers.
    pub fn handle_ws(
        &self,
        cmd: &str,
        msg: &Value,
        states: &States,
        user_id: &str,
    ) -> Option<Result<Value, (&'static str, String)>> {
        let (domain, op) = cmd.split_once('/')?;
        if !DOMAINS.contains(&domain) {
            return None;
        }
        let ctx = Context::new(Some(user_id.into()));
        let mut g = self.inner.lock().unwrap();
        let res = match (domain, op) {
            ("input_boolean", "list") => Ok(Value::Array(
                g.booleans
                    .values()
                    .filter(|i| i.editable)
                    .map(InputBoolean::to_storage)
                    .collect(),
            )),
            ("input_boolean", "create") => {
                let name = match req_str(msg, "name") {
                    Ok(n) => n,
                    Err(e) => return Some(Err(e)),
                };
                let id = unique_id(&slugify(name), |c| g.booleans.contains_key(c));
                let item = match InputBoolean::from_value(&id, msg, true, None) {
                    Some(i) => i,
                    None => return Some(Err(("invalid_format", "Invalid input_boolean".into()))),
                };
                let out = item.to_storage();
                item.publish(states, &ctx);
                g.booleans.insert(id, item);
                let items: Vec<_> = g
                    .booleans
                    .values()
                    .filter(|i| i.editable)
                    .map(InputBoolean::to_storage)
                    .collect();
                save_storage(&self.config_dir, "input_boolean", 1, &items);
                Ok(out)
            }
            ("input_boolean", "update") => {
                let id = match item_id(msg, "input_boolean_id") {
                    Ok(id) => id,
                    Err(e) => return Some(Err(e)),
                };
                let Some(item) = g.booleans.get_mut(id).filter(|i| i.editable) else {
                    return Some(Err((
                        "not_found",
                        format!("Unable to find input_boolean {id}"),
                    )));
                };
                if let Some(n) = msg.get("name").and_then(Value::as_str) {
                    item.name = Some(n.into());
                }
                if let Some(v) = msg.get("icon") {
                    item.icon = v.as_str().map(String::from);
                }
                if let Some(v) = msg.get("initial") {
                    item.initial = v.as_bool();
                }
                let out = item.to_storage();
                item.publish(states, &ctx);
                let items: Vec<_> = g
                    .booleans
                    .values()
                    .filter(|i| i.editable)
                    .map(InputBoolean::to_storage)
                    .collect();
                save_storage(&self.config_dir, "input_boolean", 1, &items);
                Ok(out)
            }
            ("input_boolean", "delete") => {
                let id = match item_id(msg, "input_boolean_id") {
                    Ok(id) => id,
                    Err(e) => return Some(Err(e)),
                };
                if !g.booleans.get(id).is_some_and(|i| i.editable) {
                    return Some(Err((
                        "not_found",
                        format!("Unable to find input_boolean {id}"),
                    )));
                }
                g.booleans.shift_remove(id);
                states.remove(&format!("input_boolean.{id}"));
                let items: Vec<_> = g
                    .booleans
                    .values()
                    .filter(|i| i.editable)
                    .map(InputBoolean::to_storage)
                    .collect();
                save_storage(&self.config_dir, "input_boolean", 1, &items);
                Ok(Value::Null)
            }

            ("input_select", "list") => Ok(Value::Array(
                g.selects
                    .values()
                    .filter(|i| i.editable)
                    .map(InputSelect::to_storage)
                    .collect(),
            )),
            ("input_select", "create") => {
                let name = match req_str(msg, "name") {
                    Ok(n) => n,
                    Err(e) => return Some(Err(e)),
                };
                let id = unique_id(&slugify(name), |c| g.selects.contains_key(c));
                let item = match InputSelect::from_value(&id, msg, true, None) {
                    Some(i) => i,
                    None => return Some(Err(("invalid_format", "Invalid input_select".into()))),
                };
                let out = item.to_storage();
                item.publish(states, &ctx);
                g.selects.insert(id, item);
                let items: Vec<_> = g
                    .selects
                    .values()
                    .filter(|i| i.editable)
                    .map(InputSelect::to_storage)
                    .collect();
                save_storage(&self.config_dir, "input_select", 2, &items);
                Ok(out)
            }
            ("input_select", "update") => {
                let id = match item_id(msg, "input_select_id") {
                    Ok(id) => id,
                    Err(e) => return Some(Err(e)),
                };
                let Some(item) = g.selects.get_mut(id).filter(|i| i.editable) else {
                    return Some(Err((
                        "not_found",
                        format!("Unable to find input_select {id}"),
                    )));
                };
                if let Some(n) = msg.get("name").and_then(Value::as_str) {
                    item.name = Some(n.into());
                }
                if let Some(opts) = msg.get("options").and_then(Value::as_array) {
                    let parsed: Vec<String> = opts
                        .iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect();
                    if parsed.is_empty() {
                        return Some(Err(("invalid_format", "options must not be empty".into())));
                    }
                    item.options = parsed;
                    if !item.options.contains(&item.state) {
                        item.state = item.options[0].clone();
                    }
                }
                if let Some(v) = msg.get("icon") {
                    item.icon = v.as_str().map(String::from);
                }
                if let Some(v) = msg.get("initial") {
                    item.initial = v.as_str().map(String::from);
                }
                let out = item.to_storage();
                item.publish(states, &ctx);
                let items: Vec<_> = g
                    .selects
                    .values()
                    .filter(|i| i.editable)
                    .map(InputSelect::to_storage)
                    .collect();
                save_storage(&self.config_dir, "input_select", 2, &items);
                Ok(out)
            }
            ("input_select", "delete") => {
                let id = match item_id(msg, "input_select_id") {
                    Ok(id) => id,
                    Err(e) => return Some(Err(e)),
                };
                if !g.selects.get(id).is_some_and(|i| i.editable) {
                    return Some(Err((
                        "not_found",
                        format!("Unable to find input_select {id}"),
                    )));
                }
                g.selects.shift_remove(id);
                states.remove(&format!("input_select.{id}"));
                let items: Vec<_> = g
                    .selects
                    .values()
                    .filter(|i| i.editable)
                    .map(InputSelect::to_storage)
                    .collect();
                save_storage(&self.config_dir, "input_select", 2, &items);
                Ok(Value::Null)
            }

            ("input_number", "list") => Ok(Value::Array(
                g.numbers
                    .values()
                    .filter(|i| i.editable)
                    .map(InputNumber::to_storage)
                    .collect(),
            )),
            ("input_number", "create") => {
                let name = match req_str(msg, "name") {
                    Ok(n) => n,
                    Err(e) => return Some(Err(e)),
                };
                let id = unique_id(&slugify(name), |c| g.numbers.contains_key(c));
                let item = match InputNumber::from_value(&id, msg, true, None) {
                    Some(i) => i,
                    None => return Some(Err(("invalid_format", "Invalid input_number".into()))),
                };
                let out = item.to_storage();
                item.publish(states, &ctx);
                g.numbers.insert(id, item);
                let items: Vec<_> = g
                    .numbers
                    .values()
                    .filter(|i| i.editable)
                    .map(InputNumber::to_storage)
                    .collect();
                save_storage(&self.config_dir, "input_number", 1, &items);
                Ok(out)
            }
            ("input_number", "update") => {
                let id = match item_id(msg, "input_number_id") {
                    Ok(id) => id,
                    Err(e) => return Some(Err(e)),
                };
                let Some(item) = g.numbers.get_mut(id).filter(|i| i.editable) else {
                    return Some(Err((
                        "not_found",
                        format!("Unable to find input_number {id}"),
                    )));
                };
                if let Some(n) = msg.get("name").and_then(Value::as_str) {
                    item.name = Some(n.into());
                }
                if let Some(v) = msg.get("min").and_then(Value::as_f64) {
                    item.min = v;
                }
                if let Some(v) = msg.get("max").and_then(Value::as_f64) {
                    item.max = v;
                }
                if let Some(v) = msg.get("step").and_then(Value::as_f64) {
                    item.step = v;
                }
                if let Some(v) = msg.get("mode").and_then(Value::as_str) {
                    item.mode = v.into();
                }
                if let Some(v) = msg.get("icon") {
                    item.icon = v.as_str().map(String::from);
                }
                if let Some(v) = msg.get("unit_of_measurement") {
                    item.unit_of_measurement = v.as_str().map(String::from);
                }
                if let Some(v) = msg.get("initial") {
                    item.initial = v.as_f64();
                }
                item.value = item.value.clamp(item.min, item.max);
                let out = item.to_storage();
                item.publish(states, &ctx);
                let items: Vec<_> = g
                    .numbers
                    .values()
                    .filter(|i| i.editable)
                    .map(InputNumber::to_storage)
                    .collect();
                save_storage(&self.config_dir, "input_number", 1, &items);
                Ok(out)
            }
            ("input_number", "delete") => {
                let id = match item_id(msg, "input_number_id") {
                    Ok(id) => id,
                    Err(e) => return Some(Err(e)),
                };
                if !g.numbers.get(id).is_some_and(|i| i.editable) {
                    return Some(Err((
                        "not_found",
                        format!("Unable to find input_number {id}"),
                    )));
                }
                g.numbers.shift_remove(id);
                states.remove(&format!("input_number.{id}"));
                let items: Vec<_> = g
                    .numbers
                    .values()
                    .filter(|i| i.editable)
                    .map(InputNumber::to_storage)
                    .collect();
                save_storage(&self.config_dir, "input_number", 1, &items);
                Ok(Value::Null)
            }

            ("input_text", "list") => Ok(Value::Array(
                g.texts
                    .values()
                    .filter(|i| i.editable)
                    .map(InputText::to_storage)
                    .collect(),
            )),
            ("input_text", "create") => {
                let name = match req_str(msg, "name") {
                    Ok(n) => n,
                    Err(e) => return Some(Err(e)),
                };
                let id = unique_id(&slugify(name), |c| g.texts.contains_key(c));
                let item = match InputText::from_value(&id, msg, true, None) {
                    Some(i) => i,
                    None => return Some(Err(("invalid_format", "Invalid input_text".into()))),
                };
                let out = item.to_storage();
                item.publish(states, &ctx);
                g.texts.insert(id, item);
                let items: Vec<_> = g
                    .texts
                    .values()
                    .filter(|i| i.editable)
                    .map(InputText::to_storage)
                    .collect();
                save_storage(&self.config_dir, "input_text", 1, &items);
                Ok(out)
            }
            ("input_text", "update") => {
                let id = match item_id(msg, "input_text_id") {
                    Ok(id) => id,
                    Err(e) => return Some(Err(e)),
                };
                let Some(item) = g.texts.get_mut(id).filter(|i| i.editable) else {
                    return Some(Err((
                        "not_found",
                        format!("Unable to find input_text {id}"),
                    )));
                };
                if let Some(n) = msg.get("name").and_then(Value::as_str) {
                    item.name = Some(n.into());
                }
                if let Some(v) = msg.get("min").and_then(Value::as_u64) {
                    item.min = v as usize;
                }
                if let Some(v) = msg.get("max").and_then(Value::as_u64) {
                    item.max = v as usize;
                }
                if let Some(v) = msg.get("mode").and_then(Value::as_str) {
                    item.mode = v.into();
                }
                if let Some(v) = msg.get("pattern") {
                    item.pattern = v.as_str().map(String::from);
                }
                if let Some(v) = msg.get("icon") {
                    item.icon = v.as_str().map(String::from);
                }
                if let Some(v) = msg.get("initial") {
                    item.initial = v.as_str().map(String::from);
                }
                let out = item.to_storage();
                item.publish(states, &ctx);
                let items: Vec<_> = g
                    .texts
                    .values()
                    .filter(|i| i.editable)
                    .map(InputText::to_storage)
                    .collect();
                save_storage(&self.config_dir, "input_text", 1, &items);
                Ok(out)
            }
            ("input_text", "delete") => {
                let id = match item_id(msg, "input_text_id") {
                    Ok(id) => id,
                    Err(e) => return Some(Err(e)),
                };
                if !g.texts.get(id).is_some_and(|i| i.editable) {
                    return Some(Err((
                        "not_found",
                        format!("Unable to find input_text {id}"),
                    )));
                }
                g.texts.shift_remove(id);
                states.remove(&format!("input_text.{id}"));
                let items: Vec<_> = g
                    .texts
                    .values()
                    .filter(|i| i.editable)
                    .map(InputText::to_storage)
                    .collect();
                save_storage(&self.config_dir, "input_text", 1, &items);
                Ok(Value::Null)
            }

            ("input_datetime", "list") => Ok(Value::Array(
                g.datetimes
                    .values()
                    .filter(|i| i.editable)
                    .map(InputDatetime::to_storage)
                    .collect(),
            )),
            ("input_datetime", "create") => {
                let name = match req_str(msg, "name") {
                    Ok(n) => n,
                    Err(e) => return Some(Err(e)),
                };
                let id = unique_id(&slugify(name), |c| g.datetimes.contains_key(c));
                let item = match InputDatetime::from_value(&id, msg, true, None) {
                    Some(i) => i,
                    None => return Some(Err(("invalid_format", "Invalid input_datetime".into()))),
                };
                let out = item.to_storage();
                item.publish(states, &self.tz, &ctx);
                g.datetimes.insert(id, item);
                let items: Vec<_> = g
                    .datetimes
                    .values()
                    .filter(|i| i.editable)
                    .map(InputDatetime::to_storage)
                    .collect();
                save_storage(&self.config_dir, "input_datetime", 1, &items);
                Ok(out)
            }
            ("input_datetime", "update") => {
                let id = match item_id(msg, "input_datetime_id") {
                    Ok(id) => id,
                    Err(e) => return Some(Err(e)),
                };
                let Some(item) = g.datetimes.get_mut(id).filter(|i| i.editable) else {
                    return Some(Err((
                        "not_found",
                        format!("Unable to find input_datetime {id}"),
                    )));
                };
                if let Some(n) = msg.get("name").and_then(Value::as_str) {
                    item.name = Some(n.into());
                }
                if let Some(v) = msg.get("has_date").and_then(Value::as_bool) {
                    item.has_date = v;
                }
                if let Some(v) = msg.get("has_time").and_then(Value::as_bool) {
                    item.has_time = v;
                }
                if !item.has_date && !item.has_time {
                    return Some(Err((
                        "invalid_format",
                        "Must have at least one of has_date or has_time".into(),
                    )));
                }
                if let Some(v) = msg.get("icon") {
                    item.icon = v.as_str().map(String::from);
                }
                if let Some(v) = msg.get("initial") {
                    item.initial = v.as_str().map(String::from);
                }
                let out = item.to_storage();
                item.publish(states, &self.tz, &ctx);
                let items: Vec<_> = g
                    .datetimes
                    .values()
                    .filter(|i| i.editable)
                    .map(InputDatetime::to_storage)
                    .collect();
                save_storage(&self.config_dir, "input_datetime", 1, &items);
                Ok(out)
            }
            ("input_datetime", "delete") => {
                let id = match item_id(msg, "input_datetime_id") {
                    Ok(id) => id,
                    Err(e) => return Some(Err(e)),
                };
                if !g.datetimes.get(id).is_some_and(|i| i.editable) {
                    return Some(Err((
                        "not_found",
                        format!("Unable to find input_datetime {id}"),
                    )));
                }
                g.datetimes.shift_remove(id);
                states.remove(&format!("input_datetime.{id}"));
                let items: Vec<_> = g
                    .datetimes
                    .values()
                    .filter(|i| i.editable)
                    .map(InputDatetime::to_storage)
                    .collect();
                save_storage(&self.config_dir, "input_datetime", 1, &items);
                Ok(Value::Null)
            }

            _ => return None,
        };
        Some(res)
    }

    /// Call a service on one of the 5 helper domains (or `homeassistant.{turn_on,turn_off,toggle}`
    /// targeting `input_boolean.*`). Returns `Ok(true)` if handled, `Ok(false)` if not a helper domain.
    pub fn call_service(
        &self,
        states: &States,
        domain: &str,
        service: &str,
        data: &Value,
        target: &Value,
        ctx: &Context,
    ) -> Result<bool, (&'static str, String)> {
        if !DOMAINS.contains(&domain) && domain != "homeassistant" {
            return Ok(false);
        }
        let ids = collect_entity_ids(data, target);
        let mut g = self.inner.lock().unwrap();
        match domain {
            "homeassistant" => {
                if !matches!(service, "turn_on" | "turn_off" | "toggle") {
                    return Ok(false);
                }
                for eid in ids {
                    if let Some(obj_id) = eid.strip_prefix("input_boolean.")
                        && let Some(item) = g.booleans.get_mut(obj_id)
                    {
                        item.apply_service(service);
                        item.publish(states, ctx);
                    }
                }
                return Ok(false); // let services.rs also handle light/switch targets in the same call
            }
            "input_boolean" => {
                if !matches!(service, "turn_on" | "turn_off" | "toggle" | "reload") {
                    return Err((
                        "not_found",
                        format!("Service {domain}.{service} not found."),
                    ));
                }
                if service != "reload" {
                    for id in resolve_ids(&ids, "input_boolean", || {
                        g.booleans.keys().cloned().collect()
                    }) {
                        if let Some(item) = g.booleans.get_mut(&id) {
                            item.apply_service(service);
                            item.publish(states, ctx);
                        }
                    }
                }
            }
            "input_select" => {
                if !matches!(
                    service,
                    "select_option"
                        | "select_next"
                        | "select_previous"
                        | "select_first"
                        | "select_last"
                        | "set_options"
                        | "reload"
                ) {
                    return Err((
                        "not_found",
                        format!("Service {domain}.{service} not found."),
                    ));
                }
                if service != "reload" {
                    for id in
                        resolve_ids(&ids, "input_select", || g.selects.keys().cloned().collect())
                    {
                        if let Some(item) = g.selects.get_mut(&id) {
                            item.apply_service(service, data)?;
                            item.publish(states, ctx);
                        }
                    }
                }
            }
            "input_number" => {
                if !matches!(service, "set_value" | "increment" | "decrement" | "reload") {
                    return Err((
                        "not_found",
                        format!("Service {domain}.{service} not found."),
                    ));
                }
                if service != "reload" {
                    for id in
                        resolve_ids(&ids, "input_number", || g.numbers.keys().cloned().collect())
                    {
                        if let Some(item) = g.numbers.get_mut(&id) {
                            item.apply_service(service, data)?;
                            item.publish(states, ctx);
                        }
                    }
                }
            }
            "input_text" => {
                if !matches!(service, "set_value" | "reload") {
                    return Err((
                        "not_found",
                        format!("Service {domain}.{service} not found."),
                    ));
                }
                if service != "reload" {
                    for id in resolve_ids(&ids, "input_text", || g.texts.keys().cloned().collect())
                    {
                        if let Some(item) = g.texts.get_mut(&id) {
                            item.apply_service(service, data)?;
                            item.publish(states, ctx);
                        }
                    }
                }
            }
            "input_datetime" => {
                if !matches!(service, "set_datetime" | "reload") {
                    return Err((
                        "not_found",
                        format!("Service {domain}.{service} not found."),
                    ));
                }
                if service != "reload" {
                    for id in resolve_ids(&ids, "input_datetime", || {
                        g.datetimes.keys().cloned().collect()
                    }) {
                        if let Some(item) = g.datetimes.get_mut(&id) {
                            item.apply_service(service, data, &self.tz)?;
                            item.publish(states, &self.tz, ctx);
                        }
                    }
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub fn describe(&self, out: &mut Map<String, Value>) {
        let bool_target = json!({"entity": [{"domain": ["input_boolean"]}]});
        out.insert(
            "input_boolean".into(),
            json!({
                "turn_on": {"fields": {}, "target": bool_target},
                "turn_off": {"fields": {}, "target": bool_target},
                "toggle": {"fields": {}, "target": bool_target},
                "reload": {"fields": {}},
            }),
        );
        let sel_target = json!({"entity": [{"domain": ["input_select"]}]});
        out.insert(
            "input_select".into(),
            json!({
                "select_option": {"fields": {"option": {"required": true, "selector": {"text": {}}}}, "target": sel_target},
                "select_next": {"fields": {"cycle": {"default": true, "selector": {"boolean": {}}}}, "target": sel_target},
                "select_previous": {"fields": {"cycle": {"default": true, "selector": {"boolean": {}}}}, "target": sel_target},
                "select_first": {"fields": {}, "target": sel_target},
                "select_last": {"fields": {}, "target": sel_target},
                "set_options": {"fields": {"options": {"required": true, "selector": {"object": {}}}}, "target": sel_target},
                "reload": {"fields": {}},
            }),
        );
        let num_target = json!({"entity": [{"domain": ["input_number"]}]});
        out.insert(
            "input_number".into(),
            json!({
                "set_value": {"fields": {"value": {"required": true, "selector": {"number": {}}}}, "target": num_target},
                "increment": {"fields": {}, "target": num_target},
                "decrement": {"fields": {}, "target": num_target},
                "reload": {"fields": {}},
            }),
        );
        let txt_target = json!({"entity": [{"domain": ["input_text"]}]});
        out.insert(
            "input_text".into(),
            json!({
                "set_value": {"fields": {"value": {"required": true, "selector": {"text": {}}}}, "target": txt_target},
                "reload": {"fields": {}},
            }),
        );
        let dt_target = json!({"entity": [{"domain": ["input_datetime"]}]});
        out.insert(
            "input_datetime".into(),
            json!({
                "set_datetime": {"fields": {"date": {"selector": {"date": {}}}, "time": {"selector": {"time": {}}}, "datetime": {"selector": {"datetime": {}}}, "timestamp": {"selector": {"number": {}}}}, "target": dt_target},
                "reload": {"fields": {}},
            }),
        );
    }
}

impl InputBoolean {
    fn from_value(id: &str, v: &Value, editable: bool, restored: Option<&str>) -> Option<Self> {
        let initial = v.get("initial").and_then(Value::as_bool);
        let state = initial.unwrap_or_else(|| restored == Some("on"));
        Some(Self {
            id: id.into(),
            name: v.get("name").and_then(Value::as_str).map(String::from),
            icon: v.get("icon").and_then(Value::as_str).map(String::from),
            initial,
            editable,
            state,
        })
    }

    fn apply_service(&mut self, service: &str) {
        self.state = match service {
            "turn_on" => true,
            "turn_off" => false,
            "toggle" => !self.state,
            _ => self.state,
        };
    }

    fn publish(&self, states: &States, ctx: &Context) {
        let mut attrs = Map::new();
        attrs.insert("editable".into(), self.editable.into());
        if let Some(icon) = &self.icon {
            attrs.insert("icon".into(), icon.clone().into());
        }
        attrs.insert(
            "friendly_name".into(),
            self.name.clone().unwrap_or_else(|| self.id.clone()).into(),
        );
        states.set(
            &format!("input_boolean.{}", self.id),
            if self.state { "on" } else { "off" },
            attrs,
            ctx.clone(),
        );
    }

    fn to_storage(&self) -> Value {
        let mut m = Map::new();
        m.insert("id".into(), self.id.clone().into());
        if let Some(n) = &self.name {
            m.insert("name".into(), n.clone().into());
        }
        if let Some(i) = &self.icon {
            m.insert("icon".into(), i.clone().into());
        }
        if let Some(init) = self.initial {
            m.insert("initial".into(), init.into());
        }
        Value::Object(m)
    }
}

impl InputSelect {
    fn from_value(id: &str, v: &Value, editable: bool, restored: Option<&str>) -> Option<Self> {
        let options: Vec<String> = v
            .get("options")
            .and_then(Value::as_array)?
            .iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect();
        if options.is_empty() {
            return None;
        }
        let initial = v.get("initial").and_then(Value::as_str).map(String::from);
        let state = initial
            .as_ref()
            .filter(|i| options.contains(i))
            .cloned()
            .or_else(|| {
                restored
                    .filter(|r| options.iter().any(|o| o == r))
                    .map(String::from)
            })
            .unwrap_or_else(|| options[0].clone());
        Some(Self {
            id: id.into(),
            name: v.get("name").and_then(Value::as_str).map(String::from),
            options,
            initial,
            icon: v.get("icon").and_then(Value::as_str).map(String::from),
            editable,
            state,
        })
    }

    fn apply_service(&mut self, service: &str, data: &Value) -> Result<(), (&'static str, String)> {
        match service {
            "select_option" => {
                let opt = data["option"].as_str().ok_or((
                    "invalid_format",
                    "required key not provided @ data['option']".into(),
                ))?;
                if !self.options.iter().any(|o| o == opt) {
                    return Err(("invalid_format", format!("Invalid option: {opt}")));
                }
                self.state = opt.into();
            }
            "select_next" => {
                let cycle = data.get("cycle").and_then(Value::as_bool).unwrap_or(true);
                if let Some(idx) = self.options.iter().position(|o| o == &self.state) {
                    if idx + 1 < self.options.len() {
                        self.state = self.options[idx + 1].clone();
                    } else if cycle {
                        self.state = self.options[0].clone();
                    }
                }
            }
            "select_previous" => {
                let cycle = data.get("cycle").and_then(Value::as_bool).unwrap_or(true);
                if let Some(idx) = self.options.iter().position(|o| o == &self.state) {
                    if idx > 0 {
                        self.state = self.options[idx - 1].clone();
                    } else if cycle {
                        self.state = self.options[self.options.len() - 1].clone();
                    }
                }
            }
            "select_first" => {
                if let Some(first) = self.options.first() {
                    self.state = first.clone();
                }
            }
            "select_last" => {
                if let Some(last) = self.options.last() {
                    self.state = last.clone();
                }
            }
            "set_options" => {
                let opts = data["options"].as_array().ok_or((
                    "invalid_format",
                    "required key not provided @ data['options']".into(),
                ))?;
                let parsed: Vec<String> = opts
                    .iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect();
                if parsed.is_empty() {
                    return Err(("invalid_format", "options must not be empty".into()));
                }
                self.options = parsed;
                if !self.options.contains(&self.state) {
                    self.state = self.options[0].clone();
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn publish(&self, states: &States, ctx: &Context) {
        let mut attrs = Map::new();
        attrs.insert("options".into(), json!(self.options));
        attrs.insert("editable".into(), self.editable.into());
        if let Some(icon) = &self.icon {
            attrs.insert("icon".into(), icon.clone().into());
        }
        attrs.insert(
            "friendly_name".into(),
            self.name.clone().unwrap_or_else(|| self.id.clone()).into(),
        );
        states.set(
            &format!("input_select.{}", self.id),
            &self.state,
            attrs,
            ctx.clone(),
        );
    }

    fn to_storage(&self) -> Value {
        let mut m = Map::new();
        m.insert("id".into(), self.id.clone().into());
        if let Some(n) = &self.name {
            m.insert("name".into(), n.clone().into());
        }
        m.insert("options".into(), json!(self.options));
        if let Some(i) = &self.icon {
            m.insert("icon".into(), i.clone().into());
        }
        if let Some(init) = &self.initial {
            m.insert("initial".into(), init.clone().into());
        }
        Value::Object(m)
    }
}

impl InputNumber {
    fn from_value(id: &str, v: &Value, editable: bool, restored: Option<&str>) -> Option<Self> {
        let min = v.get("min").and_then(Value::as_f64)?;
        let max = v.get("max").and_then(Value::as_f64)?;
        if min > max {
            return None;
        }
        let step = v.get("step").and_then(Value::as_f64).unwrap_or(1.0);
        let mode = v
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("slider")
            .to_string();
        let initial = v.get("initial").and_then(Value::as_f64);
        let value = initial
            .or_else(|| restored.and_then(|s| s.parse::<f64>().ok()))
            .unwrap_or(min)
            .clamp(min, max);
        Some(Self {
            id: id.into(),
            name: v.get("name").and_then(Value::as_str).map(String::from),
            min,
            max,
            step,
            mode,
            initial,
            unit_of_measurement: v
                .get("unit_of_measurement")
                .and_then(Value::as_str)
                .map(String::from),
            icon: v.get("icon").and_then(Value::as_str).map(String::from),
            editable,
            value,
        })
    }

    fn apply_service(&mut self, service: &str, data: &Value) -> Result<(), (&'static str, String)> {
        match service {
            "set_value" => {
                let val = data["value"]
                    .as_f64()
                    .or_else(|| data["value"].as_str().and_then(|s| s.parse().ok()))
                    .ok_or((
                        "invalid_format",
                        "required key not provided @ data['value']".into(),
                    ))?;
                if val < self.min || val > self.max {
                    return Err((
                        "invalid_format",
                        format!("Invalid value: {val} (range {}..{})", self.min, self.max),
                    ));
                }
                self.value = val;
            }
            "increment" => {
                self.value = (self.value + self.step).min(self.max);
            }
            "decrement" => {
                self.value = (self.value - self.step).max(self.min);
            }
            _ => {}
        }
        Ok(())
    }

    fn publish(&self, states: &States, ctx: &Context) {
        let mut attrs = Map::new();
        attrs.insert("min".into(), self.min.into());
        attrs.insert("max".into(), self.max.into());
        attrs.insert("step".into(), self.step.into());
        attrs.insert("mode".into(), self.mode.clone().into());
        if let Some(init) = self.initial {
            attrs.insert("initial".into(), init.into());
        }
        attrs.insert("editable".into(), self.editable.into());
        if let Some(u) = &self.unit_of_measurement {
            attrs.insert("unit_of_measurement".into(), u.clone().into());
        }
        if let Some(icon) = &self.icon {
            attrs.insert("icon".into(), icon.clone().into());
        }
        attrs.insert(
            "friendly_name".into(),
            self.name.clone().unwrap_or_else(|| self.id.clone()).into(),
        );
        states.set(
            &format!("input_number.{}", self.id),
            &format_py_float(self.value),
            attrs,
            ctx.clone(),
        );
    }

    fn to_storage(&self) -> Value {
        let mut m = Map::new();
        m.insert("id".into(), self.id.clone().into());
        if let Some(n) = &self.name {
            m.insert("name".into(), n.clone().into());
        }
        m.insert("min".into(), self.min.into());
        m.insert("max".into(), self.max.into());
        m.insert("step".into(), self.step.into());
        m.insert("mode".into(), self.mode.clone().into());
        if let Some(u) = &self.unit_of_measurement {
            m.insert("unit_of_measurement".into(), u.clone().into());
        }
        if let Some(i) = &self.icon {
            m.insert("icon".into(), i.clone().into());
        }
        if let Some(init) = self.initial {
            m.insert("initial".into(), init.into());
        }
        Value::Object(m)
    }
}

impl InputText {
    fn from_value(id: &str, v: &Value, editable: bool, restored: Option<&str>) -> Option<Self> {
        let min = v.get("min").and_then(Value::as_u64).unwrap_or(0) as usize;
        let max = v.get("max").and_then(Value::as_u64).unwrap_or(100) as usize;
        let mode = v
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("text")
            .to_string();
        let initial = v.get("initial").and_then(Value::as_str).map(String::from);
        let value = initial
            .clone()
            .or_else(|| {
                restored
                    .filter(|s| {
                        let len = s.chars().count();
                        len >= min && len <= max
                    })
                    .map(String::from)
            })
            .unwrap_or_default();
        Some(Self {
            id: id.into(),
            name: v.get("name").and_then(Value::as_str).map(String::from),
            min,
            max,
            mode,
            initial,
            pattern: v.get("pattern").and_then(Value::as_str).map(String::from),
            icon: v.get("icon").and_then(Value::as_str).map(String::from),
            editable,
            value,
        })
    }

    fn apply_service(&mut self, service: &str, data: &Value) -> Result<(), (&'static str, String)> {
        if service == "set_value" {
            let val = data["value"].as_str().ok_or((
                "invalid_format",
                "required key not provided @ data['value']".into(),
            ))?;
            let len = val.chars().count();
            if len < self.min || len > self.max {
                return Err((
                    "invalid_format",
                    format!(
                        "Invalid value length {len} (range {}..{})",
                        self.min, self.max
                    ),
                ));
            }
            self.value = val.into();
        }
        Ok(())
    }

    fn publish(&self, states: &States, ctx: &Context) {
        let mut attrs = Map::new();
        attrs.insert("mode".into(), self.mode.clone().into());
        attrs.insert("min".into(), self.min.into());
        attrs.insert("max".into(), self.max.into());
        attrs.insert(
            "pattern".into(),
            self.pattern.clone().map_or(Value::Null, Value::String),
        );
        attrs.insert("editable".into(), self.editable.into());
        if let Some(icon) = &self.icon {
            attrs.insert("icon".into(), icon.clone().into());
        }
        attrs.insert(
            "friendly_name".into(),
            self.name.clone().unwrap_or_else(|| self.id.clone()).into(),
        );
        states.set(
            &format!("input_text.{}", self.id),
            &self.value,
            attrs,
            ctx.clone(),
        );
    }

    fn to_storage(&self) -> Value {
        let mut m = Map::new();
        m.insert("id".into(), self.id.clone().into());
        if let Some(n) = &self.name {
            m.insert("name".into(), n.clone().into());
        }
        m.insert("min".into(), self.min.into());
        m.insert("max".into(), self.max.into());
        m.insert("mode".into(), self.mode.clone().into());
        if let Some(p) = &self.pattern {
            m.insert("pattern".into(), p.clone().into());
        }
        if let Some(i) = &self.icon {
            m.insert("icon".into(), i.clone().into());
        }
        if let Some(init) = &self.initial {
            m.insert("initial".into(), init.clone().into());
        }
        Value::Object(m)
    }
}

impl InputDatetime {
    fn from_value(id: &str, v: &Value, editable: bool, restored: Option<&str>) -> Option<Self> {
        let has_date = v.get("has_date").and_then(Value::as_bool).unwrap_or(false);
        let has_time = v.get("has_time").and_then(Value::as_bool).unwrap_or(false);
        if !has_date && !has_time {
            return None;
        }
        let initial = v.get("initial").and_then(Value::as_str).map(String::from);
        let seed = initial.as_deref().or(restored);
        let (mut date, mut time) = (None, None);
        if let Some(s) = seed {
            if has_date && has_time {
                if let Ok(dt) = parse_naive_datetime(s) {
                    date = Some(dt.date());
                    time = Some(dt.time());
                }
            } else if has_date {
                date = NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok();
            } else if has_time {
                time = parse_naive_time(s);
            }
        }
        if has_date && date.is_none() {
            date = NaiveDate::from_ymd_opt(1970, 1, 1);
        }
        if has_time && time.is_none() {
            time = NaiveTime::from_hms_opt(0, 0, 0);
        }
        Some(Self {
            id: id.into(),
            name: v.get("name").and_then(Value::as_str).map(String::from),
            has_date,
            has_time,
            initial,
            icon: v.get("icon").and_then(Value::as_str).map(String::from),
            editable,
            date,
            time,
        })
    }

    fn apply_service(
        &mut self,
        service: &str,
        data: &Value,
        tz: &Zone,
    ) -> Result<(), (&'static str, String)> {
        if service != "set_datetime" {
            return Ok(());
        }
        if let Some(ts) = data.get("timestamp").and_then(Value::as_f64) {
            let utc = chrono::DateTime::from_timestamp(ts as i64, 0)
                .ok_or(("invalid_format", "Invalid timestamp".into()))?;
            let local = utc.with_timezone(&tz.offset(utc));
            if self.has_date {
                self.date = Some(local.date_naive());
            }
            if self.has_time {
                self.time = Some(local.time());
            }
            return Ok(());
        }
        if let Some(s) = data.get("datetime").and_then(Value::as_str) {
            let dt = parse_naive_datetime(s)
                .map_err(|_| ("invalid_format", format!("Invalid datetime: {s}")))?;
            if self.has_date {
                self.date = Some(dt.date());
            }
            if self.has_time {
                self.time = Some(dt.time());
            }
            return Ok(());
        }
        if let Some(s) = data.get("date").and_then(Value::as_str)
            && self.has_date
        {
            self.date = Some(
                NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d")
                    .map_err(|_| ("invalid_format", format!("Invalid date: {s}")))?,
            );
        }
        if let Some(s) = data.get("time").and_then(Value::as_str)
            && self.has_time
        {
            self.time = Some(
                parse_naive_time(s)
                    .ok_or_else(|| ("invalid_format", format!("Invalid time: {s}")))?,
            );
        }
        Ok(())
    }

    fn publish(&self, states: &States, tz: &Zone, ctx: &Context) {
        let mut attrs = Map::new();
        attrs.insert("has_date".into(), self.has_date.into());
        attrs.insert("has_time".into(), self.has_time.into());
        attrs.insert("editable".into(), self.editable.into());

        let state = match (self.has_date, self.has_time, self.date, self.time) {
            (true, true, Some(d), Some(t)) => {
                let dt = NaiveDateTime::new(d, t);
                attrs.insert("year".into(), d.year().into());
                attrs.insert("month".into(), d.month().into());
                attrs.insert("day".into(), d.day().into());
                attrs.insert("hour".into(), t.hour().into());
                attrs.insert("minute".into(), t.minute().into());
                attrs.insert("second".into(), t.second().into());
                attrs.insert(
                    "timestamp".into(),
                    (tz.local_to_utc(dt).timestamp() as f64).into(),
                );
                dt.format("%Y-%m-%d %H:%M:%S").to_string()
            }
            (true, false, Some(d), _) => {
                let dt = NaiveDateTime::new(d, NaiveTime::from_hms_opt(0, 0, 0).unwrap());
                attrs.insert("year".into(), d.year().into());
                attrs.insert("month".into(), d.month().into());
                attrs.insert("day".into(), d.day().into());
                attrs.insert(
                    "timestamp".into(),
                    (tz.local_to_utc(dt).timestamp() as f64).into(),
                );
                d.format("%Y-%m-%d").to_string()
            }
            (false, true, _, Some(t)) => {
                attrs.insert("hour".into(), t.hour().into());
                attrs.insert("minute".into(), t.minute().into());
                attrs.insert("second".into(), t.second().into());
                attrs.insert(
                    "timestamp".into(),
                    (t.num_seconds_from_midnight() as i64).into(),
                );
                t.format("%H:%M:%S").to_string()
            }
            _ => "unknown".into(),
        };

        if let Some(icon) = &self.icon {
            attrs.insert("icon".into(), icon.clone().into());
        }
        attrs.insert(
            "friendly_name".into(),
            self.name.clone().unwrap_or_else(|| self.id.clone()).into(),
        );
        states.set(
            &format!("input_datetime.{}", self.id),
            &state,
            attrs,
            ctx.clone(),
        );
    }

    fn to_storage(&self) -> Value {
        let mut m = Map::new();
        m.insert("id".into(), self.id.clone().into());
        if let Some(n) = &self.name {
            m.insert("name".into(), n.clone().into());
        }
        m.insert("has_date".into(), self.has_date.into());
        m.insert("has_time".into(), self.has_time.into());
        if let Some(i) = &self.icon {
            m.insert("icon".into(), i.clone().into());
        }
        if let Some(init) = &self.initial {
            m.insert("initial".into(), init.clone().into());
        }
        Value::Object(m)
    }
}

fn load_storage(config_dir: &Path, domain: &str) -> Vec<Value> {
    let path = config_dir.join(".storage").join(domain);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return vec![];
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return vec![];
    };
    v["data"]["items"].as_array().cloned().unwrap_or_default()
}

fn save_storage(config_dir: &Path, domain: &str, minor_version: u64, items: &[Value]) {
    let dir = config_dir.join(".storage");
    let _ = std::fs::create_dir_all(&dir);
    let doc = json!({
        "version": 1,
        "minor_version": minor_version,
        "key": domain,
        "data": {"items": items},
    });
    if let Err(e) = write_store(&dir.join(domain), &doc, false) {
        eprintln!("helpers: failed to write {domain} storage: {e}");
    }
}

pub fn slugify(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_underscore = true;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_underscore = false;
        } else if !prev_underscore {
            out.push('_');
            prev_underscore = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() {
        "unknown".into()
    } else {
        out
    }
}

fn unique_id(base: &str, exists: impl Fn(&str) -> bool) -> String {
    if !exists(base) {
        return base.into();
    }
    for n in 2.. {
        let candidate = format!("{base}_{n}");
        if !exists(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

fn req_str<'a>(msg: &'a Value, key: &str) -> Result<&'a str, (&'static str, String)> {
    msg.get(key).and_then(Value::as_str).ok_or_else(|| {
        (
            "invalid_format",
            format!("required key not provided @ data['{key}']"),
        )
    })
}

fn item_id<'a>(msg: &'a Value, key: &str) -> Result<&'a str, (&'static str, String)> {
    msg.get(key)
        .or_else(|| msg.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            (
                "invalid_format",
                format!("required key not provided @ data['{key}']"),
            )
        })
}

fn format_py_float(v: f64) -> String {
    if v.is_finite() && v.fract() == 0.0 {
        format!("{v:.1}")
    } else {
        v.to_string()
    }
}

fn parse_naive_datetime(s: &str) -> Result<NaiveDateTime, ()> {
    let s = s.trim();
    for fmt in [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M",
    ] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(s, fmt) {
            return Ok(dt);
        }
    }
    Err(())
}

fn parse_naive_time(s: &str) -> Option<NaiveTime> {
    let s = s.trim();
    NaiveTime::parse_from_str(s, "%H:%M:%S")
        .or_else(|_| NaiveTime::parse_from_str(s, "%H:%M"))
        .ok()
}

fn collect_entity_ids(data: &Value, target: &Value) -> Vec<String> {
    let extract = |v: &Value| -> Vec<String> {
        match v {
            Value::String(s) => s.split(',').map(|p| p.trim().to_string()).collect(),
            Value::Array(a) => a
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect(),
            _ => vec![],
        }
    };
    let mut out = extract(&data["entity_id"]);
    out.extend(extract(&target["entity_id"]));
    out
}

fn resolve_ids(ids: &[String], domain: &str, all: impl FnOnce() -> Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    let prefix = format!("{domain}.");
    for id in ids {
        if id == "all" {
            return all();
        } else if let Some(obj) = id.strip_prefix(&prefix) {
            out.push(obj.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("lean-home-helpers-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn replay_helpers_fixture() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../compat/fixtures/helpers-groups/cases.json"
        ))
        .unwrap();

        let dir = temp_dir("replay");
        fs::write(
            dir.join("configuration.yaml"),
            r#"homeassistant:
input_boolean:
  yaml_bool:
    name: YAML Bool
    initial: true
    icon: mdi:toggle-switch
input_select:
  yaml_mode:
    name: YAML Mode
    options: [Eco, Comfort, Away]
    initial: Comfort
input_number:
  yaml_target:
    name: YAML Target
    min: 10
    max: 30
    step: 0.5
    initial: 21.5
    unit_of_measurement: "°C"
    mode: box
input_text:
  yaml_note:
    name: YAML Note
    min: 0
    max: 50
    initial: "hello"
input_datetime:
  yaml_dt:
    name: YAML DateTime
    has_date: true
    has_time: true
    initial: "2026-11-24 08:30:00"
  yaml_date_only:
    name: YAML Date Only
    has_date: true
    has_time: false
    initial: "2026-11-24"
  yaml_time_only:
    name: YAML Time Only
    has_date: false
    has_time: true
    initial: "07:15:00"
"#,
        )
        .unwrap();

        let cfg = crate::config::load(&dir).unwrap();
        let reg = Registry::default();
        let states = States::default();
        let restore = Restore::load(&dir);
        let helpers = Helpers::load(&dir, &cfg, &reg, &states, &restore);

        // 1. Check initial_yaml_states
        for (eid, expected) in fixture["initial_yaml_states"].as_object().unwrap() {
            let st = states.get(eid).unwrap_or_else(|| panic!("missing {eid}"));
            assert_eq!(
                st.state,
                expected["state"].as_str().unwrap(),
                "state for {eid}"
            );
            assert_eq!(
                Value::Object(st.attributes.clone()),
                expected["attributes"],
                "attrs for {eid}"
            );
        }

        // 2. Replay WS create & list
        for step in fixture["ws"].as_array().unwrap() {
            let req = &step["request"];
            let cmd = req["type"].as_str().unwrap();
            let res = helpers
                .handle_ws(cmd, req, &states, "u1")
                .unwrap_or_else(|| panic!("unhandled ws {cmd}"))
                .unwrap();
            assert_eq!(res, step["response"]["result"], "ws step {}", step["name"]);
        }

        // 3. Check persisted .storage/input_* files
        for domain in DOMAINS {
            let raw = fs::read_to_string(dir.join(".storage").join(domain)).unwrap();
            let actual: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(
                actual, fixture["storage_files"][domain],
                "storage file {domain}"
            );
        }

        // 4. Replay service_steps
        let ctx = Context::new(Some("u1".into()));
        for step in fixture["service_steps"].as_array().unwrap() {
            let call = step["call"].as_str().unwrap();
            let (domain, service) = call.split_once('.').unwrap();
            let data = &step["data"];
            let handled = helpers
                .call_service(&states, domain, service, data, &Value::Null, &ctx)
                .unwrap();
            assert!(handled, "service {call} not handled");
            let eid = data["entity_id"].as_str().unwrap();
            let st = states.get(eid).unwrap();
            let exp = &step["state"];
            assert_eq!(
                st.state,
                exp["state"].as_str().unwrap(),
                "step {}",
                step["step"]
            );
            assert_eq!(
                Value::Object(st.attributes.clone()),
                exp["attributes"],
                "attrs step {}",
                step["step"]
            );
        }

        // 5. Test update & delete on UI items
        let updated = helpers
            .handle_ws(
                "input_boolean/update",
                &json!({"input_boolean_id": "ui_bool", "name": "Renamed Bool"}),
                &states,
                "u1",
            )
            .unwrap()
            .unwrap();
        assert_eq!(updated["name"], "Renamed Bool");
        assert_eq!(
            states.get("input_boolean.ui_bool").unwrap().attributes["friendly_name"],
            "Renamed Bool"
        );
        helpers
            .handle_ws(
                "input_boolean/delete",
                &json!({"input_boolean_id": "ui_bool"}),
                &states,
                "u1",
            )
            .unwrap()
            .unwrap();
        assert!(states.get("input_boolean.ui_bool").is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
