//! `command_line:` sensors and binary sensors.
//! Follows HA 2026.11.2 `components/command_line/`.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::process::Command;

use crate::App;
use crate::rest::{
    eval_availability, extract_json_attributes, parse_duration, render_str, unique_entity_id,
};
use crate::state::{Context, States};
use crate::template;

/// Parsed `command_line:` entries from `configuration.yaml`.
#[derive(Debug, Default)]
pub struct CommandLineEntities {
    entities: Vec<CommandLineEntity>,
}

#[derive(Debug, Clone)]
pub struct CommandLineEntity {
    entity_id: String,
    is_binary: bool,
    name: String,
    command: String,
    value_template: Option<String>,
    availability: Option<String>,
    json_attributes: Vec<String>,
    payload_on: String,
    payload_off: String,
    command_timeout: Duration,
    scan_interval: Duration,
    unit_of_measurement: Option<Value>,
    device_class: Option<Value>,
    state_class: Option<Value>,
    icon: Option<Value>,
}

impl CommandLineEntities {
    pub fn load(entries: &[Value]) -> Self {
        let mut entities = Vec::new();
        let mut seen_ids = HashSet::new();
        for entry in entries {
            let Some(obj) = entry.as_object() else {
                continue;
            };
            for (key, is_binary) in [("sensor", false), ("binary_sensor", true)] {
                let items = match obj.get(key) {
                    Some(Value::Array(a)) => a.as_slice(),
                    Some(v @ Value::Object(_)) => std::slice::from_ref(v),
                    _ => &[],
                };
                for item in items {
                    if let Some(ent) = parse_entity(item, is_binary, &mut seen_ids) {
                        entities.push(ent);
                    }
                }
            }
        }
        Self { entities }
    }

    pub fn is_empty(&self) -> bool {
        self.entities.is_empty()
    }
}

fn parse_entity(
    val: &Value,
    is_binary: bool,
    seen_ids: &mut HashSet<String>,
) -> Option<CommandLineEntity> {
    let obj = val.as_object()?;
    let Some(command) = obj.get("command").and_then(Value::as_str) else {
        eprintln!("command_line: entry missing required 'command'");
        return None;
    };
    let domain = if is_binary { "binary_sensor" } else { "sensor" };
    let default_name = if is_binary {
        "Command Binary Sensor"
    } else {
        "Command Sensor"
    };
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(default_name)
        .to_string();
    let entity_id = unique_entity_id(domain, &name, seen_ids);
    let value_template = obj
        .get("value_template")
        .and_then(Value::as_str)
        .map(String::from);
    let availability = obj
        .get("availability")
        .or_else(|| obj.get("availability_template"))
        .and_then(Value::as_str)
        .map(String::from);
    let json_attributes = obj
        .get("json_attributes")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let payload_on = obj
        .get("payload_on")
        .and_then(Value::as_str)
        .unwrap_or("ON")
        .to_string();
    let payload_off = obj
        .get("payload_off")
        .and_then(Value::as_str)
        .unwrap_or("OFF")
        .to_string();
    let command_timeout = parse_duration(obj.get("command_timeout"), Duration::from_secs(15));
    let scan_interval = parse_duration(obj.get("scan_interval"), Duration::from_secs(60));

    Some(CommandLineEntity {
        entity_id,
        is_binary,
        name,
        command: command.to_string(),
        value_template,
        availability,
        json_attributes,
        payload_on,
        payload_off,
        command_timeout,
        scan_interval,
        unit_of_measurement: obj.get("unit_of_measurement").cloned(),
        device_class: obj.get("device_class").cloned(),
        state_class: obj.get("state_class").cloned(),
        icon: obj.get("icon").cloned(),
    })
}

/// Perform initial poll for all `command_line:` entities and spawn periodic polling tasks.
pub async fn start(app: &Arc<App>) {
    refresh_all(app).await;
    for (idx, ent) in app.command_line_entities.entities.iter().enumerate() {
        let app = app.clone();
        let interval = ent.scan_interval;
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.tick().await; // skip immediate tick (already polled above)
            loop {
                ticker.tick().await;
                poll_entity(&app, &app.command_line_entities.entities[idx]).await;
            }
        });
    }
}

/// Poll all `command_line:` entities once.
pub async fn refresh_all(app: &Arc<App>) {
    for ent in &app.command_line_entities.entities {
        poll_entity(app, ent).await;
    }
}

/// Poll any `command_line:` entity in `entity_ids`.
pub async fn refresh_entities(app: &Arc<App>, entity_ids: &[String]) {
    for ent in &app.command_line_entities.entities {
        if entity_ids.iter().any(|id| id == &ent.entity_id) {
            poll_entity(app, ent).await;
        }
    }
}

