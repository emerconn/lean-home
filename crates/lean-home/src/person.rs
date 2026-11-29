//! Persons: YAML `person:`, `.storage/person`, `person/*` WS commands, and
//! `device_tracker.*` -> `person.*` -> `zone.*` state resolution.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::App;
use crate::auth::write_store;
use crate::mqtt::slugify;
use crate::state::{Context, State, States};
use crate::zone::Zones;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PersonItem {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(default)]
    pub device_trackers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picture: Option<String>,
}

#[derive(Debug)]
struct Inner {
    yaml: Vec<PersonItem>,
    storage: Vec<PersonItem>,
}

pub struct Persons {
    path: PathBuf,
    inner: Mutex<Inner>,
}

impl Persons {
    pub fn load(
        config_dir: &Path,
        yaml_persons: &[Value],
        states: &States,
        zones: &Zones,
    ) -> Result<Self, String> {
        let mut yaml = Vec::new();
        for raw in yaml_persons {
            let Some(m) = raw.as_object() else {
                continue;
            };
            let Some(name) = m.get("name").and_then(Value::as_str) else {
                return Err("person: required key 'name' missing".into());
            };
            let id = m
                .get("id")
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| slugify(name));
            let user_id = m.get("user_id").and_then(Value::as_str).map(String::from);
            let device_trackers = m
                .get("device_trackers")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            let picture = m.get("picture").and_then(Value::as_str).map(String::from);
            yaml.push(PersonItem {
                id,
                name: name.into(),
                user_id,
                device_trackers,
                picture,
            });
        }

        let path = config_dir.join(".storage/person");
        let storage = match std::fs::read_to_string(&path) {
            Ok(s) => {
                let v: Value =
                    serde_json::from_str(&s).map_err(|e| format!("{}: {e}", path.display()))?;
                serde_json::from_value::<Vec<PersonItem>>(v["data"]["items"].clone())
                    .unwrap_or_default()
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };

        let persons = Self {
            path,
            inner: Mutex::new(Inner { yaml, storage }),
        };
        persons.recompute_all(states, zones);
        Ok(persons)
    }

    /// `person/list`: returns `{"storage": [...], "config": [...]}`.
    pub fn list(&self) -> Value {
        let inner = self.inner.lock().unwrap();
        json!({
            "storage": inner.storage,
            "config": inner.yaml,
        })
    }

    pub fn create(
        &self,
        msg: &Value,
        states: &States,
        zones: &Zones,
    ) -> Result<Value, (&'static str, String)> {
        let name = msg["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or((
                "invalid_format",
                "required key not provided @ data['name']".into(),
            ))?;
        let user_id = msg["user_id"].as_str().map(String::from);
        let device_trackers = msg["device_trackers"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        let picture = msg["picture"].as_str().map(String::from);

        let item = {
            let mut inner = self.inner.lock().unwrap();
            let base = slugify(name);
            let id = unique_id(&base, &inner);
            let item = PersonItem {
                id,
                name: name.into(),
                user_id,
                device_trackers,
                picture,
            };
            inner.storage.push(item.clone());
            self.save_locked(&inner)?;
            item
        };
        publish_person(&item, true, states);
        zones.sync_persons(states);
        Ok(json!(item))
    }

    pub fn update(
        &self,
        msg: &Value,
        states: &States,
        zones: &Zones,
    ) -> Result<Value, (&'static str, String)> {
        let person_id = msg["person_id"].as_str().ok_or((
            "invalid_format",
            "required key not provided @ data['person_id']".into(),
        ))?;
        let item = {
            let mut inner = self.inner.lock().unwrap();
            let Some(pos) = inner.storage.iter().position(|p| p.id == person_id) else {
                return Err(("not_found", format!("Person {person_id} not found")));
            };
            if let Some(name) = msg["name"].as_str() {
                inner.storage[pos].name = name.into();
            }
            if msg.get("user_id").is_some() {
                inner.storage[pos].user_id = msg["user_id"].as_str().map(String::from);
            }
            if let Some(trackers) = msg["device_trackers"].as_array() {
                inner.storage[pos].device_trackers = trackers
                    .iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect();
            }
            if msg.get("picture").is_some() {
                inner.storage[pos].picture = msg["picture"].as_str().map(String::from);
            }
            let item = inner.storage[pos].clone();
            self.save_locked(&inner)?;
            item
        };
        publish_person(&item, true, states);
        zones.sync_persons(states);
        Ok(json!(item))
    }

