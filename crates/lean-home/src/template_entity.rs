//! HA `template:` integration: state-based and trigger-based `sensor` and `binary_sensor`
//! entities (`homeassistant/components/template/`).

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{Timelike, Utc};
use serde_json::{Map, Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::task::AbortHandle;

use crate::automation::{self, ParsedTriggers};
use crate::condition::{self, Condition};
use crate::registry::Registry;
use crate::restore::Restore;
use crate::state::{Context, States};
use crate::{App, template};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Domain {
    Sensor,
    BinarySensor,
}

impl Domain {
    fn as_str(self) -> &'static str {
        match self {
            Self::Sensor => "sensor",
            Self::BinarySensor => "binary_sensor",
        }
    }
}

#[derive(Clone, Debug)]
enum AttrTemplate {
    Scalar(String),
    Complex(Value),
}

#[derive(Clone, Debug)]
struct TemplateEntityDef {
    domain: Domain,
    entity_id: String,
    #[allow(dead_code)]
    unique_id: Option<String>,
    name: Option<String>,
    state: String,
    availability: Option<String>,
    icon: Option<String>,
    entity_picture: Option<String>,
    device_class: Option<String>,
    unit_of_measurement: Option<String>,
    state_class: Option<String>,
    attributes: Vec<(String, AttrTemplate)>,
    disabled: bool,
}

struct StateBasedEntity {
    def: TemplateEntityDef,
    listeners: Mutex<template::Listeners>,
    last_icon: Mutex<Option<String>>,
    last_picture: Mutex<Option<String>>,
}

struct TriggerBasedEntity {
    def: TemplateEntityDef,
    last_icon: Mutex<Option<String>>,
    last_picture: Mutex<Option<String>>,
}

struct TriggerBlock {
    triggers: ParsedTriggers,
    conditions: Vec<Condition>,
    entities: Vec<Arc<TriggerBasedEntity>>,
}

#[derive(Default)]
pub struct Templates {
    state_based: Vec<Arc<StateBasedEntity>>,
    trigger_blocks: Vec<Arc<TriggerBlock>>,
    has_binary_sensor: bool,
    tasks: Mutex<Vec<AbortHandle>>,
}

impl Templates {
    pub fn is_empty(&self) -> bool {
        self.state_based.is_empty() && self.trigger_blocks.is_empty()
    }

    pub fn has_binary_sensor(&self) -> bool {
        self.has_binary_sensor
    }