async fn poll_entity(app: &Arc<App>, ent: &CommandLineEntity) {
    let empty_vars = json!({});
    let cmd_str = match render_str(&app.states, &ent.command, &empty_vars) {
        Ok(c) => c,
        Err(e) => {
            eprintln!(
                "command_line {}: command template error: {e}",
                ent.entity_id
            );
            set_unknown(&app.states, ent);
            return;
        }
    };

    let output = tokio::time::timeout(
        ent.command_timeout,
        Command::new("sh")
            .arg("-c")
            .arg(&cmd_str)
            .kill_on_drop(true)
            .output(),
    )
    .await;

    let stdout = match output {
        Ok(Ok(out)) if out.status.success() => {
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        }
        Ok(Ok(out)) => {
            eprintln!(
                "command_line {}: command exited with status {}",
                ent.entity_id,
                out.status.code().unwrap_or(-1)
            );
            set_unknown(&app.states, ent);
            return;
        }
        Ok(Err(e)) => {
            eprintln!("command_line {}: failed to run command: {e}", ent.entity_id);
            set_unknown(&app.states, ent);
            return;
        }
        Err(_) => {
            eprintln!(
                "command_line {}: command timed out after {:?}",
                ent.entity_id, ent.command_timeout
            );
            set_unknown(&app.states, ent);
            return;
        }
    };

    let parsed_json = serde_json::from_str::<Value>(&stdout).ok();
    let mut vars = json!({
        "value": stdout,
        "entity_id": ent.entity_id,
    });
    if let Some(j) = &parsed_json {
        vars["value_json"] = j.clone();
    }

    if let Some(avail_tpl) = &ent.availability
        && !eval_availability(&app.states, avail_tpl, &vars)
    {
        let attrs = static_attrs(ent, None);
        app.states
            .set(&ent.entity_id, "unavailable", attrs, Context::new(None));
        return;
    }

    let extracted_attrs = extract_json_attributes(parsed_json.as_ref(), None, &ent.json_attributes);
    let attrs = static_attrs(ent, extracted_attrs.as_ref());

    let raw_val = match &ent.value_template {
        Some(tpl) => match template::render(&app.states, tpl, &vars, false) {
            Ok((s, _)) => Some(s),
            Err(e) => {
                eprintln!("command_line {}: value_template error: {e}", ent.entity_id);
                None
            }
        },
        None => Some(stdout),
    };

    let state = match (ent.is_binary, raw_val) {
        (false, Some(s)) => s,
        (false, None) | (true, None) => "unknown".to_string(),
        (true, Some(s)) => {
            let trimmed = s.trim();
            if trimmed == ent.payload_on {
                "on".to_string()
            } else if trimmed == ent.payload_off {
                "off".to_string()
            } else {
                "unknown".to_string()
            }
        }
    };

    app.states
        .set(&ent.entity_id, &state, attrs, Context::new(None));
}

fn set_unknown(states: &States, ent: &CommandLineEntity) {
    let attrs = static_attrs(ent, None);
    states.set(&ent.entity_id, "unknown", attrs, Context::new(None));
}

fn static_attrs(
    ent: &CommandLineEntity,
    json_attrs: Option<&Map<String, Value>>,
) -> Map<String, Value> {
    let mut a = Map::new();
    if let Some(ja) = json_attrs {
        for (k, v) in ja {
            a.insert(k.clone(), v.clone());
        }
    }
    if let Some(u) = &ent.unit_of_measurement {
        a.insert("unit_of_measurement".into(), u.clone());
    }
    if let Some(dc) = &ent.device_class {
        a.insert("device_class".into(), dc.clone());
    }
    if let Some(sc) = &ent.state_class {
        a.insert("state_class".into(), sc.clone());
    }
    if let Some(ic) = &ent.icon {
        a.insert("icon".into(), ic.clone());
    }
    a.insert("friendly_name".into(), Value::String(ent.name.clone()));
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn timeout_and_availability() {
        let dir = crate::e2e_tests::fixture_dir();
        std::fs::write(
            dir.join("config/configuration.yaml"),
            r#"command_line:
  - sensor:
      name: Slow Sensor
      command: "sleep 2 && echo ok"
      command_timeout: 0.1
  - sensor:
      name: Avail Sensor
      command: 'echo "{\"ok\": false, \"v\": 12}"'
      value_template: "{{ value_json.v }}"
      availability: "{{ value_json.ok }}"
"#,
        )
        .unwrap();

        let app = Arc::new(App::load(&dir.join("config"), &dir.join("frontend"), false).unwrap());
        refresh_all(&app).await;

        assert_eq!(
            app.states.get("sensor.slow_sensor").unwrap().state,
            "unknown"
        );
        assert_eq!(
            app.states.get("sensor.avail_sensor").unwrap().state,
            "unavailable"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