    pub fn delete(
        &self,
        msg: &Value,
        states: &States,
        zones: &Zones,
    ) -> Result<Value, (&'static str, String)> {
        let person_id = msg["person_id"].as_str().ok_or((
            "invalid_format",
            "required key not provided @ data['person_id']".into(),
        ))?;
        {
            let mut inner = self.inner.lock().unwrap();
            let Some(pos) = inner.storage.iter().position(|p| p.id == person_id) else {
                return Err(("not_found", format!("Person {person_id} not found")));
            };
            inner.storage.remove(pos);
            self.save_locked(&inner)?;
        }
        states.remove(&format!("person.{person_id}"));
        zones.sync_persons(states);
        Ok(Value::Null)
    }

    pub fn recompute_all(&self, states: &States, zones: &Zones) {
        let (yaml, storage) = {
            let inner = self.inner.lock().unwrap();
            (inner.yaml.clone(), inner.storage.clone())
        };
        for p in &yaml {
            publish_person(p, false, states);
        }
        for p in &storage {
            publish_person(p, true, states);
        }
        zones.sync_persons(states);
    }

    pub fn on_tracker_change(&self, tracker_id: &str, states: &States, zones: &Zones) {
        let matching: Vec<(PersonItem, bool)> = {
            let inner = self.inner.lock().unwrap();
            inner
                .yaml
                .iter()
                .filter(|p| p.device_trackers.iter().any(|t| t == tracker_id))
                .map(|p| (p.clone(), false))
                .chain(
                    inner
                        .storage
                        .iter()
                        .filter(|p| p.device_trackers.iter().any(|t| t == tracker_id))
                        .map(|p| (p.clone(), true)),
                )
                .collect()
        };
        if matching.is_empty() {
            return;
        }
        for (p, editable) in &matching {
            publish_person(p, *editable, states);
        }
        zones.sync_persons(states);
    }

    fn save_locked(&self, inner: &Inner) -> Result<(), (&'static str, String)> {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let doc = json!({
            "version": 1,
            "minor_version": 1,
            "key": "person",
            "data": {"items": inner.storage},
        });
        write_store(&self.path, &doc, false).map_err(|e| {
            (
                "unknown_error",
                format!("failed to save person storage: {e}"),
            )
        })
    }
}

fn unique_id(base: &str, inner: &Inner) -> String {
    let base = if base.is_empty() { "person" } else { base };
    let taken = |cand: &str| {
        inner.yaml.iter().any(|p| p.id == cand) || inner.storage.iter().any(|p| p.id == cand)
    };
    if !taken(base) {
        return base.into();
    }
    let mut i = 2;
    loop {
        let cand = format!("{base}_{i}");
        if !taken(&cand) {
            return cand;
        }
        i += 1;
    }
}

fn pick_tracker(trackers: &[String], states: &States) -> Option<Arc<State>> {
    let mut latest_non_gps: Option<Arc<State>> = None;
    let mut latest_gps: Option<Arc<State>> = None;
    for tid in trackers {
        let Some(st) = states.get(tid) else {
            continue;
        };
        if matches!(st.state.as_str(), "unknown" | "unavailable") {
            continue;
        }
        let is_gps = st.attributes.get("source_type").and_then(Value::as_str) == Some("gps");
        let slot = if is_gps {
            &mut latest_gps
        } else {
            &mut latest_non_gps
        };
        if slot
            .as_ref()
            .is_none_or(|cur| st.last_updated >= cur.last_updated)
        {
            *slot = Some(st);
        }
    }
    if let Some(ref st) = latest_non_gps
        && st.state == "home"
    {
        return latest_non_gps;
    }
    latest_gps.or(latest_non_gps)
}