    pub fn load(
        raw_blocks: &[Value],
        registry: &Registry,
        states: &Arc<States>,
        restore: &Restore,
    ) -> Self {
        let mut state_based = Vec::new();
        let mut trigger_blocks = Vec::new();
        let mut has_binary_sensor = false;
        let mut taken_ids = HashSet::new();

        for (bi, block) in raw_blocks.iter().enumerate() {
            let Some(m) = block.as_object() else {
                eprintln!("template[{bi}]: expected a mapping");
                continue;
            };
            let block_uid = m.get("unique_id").and_then(Value::as_str);
            let trig_val = m.get("triggers").or_else(|| m.get("trigger"));

            let mut defs = Vec::new();
            for (key, domain) in [
                ("sensor", Domain::Sensor),
                ("binary_sensor", Domain::BinarySensor),
            ] {
                if let Some(items_val) = m.get(key) {
                    let items = match items_val {
                        Value::Array(a) => a.as_slice(),
                        Value::Null => &[],
                        v => std::slice::from_ref(v),
                    };
                    for (ei, item) in items.iter().enumerate() {
                        match parse_entity_def(
                            domain,
                            item,
                            block_uid,
                            registry,
                            states,
                            &mut taken_ids,
                        ) {
                            Ok(def) => {
                                if def.domain == Domain::BinarySensor {
                                    has_binary_sensor = true;
                                }
                                defs.push(def);
                            }
                            Err(e) => eprintln!("template[{bi}].{key}[{ei}]: {e}"),
                        }
                    }
                }
            }

            if defs.is_empty() {
                continue;
            }

            if let Some(tv) = trig_val {
                let triggers = match automation::parse_triggers(tv) {
                    Ok(t) => t,
                    Err(e) => {
                        eprintln!("template[{bi}].trigger: {e}");
                        continue;
                    }
                };
                let mut conditions = Vec::new();
                if let Some(cv) = m.get("conditions").or_else(|| m.get("condition")) {
                    let clist = match cv {
                        Value::Array(a) => a.as_slice(),
                        Value::Null => &[],
                        v => std::slice::from_ref(v),
                    };
                    for (ci, c) in clist.iter().enumerate() {
                        match Condition::parse(c) {
                            Ok(cond) => conditions.push(cond),
                            Err(e) => eprintln!("template[{bi}].condition[{ci}]: {e}"),
                        }
                    }
                }
                let entities: Vec<_> = defs
                    .into_iter()
                    .map(|def| {
                        Arc::new(TriggerBasedEntity {
                            def,
                            last_icon: Mutex::default(),
                            last_picture: Mutex::default(),
                        })
                    })
                    .collect();
                for ent in &entities {
                    if !ent.def.disabled {
                        init_trigger_entity(states, restore, registry, ent);
                    }
                }
                trigger_blocks.push(Arc::new(TriggerBlock {
                    triggers,
                    conditions,
                    entities,
                }));
            } else {
                for def in defs {
                    state_based.push(Arc::new(StateBasedEntity {
                        def,
                        listeners: Mutex::default(),
                        last_icon: Mutex::default(),
                        last_picture: Mutex::default(),
                    }));
                }
            }
        }

        // Initial evaluation for state-based template entities, plus a second pass so chained
        // template entities (e.g. binary_sensor reading a template sensor) settle at startup.
        for ent in &state_based {
            if !ent.def.disabled {
                eval_state_based(states, ent);
            }
        }
        let sb_ids: HashSet<&str> = state_based
            .iter()
            .map(|e| e.def.entity_id.as_str())
            .collect();
        for ent in &state_based {
            if !ent.def.disabled {
                let depends_on_sb = {
                    let l = ent.listeners.lock().unwrap();
                    l.all || l.entities.iter().any(|id| sb_ids.contains(id.as_str()))
                };
                if depends_on_sb {
                    eval_state_based(states, ent);
                }
            }
        }

        Self {
            state_based,
            trigger_blocks,
            has_binary_sensor,
            tasks: Mutex::default(),
        }
    }
}

