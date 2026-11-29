//! Zones: `zone.home` (from core config), YAML `zone:`, `.storage/zone`, and `zone/*` WS commands.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::auth::write_store;
use crate::config::Core;
use crate::mqtt::slugify;
use crate::state::{Context, States};

const EARTH_RADIUS_M: f64 = 6_371_000.0;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ZoneItem {
    pub id: String,
    pub name: String,
    pub latitude: f64,
    pub longitude: f64,
    pub radius: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub passive: bool,
}

#[derive(Debug)]
struct Inner {
    home: ZoneItem,
    home_radius_raw: Value,
    yaml: Vec<ZoneItem>,
    storage: Vec<ZoneItem>,
}

pub struct Zones {
    path: PathBuf,
    inner: Mutex<Inner>,
}

/// Haversine distance in metres between two WGS84 coordinates.
pub fn haversine_metres(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let (lat1, lat2) = (lat1.to_radians(), lat2.to_radians());
    let dlat = lat2 - lat1;
    let dlon = (lon2 - lon1).to_radians();
    let a = (dlat / 2.0).sin().powi(2) + lat1.cos() * lat2.cos() * (dlon / 2.0).sin().powi(2);
    2.0 * EARTH_RADIUS_M * a.sqrt().atan2((1.0 - a).sqrt())
}

/// Whether `(lat, lon)` with `gps_accuracy` is inside a zone (`components/zone/__init__.py`).
pub fn in_zone(
    zone_lat: f64,
    zone_lon: f64,
    zone_radius: f64,
    lat: f64,
    lon: f64,
    gps_accuracy: f64,
) -> bool {
    haversine_metres(zone_lat, zone_lon, lat, lon) - gps_accuracy <= zone_radius
}

impl Zones {
    pub fn load(
        config_dir: &Path,
        core: &Core,
        yaml_zones: &[Value],
        states: &States,
    ) -> Result<Self, String> {
        let home = ZoneItem {
            id: "home".into(),
            name: core.location_name.as_str().unwrap_or("Home").to_string(),
            latitude: core.latitude.as_f64().unwrap_or(0.0),
            longitude: core.longitude.as_f64().unwrap_or(0.0),
            radius: core.radius.as_f64().unwrap_or(100.0),
            icon: Some("mdi:home".into()),
            passive: false,
        };
        let mut yaml = Vec::new();
        for raw in yaml_zones {
            let Some(m) = raw.as_object() else {
                continue;
            };
            let Some(name) = m.get("name").and_then(Value::as_str) else {
                return Err("zone: required key 'name' missing".into());
            };
            let Some(latitude) = m.get("latitude").and_then(Value::as_f64) else {
                return Err(format!("zone '{name}': required key 'latitude' missing"));
            };
            let Some(longitude) = m.get("longitude").and_then(Value::as_f64) else {
                return Err(format!("zone '{name}': required key 'longitude' missing"));
            };
            let radius = m.get("radius").and_then(Value::as_f64).unwrap_or(100.0);
            let icon = m.get("icon").and_then(Value::as_str).map(String::from);
            let passive = m.get("passive").and_then(Value::as_bool).unwrap_or(false);
            let id = slugify(name);
            yaml.push(ZoneItem {
                id,
                name: name.into(),
                latitude,
                longitude,
                radius,
                icon,
                passive,
            });
        }

        let path = config_dir.join(".storage/zone");
        let storage = match std::fs::read_to_string(&path) {
            Ok(s) => {
                let v: Value =
                    serde_json::from_str(&s).map_err(|e| format!("{}: {e}", path.display()))?;
                serde_json::from_value::<Vec<ZoneItem>>(v["data"]["items"].clone())
                    .unwrap_or_default()
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };

        let zones = Self {
            path,
            inner: Mutex::new(Inner {
                home,
                home_radius_raw: core.radius.clone(),
                yaml,
                storage,
            }),
        };
        zones.publish_all(states);
        Ok(zones)
    }

    fn publish_all(&self, states: &States) {
        let inner = self.inner.lock().unwrap();
        publish_zone(&inner.home, &inner.home_radius_raw, true, states);
        for z in &inner.yaml {
            publish_zone(z, &json!(z.radius), false, states);
        }
        for z in &inner.storage {
            publish_zone(z, &json!(z.radius), true, states);
        }
    }

    /// `zone/list`: returns only storage zones (matching HA).
    pub fn list(&self) -> Value {
        let inner = self.inner.lock().unwrap();
        json!(inner.storage)
    }

    pub fn create(&self, msg: &Value, states: &States) -> Result<Value, (&'static str, String)> {
        let name = msg["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or((
                "invalid_format",
                "required key not provided @ data['name']".into(),
            ))?;
        let latitude = msg["latitude"].as_f64().ok_or((
            "invalid_format",
            "required key not provided @ data['latitude']".into(),
        ))?;
        let longitude = msg["longitude"].as_f64().ok_or((
            "invalid_format",
            "required key not provided @ data['longitude']".into(),
        ))?;
        let radius = msg["radius"].as_f64().unwrap_or(100.0);
        let icon = msg["icon"].as_str().map(String::from);
        let passive = msg["passive"].as_bool().unwrap_or(false);

        let mut inner = self.inner.lock().unwrap();
        let base = slugify(name);
        let id = unique_id(&base, &inner);
        let item = ZoneItem {
            id,
            name: name.into(),
            latitude,
            longitude,
            radius,
            icon,
            passive,
        };
        inner.storage.push(item.clone());
        self.save_locked(&inner)?;
        publish_zone(&item, &json!(item.radius), true, states);
        Ok(json!(item))
    }