fn publish_person(item: &PersonItem, editable: bool, states: &States) {
    let entity_id = format!("person.{}", item.id);
    let mut attrs = Map::new();
    attrs.insert("editable".into(), json!(editable));
    attrs.insert("id".into(), json!(item.id));
    attrs.insert("device_trackers".into(), json!(item.device_trackers));

    let mut state_str = "unknown".to_string();
    let mut in_zones: Vec<String> = Vec::new();

    if let Some(tr) = pick_tracker(&item.device_trackers, states) {
        state_str = tr.state.clone();
        let mut lat = tr.attributes.get("latitude").cloned();
        let mut lon = tr.attributes.get("longitude").cloned();

        if tr.state == "home" {
            in_zones.push("zone.home".into());
            if (lat.is_none() || lon.is_none())
                && let Some(home) = states.get("zone.home")
            {
                lat = home.attributes.get("latitude").cloned();
                lon = home.attributes.get("longitude").cloned();
            }
        } else if tr.state != "not_home" {
            // Match a non-passive zone by friendly_name.
            for z in states.all() {
                if !z.entity_id.starts_with("zone.") {
                    continue;
                }
                if z.attributes.get("passive").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                if z.attributes.get("friendly_name").and_then(Value::as_str) == Some(&tr.state) {
                    in_zones.push(z.entity_id.to_string());
                    if lat.is_none() || lon.is_none() {
                        lat = z.attributes.get("latitude").cloned();
                        lon = z.attributes.get("longitude").cloned();
                    }
                    break;
                }
            }
        }

        attrs.insert("in_zones".into(), json!(in_zones));
        if let Some(v) = lat {
            attrs.insert("latitude".into(), v);
        }
        if let Some(v) = lon {
            attrs.insert("longitude".into(), v);
        }
        if let Some(acc) = tr.attributes.get("gps_accuracy") {
            attrs.insert("gps_accuracy".into(), acc.clone());
        }
        attrs.insert("source".into(), json!(&*tr.entity_id));
    } else {
        attrs.insert("in_zones".into(), json!([]));
    }

    if let Some(uid) = &item.user_id {
        attrs.insert("user_id".into(), json!(uid));
    }
    if let Some(pic) = &item.picture {
        attrs.insert("entity_picture".into(), json!(pic));
    }
    attrs.insert("friendly_name".into(), json!(item.name));

    states.set(&entity_id, &state_str, attrs, Context::new(None));
}