/// Start reactive state listeners, minute-tick timers, and trigger-based template listeners.
pub fn start(app: &Arc<App>) {
    if app.templates.is_empty() {
        return;
    }
    let mut handles = Vec::new();

    if !app.templates.state_based.is_empty() {
        let (mut rx, _) = app.states.subscribe();
        let app2 = app.clone();
        let h = tokio::spawn(async move {
            loop {
                let has_time = app2
                    .templates
                    .state_based
                    .iter()
                    .any(|e| !e.def.disabled && e.listeners.lock().unwrap().time);
                let sleep_fut = async {
                    if has_time {
                        tokio::time::sleep(until_next_minute()).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                };
                tokio::select! {
                    r = rx.recv() => match r {
                        Ok(change) => {
                            let lifecycle = change.old.is_none() || change.new.is_none();
                            for ent in &app2.templates.state_based {
                                if ent.def.disabled || *change.entity_id == ent.def.entity_id {
                                    continue;
                                }
                                let matched = ent
                                    .listeners
                                    .lock()
                                    .unwrap()
                                    .matches(&change.entity_id, lifecycle);
                                if matched {
                                    eval_state_based(&app2.states, ent);
                                }
                            }
                        }
                        Err(RecvError::Lagged(k)) => {
                            eprintln!("template: {k} state changes dropped (too slow)");
                        }
                        Err(RecvError::Closed) => return,
                    },
                    _ = sleep_fut => {
                        for ent in &app2.templates.state_based {
                            if !ent.def.disabled && ent.listeners.lock().unwrap().time {
                                eval_state_based(&app2.states, ent);
                            }
                        }
                    }
                }
            }
        });
        handles.push(h.abort_handle());
    }

    for block in &app.templates.trigger_blocks {
        let app2 = app.clone();
        let blk = block.clone();
        let h = automation::spawn_triggers(
            app,
            &block.triggers,
            Arc::new(move |trigger_data, ctx| {
                let trigger_val = Value::Object(trigger_data.clone());
                if !blk.conditions.is_empty() {
                    let mut vars = Map::new();
                    vars.insert("trigger".into(), trigger_val.clone());
                    let ev = condition::Eval {
                        states: &app2.states,
                        vars: &vars,
                        trace: None,
                        core: Some(&app2.config.core),
                    };
                    let ok = blk
                        .conditions
                        .iter()
                        .all(|c| c.check(&ev, "condition", None).unwrap_or(false));
                    if !ok {
                        return;
                    }
                }
                for ent in &blk.entities {
                    if !ent.def.disabled {
                        eval_trigger_based(&app2.states, ent, &trigger_val, ctx.clone());
                    }
                }
            }),
        );
        handles.extend(h);
    }

    app.templates.tasks.lock().unwrap().extend(handles);
}

fn until_next_minute() -> Duration {
    let now = Utc::now();
    let secs = 60 - now.second() as u64;
    let nanos = now.nanosecond();
    if nanos == 0 {
        Duration::from_secs(secs)
    } else {
        Duration::from_secs(secs.saturating_sub(1))
            + Duration::from_nanos(1_000_000_000 - nanos as u64)
    }
}

fn yaml_val_to_template_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(if *b { "True" } else { "False" }.into()),
        Value::Number(n) => Some(n.to_string()),
        Value::Null => None,
        other => Some(other.to_string()),
    }
}

fn combine_unique_id(block_uid: Option<&str>, entity_uid: Option<&str>) -> Option<String> {
    match (block_uid, entity_uid) {
        (Some(b), Some(e)) => Some(format!("{b}-{e}")),
        (None, Some(e)) => Some(e.to_string()),
        _ => None,
    }
}

fn parse_entity_def(
    domain: Domain,
    raw: &Value,
    block_uid: Option<&str>,
    registry: &Registry,
    states: &States,
    taken_ids: &mut HashSet<String>,
) -> Result<TemplateEntityDef, String> {
    let m = raw
        .as_object()
        .ok_or_else(|| "expected a dictionary".to_string())?;
    let state = m
        .get("state")
        .and_then(yaml_val_to_template_str)
        .ok_or_else(|| "missing required 'state' template".to_string())?;
    let name = m.get("name").and_then(yaml_val_to_template_str);
    let unique_id = combine_unique_id(block_uid, m.get("unique_id").and_then(Value::as_str));
    let default_entity_id = m.get("default_entity_id").and_then(Value::as_str);

    let reg_entry = registry.entity("template", domain.as_str(), unique_id.as_deref());
    let disabled = reg_entry.is_some_and(|e| !e["disabled_by"].is_null());

    let entity_id = if let Some(eid) = reg_entry.and_then(|e| e["entity_id"].as_str()) {
        eid.to_string()
    } else if let Some(deid) = default_entity_id {
        deid.to_string()
    } else {
        let base_name = name
            .as_deref()
            .filter(|n| template::is_static(n) && !n.trim().is_empty())
            .or(unique_id.as_deref())
            .unwrap_or("template");
        let slug = crate::mqtt::slugify(base_name);
        let base = format!("{}.{slug}", domain.as_str());
        let mut candidate = base.clone();
        let mut n = 2usize;
        while states.get(&candidate).is_some()
            || registry.entity_id_taken(&candidate)
            || taken_ids.contains(&candidate)
        {
            candidate = format!("{base}_{n}");
            n += 1;
        }
        candidate
    };
    taken_ids.insert(entity_id.clone());

    let availability = m.get("availability").and_then(yaml_val_to_template_str);
    let icon = m.get("icon").and_then(yaml_val_to_template_str);
    let entity_picture = m.get("entity_picture").and_then(yaml_val_to_template_str);
    let device_class = m
        .get("device_class")
        .and_then(Value::as_str)
        .map(String::from);
    let unit_of_measurement = if domain == Domain::Sensor {
        m.get("unit_of_measurement")
            .and_then(Value::as_str)
            .map(String::from)
    } else {
        None
    };
    let state_class = if domain == Domain::Sensor {
        m.get("state_class")
            .and_then(Value::as_str)
            .map(String::from)
    } else {
        None
    };

    let mut attributes = Vec::new();
    if let Some(Value::Object(am)) = m.get("attributes") {
        for (k, v) in am {
            let tpl = match v {
                Value::Array(_) | Value::Object(_) => AttrTemplate::Complex(v.clone()),
                _ => match yaml_val_to_template_str(v) {
                    Some(s) => AttrTemplate::Scalar(s),
                    None => continue,
                },
            };
            attributes.push((k.clone(), tpl));
        }
    }

    Ok(TemplateEntityDef {
        domain,
        entity_id,
        unique_id,
        name,
        state,
        availability,
        icon,
        entity_picture,
        device_class,
        unit_of_measurement,
        state_class,
        attributes,
        disabled,
    })
}