    pub fn update(&self, msg: &Value, states: &States) -> Result<Value, (&'static str, String)> {
        let zone_id = msg["zone_id"].as_str().ok_or((
            "invalid_format",
            "required key not provided @ data['zone_id']".into(),
        ))?;
        let mut inner = self.inner.lock().unwrap();
        let Some(pos) = inner.storage.iter().position(|z| z.id == zone_id) else {
            return Err(("not_found", format!("Zone {zone_id} not found")));
        };
        if let Some(name) = msg["name"].as_str() {
            inner.storage[pos].name = name.into();
        }
        if let Some(lat) = msg["latitude"].as_f64() {
            inner.storage[pos].latitude = lat;
        }
        if let Some(lon) = msg["longitude"].as_f64() {
            inner.storage[pos].longitude = lon;
        }
        if let Some(r) = msg["radius"].as_f64() {
            inner.storage[pos].radius = r;
        }
        if msg.get("icon").is_some() {
            inner.storage[pos].icon = msg["icon"].as_str().map(String::from);
        }
        if let Some(p) = msg["passive"].as_bool() {
            inner.storage[pos].passive = p;
        }
        let item = inner.storage[pos].clone();
        self.save_locked(&inner)?;
        publish_zone(&item, &json!(item.radius), true, states);
        Ok(json!(item))
    }

    pub fn delete(&self, msg: &Value, states: &States) -> Result<Value, (&'static str, String)> {
        let zone_id = msg["zone_id"].as_str().ok_or((
            "invalid_format",
            "required key not provided @ data['zone_id']".into(),
        ))?;
        let mut inner = self.inner.lock().unwrap();
        let Some(pos) = inner.storage.iter().position(|z| z.id == zone_id) else {
            return Err(("not_found", format!("Zone {zone_id} not found")));
        };
        inner.storage.remove(pos);
        self.save_locked(&inner)?;
        states.remove(&format!("zone.{zone_id}"));
        Ok(Value::Null)
    }

    /// Update each zone's `persons` attribute and count state from current `person.*` states.
    pub fn sync_persons(&self, states: &States) {
        let mut persons_by_zone: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        for st in states.all() {
            if !st.entity_id.starts_with("person.") {
                continue;
            }
            if let Some(in_zones) = st.attributes.get("in_zones").and_then(Value::as_array) {
                for z in in_zones {
                    if let Some(zid) = z.as_str() {
                        persons_by_zone
                            .entry(zid.to_string())
                            .or_default()
                            .push(st.entity_id.to_string());
                    }
                }
            }
        }
        for list in persons_by_zone.values_mut() {
            list.sort();
        }

        let inner = self.inner.lock().unwrap();
        let update_one = |z: &ZoneItem, radius_raw: &Value, editable: bool| {
            let entity_id = format!("zone.{}", z.id);
            let persons = persons_by_zone.get(&entity_id).cloned().unwrap_or_default();
            let count = persons.len().to_string();
            let mut attrs = zone_attrs(z, radius_raw, editable);
            attrs.insert("persons".into(), json!(persons));
            states.set(&entity_id, &count, attrs, Context::new(None));
        };
        update_one(&inner.home, &inner.home_radius_raw, true);
        for z in &inner.yaml {
            update_one(z, &json!(z.radius), false);
        }
        for z in &inner.storage {
            update_one(z, &json!(z.radius), true);
        }
    }

    fn save_locked(&self, inner: &Inner) -> Result<(), (&'static str, String)> {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let doc = json!({
            "version": 1,
            "minor_version": 1,
            "key": "zone",
            "data": {"items": inner.storage},
        });
        write_store(&self.path, &doc, false)
            .map_err(|e| ("unknown_error", format!("failed to save zone storage: {e}")))
    }
}

fn unique_id(base: &str, inner: &Inner) -> String {
    let base = if base.is_empty() { "zone" } else { base };
    let taken = |cand: &str| {
        inner.home.id == cand
            || inner.yaml.iter().any(|z| z.id == cand)
            || inner.storage.iter().any(|z| z.id == cand)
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

fn zone_attrs(z: &ZoneItem, radius_raw: &Value, editable: bool) -> Map<String, Value> {
    let mut attrs = Map::new();
    attrs.insert("latitude".into(), json!(z.latitude));
    attrs.insert("longitude".into(), json!(z.longitude));
    attrs.insert("radius".into(), radius_raw.clone());
    attrs.insert("passive".into(), json!(z.passive));
    attrs.insert("persons".into(), json!([]));
    attrs.insert("device_trackers".into(), json!([]));
    attrs.insert("editable".into(), json!(editable));
    if let Some(icon) = &z.icon {
        attrs.insert("icon".into(), json!(icon));
    }
    attrs.insert("friendly_name".into(), json!(z.name));
    attrs
}

fn publish_zone(z: &ZoneItem, radius_raw: &Value, editable: bool, states: &States) {
    let entity_id = format!("zone.{}", z.id);
    let existing_persons = states
        .get(&entity_id)
        .and_then(|s| s.attributes.get("persons").cloned())
        .unwrap_or_else(|| json!([]));
    let count = existing_persons.as_array().map_or(0, Vec::len).to_string();
    let mut attrs = zone_attrs(z, radius_raw, editable);
    attrs.insert("persons".into(), existing_persons);
    states.set(&entity_id, &count, attrs, Context::new(None));
}
