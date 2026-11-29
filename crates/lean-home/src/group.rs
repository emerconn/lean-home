//! HA's `group` config entries (light groups from `.storage/core.config_entries`):
//! state & attribute aggregation from member lights, reactive updates on member changes,
//! and `light.{turn_on,turn_off,toggle}` forwarding.

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::App;
use crate::helpers::slugify;
use crate::registry::Registry;
use crate::services;
use crate::state::{Context, States};

#[derive(Clone, Debug)]
pub struct LightGroup {
    pub entity_id: String,
    pub name: String,
    pub members: Vec<String>,
}

#[derive(Default)]
pub struct Groups {
    pub lights: Vec<LightGroup>,
}

impl Groups {
    pub fn load(registry: &Registry, states: &States) -> Self {
        let mut lights = Vec::new();
        for entry in &registry.config_entries {
            if entry["domain"] != "group" || !entry["disabled_by"].is_null() {
                continue;
            }
            let opts = &entry["options"];
            if opts["group_type"] != "light" {
                continue;
            }
            let name = opts["name"]
                .as_str()
                .or_else(|| entry["title"].as_str())
                .unwrap_or("Light Group")
                .to_string();
            let members: Vec<String> = opts["entities"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect();
            let entity_id = entry["entry_id"]
                .as_str()
                .and_then(|eid| registry.entity("group", "light", Some(eid)))
                .and_then(|e| e["entity_id"].as_str())
                .map(String::from)
                .unwrap_or_else(|| format!("light.{}", slugify(&name)));
            lights.push(LightGroup {
                entity_id,
                name,
                members,
            });
        }
        let groups = Self { lights };
        groups.refresh_all(states, &Context::new(None));
        groups
    }

    pub fn refresh_all(&self, states: &States, ctx: &Context) {
        for g in &self.lights {
            g.publish(states, ctx);
        }
    }

    pub fn refresh_for_member(&self, states: &States, member_id: &str, ctx: &Context) {
        for g in &self.lights {
            if g.members.iter().any(|m| m == member_id) {
                g.publish(states, ctx);
            }
        }
    }

    pub fn find_light(&self, entity_id: &str) -> Option<&LightGroup> {
        self.lights.iter().find(|g| g.entity_id == entity_id)
    }

    /// Forward `light.{turn_on,turn_off,toggle}` (or `homeassistant.*`) for a light group
    /// to its member entities. Returns `true` if `entity_id` is a light group.
    pub fn call_light_service(
        &self,
        app: &App,
        entity_id: &str,
        service: &str,
        data: &Value,
        ctx: &Context,
    ) -> bool {
        let Some(group) = self.find_light(entity_id) else {
            return false;
        };
        let forwarded_service = match service {
            "toggle" => {
                let is_on = app.states.get(entity_id).is_some_and(|s| s.state == "on");
                if is_on { "turn_off" } else { "turn_on" }
            }
            "turn_on" | "turn_off" => service,
            _ => return true,
        };
        let mut fwd_data = data.as_object().cloned().unwrap_or_default();
        fwd_data.insert("entity_id".into(), json!(group.members));
        let _ = services::call_sync(
            app,
            "light",
            forwarded_service,
            &Value::Object(fwd_data),
            &Value::Null,
            ctx.clone(),
        );
        true
    }
}

/// Spawn a background task that updates light group states whenever a member light changes.
pub fn start(app: Arc<App>) {
    if app.groups.lights.is_empty() {
        return;
    }
    let (mut rx, _) = app.states.subscribe();
    tokio::spawn(async move {
        while let Ok(change) = rx.recv().await {
            app.groups
                .refresh_for_member(&app.states, &change.entity_id, &change.context);
        }
    });
}

impl LightGroup {
    pub fn publish(&self, states: &States, ctx: &Context) {
        let member_states: Vec<_> = self
            .members
            .iter()
            .filter_map(|id| states.get(id))
            .collect();

        let any_on = member_states.iter().any(|s| s.state == "on");
        let any_off = member_states.iter().any(|s| s.state == "off");
        let any_unknown = member_states.iter().any(|s| s.state == "unknown");
        let state = if any_on {
            "on"
        } else if any_off || member_states.is_empty() {
            "off"
        } else if any_unknown {
            "unknown"
        } else {
            "unavailable"
        };

        let mut supported_color_modes: Vec<String> = Vec::new();
        let mut seen_modes: HashSet<String> = HashSet::new();
        let mut supported_features: u64 = 0;

        for s in &member_states {
            if let Some(modes) = s
                .attributes
                .get("supported_color_modes")
                .and_then(Value::as_array)
            {
                for m in modes.iter().filter_map(Value::as_str) {
                    if seen_modes.insert(m.to_string()) {
                        supported_color_modes.push(m.to_string());
                    }
                }
            }
            if let Some(sf) = s
                .attributes
                .get("supported_features")
                .and_then(Value::as_u64)
            {
                supported_features |= sf;
            }
        }

        let on_members: Vec<_> = member_states.iter().filter(|s| s.state == "on").collect();

        let (color_mode, brightness) = if state == "on" {
            let cm = on_members
                .iter()
                .filter_map(|s| s.attributes.get("color_mode").and_then(Value::as_str))
                .next()
                .map(|s| Value::String(s.to_string()))
                .unwrap_or(Value::Null);
            let b_vals: Vec<f64> = on_members
                .iter()
                .filter_map(|s| s.attributes.get("brightness").and_then(Value::as_f64))
                .collect();
            let b = if b_vals.is_empty() {
                Value::Null
            } else {
                let avg = (b_vals.iter().sum::<f64>() / b_vals.len() as f64).round() as u64;
                json!(avg)
            };
            (cm, b)
        } else {
            (Value::Null, Value::Null)
        };

        let mut attrs = Map::new();
        attrs.insert("supported_color_modes".into(), json!(supported_color_modes));
        attrs.insert("color_mode".into(), color_mode);
        attrs.insert("brightness".into(), brightness);

        if state == "on" {
            if let Some(avg_kelvin) = avg_u64(&on_members, "color_temp_kelvin") {
                attrs.insert("color_temp_kelvin".into(), json!(avg_kelvin));
            }
            for key in [
                "hs_color",
                "rgb_color",
                "xy_color",
                "rgbw_color",
                "rgbww_color",
            ] {
                if let Some(avg_vec) =
                    avg_tuple(&on_members, key, key != "hs_color" && key != "xy_color")
                {
                    attrs.insert(key.into(), Value::Array(avg_vec));
                }
            }
        }

        attrs.insert("entity_id".into(), json!(self.members));
        attrs.insert("friendly_name".into(), json!(self.name));
        attrs.insert("supported_features".into(), json!(supported_features));

        states.set(&self.entity_id, state, attrs, ctx.clone());
    }
}

fn avg_u64(members: &[&Arc<crate::state::State>], key: &str) -> Option<u64> {
    let vals: Vec<f64> = members
        .iter()
        .filter_map(|s| s.attributes.get(key).and_then(Value::as_f64))
        .collect();
    if vals.is_empty() {
        None
    } else {
        Some((vals.iter().sum::<f64>() / vals.len() as f64).round() as u64)
    }
}

fn avg_tuple(
    members: &[&Arc<crate::state::State>],
    key: &str,
    round_int: bool,
) -> Option<Vec<Value>> {
    let tuples: Vec<Vec<f64>> = members
        .iter()
        .filter_map(|s| {
            s.attributes
                .get(key)
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_f64).collect::<Vec<_>>())
        })
        .filter(|v| !v.is_empty())
        .collect();
    let len = tuples.first()?.len();
    if tuples.iter().any(|t| t.len() != len) {
        return None;
    }
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let sum: f64 = tuples.iter().map(|t| t[i]).sum();
        let avg = sum / tuples.len() as f64;
        if round_int {
            out.push(json!(avg.round() as u64));
        } else {
            out.push(json!(avg));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn replay_light_group_fixture() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../compat/fixtures/helpers-groups/cases.json"
        ))
        .unwrap();

        let dir = std::env::temp_dir().join(format!("lean-home-group-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".storage")).unwrap();
        fs::write(
            dir.join(".storage/core.config_entries"),
            serde_json::to_string(&fixture["storage_files"]["core.config_entries"]).unwrap(),
        )
        .unwrap();

        let reg = Registry::load(&dir).unwrap();
        let states = States::default();
        let ctx = Context::new(None);

        states.set(
            "light.lamp_1",
            "on",
            json!({"brightness": 100, "color_mode": "brightness", "supported_color_modes": ["brightness"]})
                .as_object()
                .unwrap()
                .clone(),
            ctx.clone(),
        );
        states.set(
            "light.lamp_2",
            "off",
            json!({"color_mode": null, "supported_color_modes": ["brightness"]})
                .as_object()
                .unwrap()
                .clone(),
            ctx.clone(),
        );

        let groups = Groups::load(&reg, &states);
        let steps = fixture["light_group_steps"].as_array().unwrap();

        // Step 0: one_on_one_off
        let st0 = states.get("light.living_lights").unwrap();
        assert_eq!(st0.state, steps[0]["group"]["state"].as_str().unwrap());
        assert_eq!(
            Value::Object(st0.attributes.clone()),
            steps[0]["group"]["attributes"]
        );

        // Step 1: both_on_avg_brightness
        states.set(
            "light.lamp_2",
            "on",
            json!({"brightness": 200, "color_mode": "brightness", "supported_color_modes": ["brightness"]})
                .as_object()
                .unwrap()
                .clone(),
            ctx.clone(),
        );
        groups.refresh_for_member(&states, "light.lamp_2", &ctx);
        let st1 = states.get("light.living_lights").unwrap();
        assert_eq!(st1.state, steps[1]["group"]["state"].as_str().unwrap());
        assert_eq!(
            Value::Object(st1.attributes.clone()),
            steps[1]["group"]["attributes"]
        );

        // Step 2: both_off
        states.set(
            "light.lamp_1",
            "off",
            json!({"supported_color_modes": ["brightness"]})
                .as_object()
                .unwrap()
                .clone(),
            ctx.clone(),
        );
        states.set(
            "light.lamp_2",
            "off",
            json!({"supported_color_modes": ["brightness"]})
                .as_object()
                .unwrap()
                .clone(),
            ctx.clone(),
        );
        groups.refresh_for_member(&states, "light.lamp_1", &ctx);
        let st2 = states.get("light.living_lights").unwrap();
        assert_eq!(st2.state, steps[2]["group"]["state"].as_str().unwrap());
        assert_eq!(
            Value::Object(st2.attributes.clone()),
            steps[2]["group"]["attributes"]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn light_group_service_forwarding() {
        let dir = crate::e2e_tests::fixture_dir();
        let entries = json!({
            "version": 1,
            "minor_version": 5,
            "key": "core.config_entries",
            "data": {
                "entries": [{
                    "domain": "group",
                    "entry_id": "g1",
                    "disabled_by": null,
                    "source": "user",
                    "title": "Test Group",
                    "data": {},
                    "options": {
                        "group_type": "light",
                        "name": "Test Group",
                        "entities": ["light.a", "light.b"]
                    }
                }]
            }
        });
        fs::write(
            dir.join("config/.storage/core.config_entries"),
            entries.to_string(),
        )
        .unwrap();
        let app = App::load(&dir.join("config"), &dir.join("frontend"), false).unwrap();
        let ctx = Context::new(Some("u1".into()));
        let attrs = || {
            json!({"supported_color_modes": ["onoff"], "color_mode": null, "supported_features": 0})
                .as_object()
                .unwrap()
                .clone()
        };
        app.states.set("light.a", "off", attrs(), ctx.clone());
        app.states.set("light.b", "off", attrs(), ctx.clone());
        app.groups.refresh_all(&app.states, &ctx);
        assert_eq!(app.states.get("light.test_group").unwrap().state, "off");

        services::call_sync(
            &app,
            "light",
            "turn_on",
            &json!({"entity_id": "light.test_group"}),
            &Value::Null,
            ctx.clone(),
        )
        .unwrap();
        assert_eq!(app.states.get("light.a").unwrap().state, "on");
        assert_eq!(app.states.get("light.b").unwrap().state, "on");
        app.groups.refresh_all(&app.states, &ctx);
        assert_eq!(app.states.get("light.test_group").unwrap().state, "on");

        services::call_sync(
            &app,
            "light",
            "toggle",
            &json!({"entity_id": "light.test_group"}),
            &Value::Null,
            ctx.clone(),
        )
        .unwrap();
        assert_eq!(app.states.get("light.a").unwrap().state, "off");
        assert_eq!(app.states.get("light.b").unwrap().state, "off");

        let _ = fs::remove_dir_all(&dir);
    }
}