/// Start listening for `device_tracker.*` state changes to update `person.*` and `zone.*`.
pub fn start(app: &Arc<App>) {
    let (mut rx, _) = app.states.subscribe();
    let app = app.clone();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ch) => {
                    if ch.entity_id.starts_with("device_tracker.") {
                        app.persons
                            .on_tracker_change(&ch.entity_id, &app.states, &app.zones);
                    }
                }
                Err(RecvError::Lagged(_)) => {
                    app.persons.recompute_all(&app.states, &app.zones);
                }
                Err(RecvError::Closed) => break,
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Core;

    #[test]
    fn person_and_zone_match_ha_step3_fixture() {
        let raw = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../compat/fixtures/step3/sun-person-zone.json"
        ))
        .expect("read sun-person-zone.json");
        let fix: Value = serde_json::from_str(&raw).expect("parse sun-person-zone.json");

        let dir =
            std::env::temp_dir().join(format!("lean-home-spz-{}", crate::auth::random_hex(6)));
        std::fs::create_dir_all(dir.join(".storage")).unwrap();
        std::fs::write(
            dir.join("configuration.yaml"),
            r#"homeassistant:
  name: Test Home
  latitude: 51.5074
  longitude: -0.1278
  elevation: 11
  time_zone: UTC
zone:
  - name: Work
    latitude: 51.5150
    longitude: -0.1400
    radius: 150
    icon: mdi:briefcase
  - name: Secret Spot
    latitude: 51.5300
    longitude: -0.1000
    radius: 100
    passive: true
person:
  - name: Alice
    id: alice
    device_trackers:
      - device_tracker.alice_phone
"#,
        )
        .unwrap();

        let cfg = crate::config::load(&dir).unwrap();
        let states = States::default();
        let zones = Zones::load(&dir, &cfg.core, &cfg.zones, &states).unwrap();
        let persons = Persons::load(&dir, &cfg.persons, &states, &zones).unwrap();

        for step in fix["ws"].as_array().unwrap() {
            let name = step["name"].as_str().unwrap();
            let req = &step["request"];
            let expected = &step["response"]["result"];
            let got = match req["type"].as_str().unwrap() {
                "zone/list" => zones.list(),
                "zone/create" => zones.create(req, &states).unwrap(),
                "person/list" => persons.list(),
                "person/create" => persons.create(req, &states, &zones).unwrap(),
                other => panic!("unexpected ws type {other}"),
            };
            assert_eq!(got, *expected, "ws step {name}");
        }

        for step in fix["tracking_steps"].as_array().unwrap() {
            let step_name = step["step"].as_str().unwrap();
            let tr = &step["tracker_set"];
            let eid = tr["entity_id"].as_str().unwrap();
            let st = tr["state"].as_str().unwrap();
            let attrs = tr["attributes"].as_object().cloned().unwrap_or_default();
            states.set(eid, st, attrs, Context::new(None));
            persons.on_tracker_change(eid, &states, &zones);

            for exp_p in step["persons"].as_array().unwrap() {
                let peid = exp_p["entity_id"].as_str().unwrap();
                let got = states.get(peid).unwrap_or_else(|| panic!("missing {peid}"));
                assert_eq!(
                    got.state,
                    exp_p["state"].as_str().unwrap(),
                    "{step_name} {peid} state"
                );
                assert_eq!(
                    Value::Object(got.attributes.clone()),
                    exp_p["attributes"],
                    "{step_name} {peid} attrs"
                );
            }
            for exp_z in step["zones"].as_array().unwrap() {
                let zeid = exp_z["entity_id"].as_str().unwrap();
                let got = states.get(zeid).unwrap_or_else(|| panic!("missing {zeid}"));
                assert_eq!(
                    got.state,
                    exp_z["state"].as_str().unwrap(),
                    "{step_name} {zeid} state"
                );
                assert_eq!(
                    Value::Object(got.attributes.clone()),
                    exp_z["attributes"],
                    "{step_name} {zeid} attrs"
                );
            }
        }

        // Verify storage persistence across reload + update/delete
        let zones2 = Zones::load(&dir, &Core::default(), &[], &States::default()).unwrap();
        assert_eq!(zones2.list().as_array().unwrap().len(), 1);
        let persons2 = Persons::load(&dir, &[], &States::default(), &zones2).unwrap();
        assert_eq!(persons2.list()["storage"].as_array().unwrap().len(), 1);

        zones
            .update(&json!({"zone_id": "gym", "radius": 200.0}), &states)
            .unwrap();
        assert_eq!(zones.list()[0]["radius"], json!(200.0));
        zones.delete(&json!({"zone_id": "gym"}), &states).unwrap();
        assert!(states.get("zone.gym").is_none());

        persons
            .update(
                &json!({"person_id": "bob", "name": "Bobby"}),
                &states,
                &zones,
            )
            .unwrap();
        assert_eq!(persons.list()["storage"][0]["name"], json!("Bobby"));
        persons
            .delete(&json!({"person_id": "bob"}), &states, &zones)
            .unwrap();
        assert!(states.get("person.bob").is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