fn merge_listeners(dst: &mut template::Listeners, src: template::Listeners) {
    dst.all |= src.all;
    dst.time |= src.time;
    dst.all_lifecycle |= src.all_lifecycle;
    for e in src.entities {
        if !dst.entities.contains(&e) {
            dst.entities.push(e);
        }
    }
    for d in src.domains {
        if !dst.domains.contains(&d) {
            dst.domains.push(d);
        }
    }
    for d in src.domains_lifecycle {
        if !dst.domains_lifecycle.contains(&d) {
            dst.domains_lifecycle.push(d);
        }
    }
}

fn result_as_boolean(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => Some(n.as_f64().is_some_and(|f| f != 0.0)),
        Value::String(s) => {
            let low = s.trim().to_ascii_lowercase();
            match low.as_str() {
                "true" | "yes" | "on" | "enable" | "1" => Some(true),
                "false" | "no" | "off" | "disable" | "0" => Some(false),
                "none" | "unknown" | "unavailable" | "" => None,
                _ => Some(false),
            }
        }
        Value::Null => None,
        _ => Some(false),
    }
}

fn render_complex_attr(
    states: &Arc<States>,
    v: &Value,
    vars: &Value,
    listeners: &mut template::Listeners,
) -> Result<Value, String> {
    match v {
        Value::String(s) => {
            let (text, l) = template::render(states, s, vars, false)?;
            merge_listeners(listeners, l);
            Ok(template::result(s, &text))
        }
        Value::Array(a) => a
            .iter()
            .map(|item| render_complex_attr(states, item, vars, listeners))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, val) in m {
                out.insert(
                    k.clone(),
                    render_complex_attr(states, val, vars, listeners)?,
                );
            }
            Ok(Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

fn build_static_attrs(
    states: &Arc<States>,
    def: &TemplateEntityDef,
    vars: &Value,
    listeners: &mut template::Listeners,
) -> Map<String, Value> {
    let mut attrs = Map::new();
    if let Some(sc) = &def.state_class {
        attrs.insert("state_class".into(), Value::String(sc.clone()));
    }
    if let Some(uom) = &def.unit_of_measurement {
        attrs.insert("unit_of_measurement".into(), Value::String(uom.clone()));
    }
    if let Some(dc) = &def.device_class {
        attrs.insert("device_class".into(), Value::String(dc.clone()));
    }
    if let Some(name_tpl) = &def.name {
        if template::is_static(name_tpl) {
            attrs.insert("friendly_name".into(), Value::String(name_tpl.clone()));
        } else if let Ok((text, l)) = template::render(states, name_tpl, vars, false) {
            merge_listeners(listeners, l);
            if !text.is_empty() {
                attrs.insert("friendly_name".into(), Value::String(text));
            }
        }
    }
    attrs
}

fn init_trigger_entity(
    states: &Arc<States>,
    restore: &Restore,
    registry: &Registry,
    ent: &TriggerBasedEntity,
) {
    let mut dummy = template::Listeners::default();
    let mut attrs = build_static_attrs(states, &ent.def, &json!({}), &mut dummy);
    let mut initial_state = "unknown".to_string();
    let reg_id = registry.entry_id(&ent.def.entity_id);
    if let Some(restored) = restore.last_state(&ent.def.entity_id, reg_id.as_deref()) {
        if let Some(s) = restored["state"].as_str() {
            initial_state = s.to_string();
        }
        if let Some(rattrs) = restored["attributes"].as_object() {
            for (k, v) in rattrs {
                if k == "icon"
                    && let Some(s) = v.as_str()
                {
                    *ent.last_icon.lock().unwrap() = Some(s.to_string());
                }
                attrs.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }
    states.set(
        &ent.def.entity_id,
        &initial_state,
        attrs,
        Context::new(None),
    );
}

fn eval_entity(
    states: &Arc<States>,
    def: &TemplateEntityDef,
    last_icon: &Mutex<Option<String>>,
    last_picture: &Mutex<Option<String>>,
    vars: &Value,
    ctx: Context,
) -> template::Listeners {
    let mut combined = template::Listeners::default();
    let is_initial = states.get(&def.entity_id).is_none();

    let avail = match &def.availability {
        None => true,
        Some(tpl) => match template::render(states, tpl, vars, false) {
            Ok((text, l)) => {
                merge_listeners(&mut combined, l);
                result_as_boolean(&template::result(tpl, &text)).unwrap_or(false)
            }
            Err(e) => {
                eprintln!("template {}: availability error: {e}", def.entity_id);
                false
            }
        },
    };

    let mut attrs = build_static_attrs(states, def, vars, &mut combined);

    if !avail {
        // When unavailable on startup, HA evaluates icon once; on subsequent unavailable
        // transitions, it preserves the previous icon and omits dynamic attributes.
        if is_initial {
            if let Some(icon_tpl) = &def.icon
                && let Ok((text, l)) = template::render(states, icon_tpl, vars, false)
            {
                merge_listeners(&mut combined, l);
                if !text.is_empty() {
                    *last_icon.lock().unwrap() = Some(text.clone());
                    attrs.insert("icon".into(), Value::String(text));
                }
            }
            if let Some(pic_tpl) = &def.entity_picture
                && let Ok((text, l)) = template::render(states, pic_tpl, vars, false)
            {
                merge_listeners(&mut combined, l);
                if !text.is_empty() {
                    *last_picture.lock().unwrap() = Some(text.clone());
                    attrs.insert("entity_picture".into(), Value::String(text));
                }
            }
        } else {
            if let Some(icon) = last_icon.lock().unwrap().as_ref() {
                attrs.insert("icon".into(), Value::String(icon.clone()));
            }
            if let Some(pic) = last_picture.lock().unwrap().as_ref() {
                attrs.insert("entity_picture".into(), Value::String(pic.clone()));
            }
        }
        states.set(&def.entity_id, "unavailable", attrs, ctx);
        return combined;
    }

    let state_str = match template::render(states, &def.state, vars, false) {
        Ok((text, l)) => {
            merge_listeners(&mut combined, l);
            match def.domain {
                Domain::Sensor => {
                    if text == "None" || text == "unknown" {
                        "unknown".to_string()
                    } else {
                        text
                    }
                }
                Domain::BinarySensor => {
                    let parsed = template::result(&def.state, &text);
                    match result_as_boolean(&parsed) {
                        Some(true) => "on".to_string(),
                        Some(false) => "off".to_string(),
                        None => {
                            if text.trim().eq_ignore_ascii_case("unavailable") {
                                "unavailable".to_string()
                            } else {
                                "unknown".to_string()
                            }
                        }
                    }
                }
            }
        }
        Err(e) => {
            eprintln!("template {}: state error: {e}", def.entity_id);
            "unavailable".to_string()
        }
    };

    if let Some(icon_tpl) = &def.icon {
        match template::render(states, icon_tpl, vars, false) {
            Ok((text, l)) => {
                merge_listeners(&mut combined, l);
                if !text.is_empty() {
                    *last_icon.lock().unwrap() = Some(text.clone());
                    attrs.insert("icon".into(), Value::String(text));
                }
            }
            Err(e) => eprintln!("template {}: icon error: {e}", def.entity_id),
        }
    }
    if let Some(pic_tpl) = &def.entity_picture {
        match template::render(states, pic_tpl, vars, false) {
            Ok((text, l)) => {
                merge_listeners(&mut combined, l);
                if !text.is_empty() {
                    *last_picture.lock().unwrap() = Some(text.clone());
                    attrs.insert("entity_picture".into(), Value::String(text));
                }
            }
            Err(e) => eprintln!("template {}: entity_picture error: {e}", def.entity_id),
        }
    }

    for (k, attr_tpl) in &def.attributes {
        let rendered = match attr_tpl {
            AttrTemplate::Scalar(tpl) => {
                template::render(states, tpl, vars, false).map(|(t, l)| {
                    merge_listeners(&mut combined, l);
                    template::result(tpl, &t)
                })
            }
            AttrTemplate::Complex(v) => render_complex_attr(states, v, vars, &mut combined),
        };
        match rendered {
            Ok(val) => {
                attrs.insert(k.clone(), val);
            }
            Err(e) => eprintln!("template {}: attribute '{k}' error: {e}", def.entity_id),
        }
    }

    states.set(&def.entity_id, &state_str, attrs, ctx);
    combined
}

fn eval_state_based(states: &Arc<States>, ent: &StateBasedEntity) {
    let this = states
        .get(&ent.def.entity_id)
        .map(|s| s.json())
        .unwrap_or(Value::Null);
    let vars = json!({ "this": this });
    let listeners = eval_entity(
        states,
        &ent.def,
        &ent.last_icon,
        &ent.last_picture,
        &vars,
        Context::new(None),
    );
    *ent.listeners.lock().unwrap() = listeners;
}

fn eval_trigger_based(
    states: &Arc<States>,
    ent: &TriggerBasedEntity,
    trigger: &Value,
    ctx: Context,
) {
    let this = states
        .get(&ent.def.entity_id)
        .map(|s| s.json())
        .unwrap_or(Value::Null);
    let vars = json!({
        "this": this,
        "trigger": trigger,
    });
    eval_entity(
        states,
        &ent.def,
        &ent.last_icon,
        &ent.last_picture,
        &vars,
        ctx,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn test_app(yaml: &str) -> (Arc<App>, PathBuf) {
        let dir = crate::e2e_tests::fixture_dir();
        let cfg = dir.join("config");
        std::fs::write(cfg.join("configuration.yaml"), yaml).unwrap();
        let app = Arc::new(App::load(&cfg, &dir.join("frontend"), false).unwrap());
        (app, dir)
    }

    async fn settle() {
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    }

    fn assert_matches_step(app: &App, step: &Value) {
        let step_name = step["step"].as_str().unwrap();
        let expected_states = step["states"].as_object().unwrap();
        for (eid, exp) in expected_states {
            let got = app
                .states
                .get(eid)
                .unwrap_or_else(|| panic!("{step_name}: missing state for {eid}"));
            assert_eq!(
                got.state,
                exp["state"].as_str().unwrap(),
                "{step_name}: {eid} state mismatch"
            );
            assert_eq!(
                &Value::Object(got.attributes.clone()),
                &exp["attributes"],
                "{step_name}: {eid} attributes mismatch"
            );
        }
    }

    #[tokio::test]
    async fn step3_template_entities_replay_ha_recording() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../compat/fixtures/step3/template-entities.json"
        ))
        .unwrap();
        let (app, dir) = test_app(
            r#"homeassistant:
template:
  - sensor:
      - name: Power Watts
        unique_id: power_watts
        unit_of_measurement: "W"
        device_class: power
        state_class: measurement
        state: "{{ states('sensor.raw_a') | float(0) + states('sensor.raw_b') | float(0) }}"
        availability: "{{ states('sensor.raw_a') not in ['unavailable', 'unknown'] }}"
        icon: "{% if states('sensor.raw_a') | float(0) > 100 %}mdi:flash-alert{% else %}mdi:flash{% endif %}"
        attributes:
          raw_a: "{{ states('sensor.raw_a') }}"
          doubled: "{{ (states('sensor.raw_a') | float(0)) * 2 }}"
  - binary_sensor:
      - name: High Power
        unique_id: high_power
        device_class: problem
        state: "{{ states('sensor.power_watts') | float(0) > 150 }}"
        availability: "{{ states('sensor.power_watts') not in ['unavailable', 'unknown'] }}"
        attributes:
          threshold: 150
  - trigger:
      - trigger: state
        entity_id: sensor.pulse
    sensor:
      - name: Pulse Counter
        unique_id: pulse_counter
        state: "{{ (this.state | int(0)) + 1 }}"
        attributes:
          last_pulse: "{{ trigger.to_state.state if trigger.to_state is not none else 'none' }}"
"#,
        );
        start(&app);
        settle().await;

        let steps = fixture["steps"].as_array().unwrap();
        assert_matches_step(&app, &steps[0]);

        app.states
            .set("sensor.raw_a", "80", Map::new(), Context::new(None));
        app.states
            .set("sensor.raw_b", "40", Map::new(), Context::new(None));
        settle().await;
        assert_matches_step(&app, &steps[1]);

        app.states
            .set("sensor.raw_a", "120", Map::new(), Context::new(None));
        settle().await;
        assert_matches_step(&app, &steps[2]);

        app.states.set(
            "sensor.raw_a",
            "unavailable",
            Map::new(),
            Context::new(None),
        );
        settle().await;
        assert_matches_step(&app, &steps[3]);

        app.states
            .set("sensor.raw_a", "50", Map::new(), Context::new(None));
        settle().await;
        assert_matches_step(&app, &steps[4]);

        app.states
            .set("sensor.pulse", "tick1", Map::new(), Context::new(None));
        settle().await;
        assert_matches_step(&app, &steps[5]);

        app.states
            .set("sensor.pulse", "tick2", Map::new(), Context::new(None));
        settle().await;
        assert_matches_step(&app, &steps[6]);

        let comps = app.components();
        assert!(comps.contains(&"template"));
        assert!(comps.contains(&"binary_sensor"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn package_merge_and_trigger_condition() {
        let (app, dir) = test_app(
            r#"homeassistant:
  packages:
    pkg_one:
      template:
        - trigger:
            - trigger: state
              entity_id: sensor.src
          condition:
            - condition: template
              value_template: "{{ trigger.to_state.state != 'ignore' }}"
          sensor:
            - name: Filtered Counter
              state: "{{ (this.state | int(0)) + 1 }}"
"#,
        );
        start(&app);
        settle().await;

        assert_eq!(
            app.states.get("sensor.filtered_counter").unwrap().state,
            "unknown"
        );

        app.states
            .set("sensor.src", "ignore", Map::new(), Context::new(None));
        settle().await;
        assert_eq!(
            app.states.get("sensor.filtered_counter").unwrap().state,
            "unknown"
        );

        app.states
            .set("sensor.src", "go", Map::new(), Context::new(None));
        settle().await;
        assert_eq!(
            app.states.get("sensor.filtered_counter").unwrap().state,
            "1"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
