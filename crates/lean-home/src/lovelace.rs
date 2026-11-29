//! Lovelace storage dashboards and resources: `.storage/lovelace`, `.storage/lovelace.<id>`,
//! `.storage/lovelace_dashboards`, and `.storage/lovelace_resources`.
//! Follows `homeassistant/components/lovelace/{dashboard,resources,websocket}.py`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::auth::{random_hex, write_store};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Dashboard {
    pub id: String,
    pub url_path: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default = "default_true")]
    pub show_in_sidebar: bool,
    #[serde(default)]
    pub require_admin: bool,
    #[serde(default = "default_storage_mode")]
    pub mode: String,
}

fn default_true() -> bool {
    true
}

fn default_storage_mode() -> String {
    "storage".to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Resource {
    pub id: String,
    pub url: String,
    #[serde(rename = "type")]
    pub res_type: String,
}

struct Inner {
    dashboards: Vec<Dashboard>,
    resources: Vec<Resource>,
    /// Cached dashboard configs keyed by storage key (`"lovelace"` or `"lovelace.<id>"`).
    configs: HashMap<String, Value>,
}

pub struct Lovelace {
    storage_dir: PathBuf,
    inner: Mutex<Inner>,
}

impl Lovelace {
    pub fn load(config_dir: &Path) -> Self {
        let storage_dir = config_dir.join(".storage");
        let dashboards = load_items::<Dashboard>(&storage_dir.join("lovelace_dashboards"));
        let resources = load_items::<Resource>(&storage_dir.join("lovelace_resources"));
        let mut configs = HashMap::new();
        if let Some(cfg) = load_config_file(&storage_dir.join("lovelace")) {
            configs.insert("lovelace".to_string(), cfg);
        }
        for d in &dashboards {
            let key = format!("lovelace.{}", d.id);
            if let Some(cfg) = load_config_file(&storage_dir.join(&key)) {
                configs.insert(key, cfg);
            }
        }
        Self {
            storage_dir,
            inner: Mutex::new(Inner {
                dashboards,
                resources,
                configs,
            }),
        }
    }

    pub fn dashboards(&self) -> Vec<Dashboard> {
        self.inner.lock().unwrap().dashboards.clone()
    }

    pub fn resources(&self) -> Vec<Resource> {
        self.inner.lock().unwrap().resources.clone()
    }

    /// Resolve a `url_path` (`None` = default dashboard) to its storage key.
    fn storage_key(dashboards: &[Dashboard], url_path: Option<&str>) -> Option<String> {
        match url_path {
            None => Some("lovelace".to_string()),
            Some(u) => dashboards
                .iter()
                .find(|d| d.url_path == u)
                .map(|d| format!("lovelace.{}", d.id)),
        }
    }

    pub fn get_config(&self, url_path: Option<&str>) -> Option<Value> {
        let inner = self.inner.lock().unwrap();
        let key = Self::storage_key(&inner.dashboards, url_path)?;
        inner.configs.get(&key).cloned()
    }

    pub fn save_config(
        &self,
        url_path: Option<&str>,
        config: Value,
    ) -> Result<(), (String, String)> {
        let mut inner = self.inner.lock().unwrap();
        let Some(key) = Self::storage_key(&inner.dashboards, url_path) else {
            return Err((
                "config_not_found".to_string(),
                "No config found.".to_string(),
            ));
        };
        let store = json!({
            "version": 1,
            "minor_version": 1,
            "key": key,
            "data": { "config": config },
        });
        ensure_storage_dir(&self.storage_dir)?;
        write_store(&self.storage_dir.join(&key), &store, false)
            .map_err(|e| ("unknown_error".to_string(), e.to_string()))?;
        inner.configs.insert(key, config);
        Ok(())
    }

    pub fn delete_config(&self, url_path: Option<&str>) -> Result<(), (String, String)> {
        let mut inner = self.inner.lock().unwrap();
        let Some(key) = Self::storage_key(&inner.dashboards, url_path) else {
            return Err((
                "config_not_found".to_string(),
                "No config found.".to_string(),
            ));
        };
        inner.configs.remove(&key);
        let path = self.storage_dir.join(&key);
        if path.exists() {
            std::fs::remove_file(path).map_err(|e| ("unknown_error".to_string(), e.to_string()))?;
        }
        Ok(())
    }

    pub fn create_dashboard(
        &self,
        url_path: String,
        title: String,
        icon: Option<String>,
        show_in_sidebar: Option<bool>,
        require_admin: Option<bool>,
    ) -> Result<Dashboard, (String, String)> {
        let mut inner = self.inner.lock().unwrap();
        if inner.dashboards.iter().any(|d| d.url_path == url_path) {
            return Err((
                "invalid_format".to_string(),
                "url_path already exists".to_string(),
            ));
        }
        let base_id = slugify(&url_path);
        let mut id = base_id.clone();
        let mut n = 2usize;
        while inner.dashboards.iter().any(|d| d.id == id) {
            id = format!("{base_id}_{n}");
            n += 1;
        }
        let dash = Dashboard {
            id,
            url_path,
            title,
            icon,
            show_in_sidebar: show_in_sidebar.unwrap_or(true),
            require_admin: require_admin.unwrap_or(false),
            mode: "storage".to_string(),
        };
        inner.dashboards.push(dash.clone());
        save_items(&self.storage_dir, "lovelace_dashboards", &inner.dashboards)?;
        Ok(dash)
    }

    pub fn update_dashboard(
        &self,
        dashboard_id: &str,
        url_path: Option<String>,
        title: Option<String>,
        icon: Option<Option<String>>,
        show_in_sidebar: Option<bool>,
        require_admin: Option<bool>,
    ) -> Result<Dashboard, (String, String)> {
        let mut inner = self.inner.lock().unwrap();
        if let Some(ref u) = url_path
            && inner
                .dashboards
                .iter()
                .any(|d| d.id != dashboard_id && d.url_path == *u)
        {
            return Err((
                "invalid_format".to_string(),
                "url_path already exists".to_string(),
            ));
        }
        let Some(idx) = inner.dashboards.iter().position(|d| d.id == dashboard_id) else {
            return Err((
                "not_found".to_string(),
                format!("Unable to find dashboard {dashboard_id}"),
            ));
        };
        let d = &mut inner.dashboards[idx];
        if let Some(u) = url_path {
            d.url_path = u;
        }
        if let Some(t) = title {
            d.title = t;
        }
        if let Some(i) = icon {
            d.icon = i;
        }
        if let Some(s) = show_in_sidebar {
            d.show_in_sidebar = s;
        }
        if let Some(r) = require_admin {
            d.require_admin = r;
        }
        let updated = d.clone();
        save_items(&self.storage_dir, "lovelace_dashboards", &inner.dashboards)?;
        Ok(updated)
    }

    pub fn delete_dashboard(&self, dashboard_id: &str) -> Result<(), (String, String)> {
        let mut inner = self.inner.lock().unwrap();
        let Some(idx) = inner.dashboards.iter().position(|d| d.id == dashboard_id) else {
            return Err((
                "not_found".to_string(),
                format!("Unable to find dashboard {dashboard_id}"),
            ));
        };
        inner.dashboards.remove(idx);
        let key = format!("lovelace.{dashboard_id}");
        inner.configs.remove(&key);
        let cfg_path = self.storage_dir.join(&key);
        if cfg_path.exists() {
            let _ = std::fs::remove_file(cfg_path);
        }
        save_items(&self.storage_dir, "lovelace_dashboards", &inner.dashboards)?;
        Ok(())
    }

    pub fn create_resource(
        &self,
        res_type: String,
        url: String,
    ) -> Result<Resource, (String, String)> {
        let mut inner = self.inner.lock().unwrap();
        let res = Resource {
            id: random_hex(16),
            url,
            res_type,
        };
        inner.resources.push(res.clone());
        save_items(&self.storage_dir, "lovelace_resources", &inner.resources)?;
        Ok(res)
    }

    pub fn update_resource(
        &self,
        resource_id: &str,
        res_type: Option<String>,
        url: Option<String>,
    ) -> Result<Resource, (String, String)> {
        let mut inner = self.inner.lock().unwrap();
        let Some(idx) = inner.resources.iter().position(|r| r.id == resource_id) else {
            return Err((
                "not_found".to_string(),
                format!("Unable to find resource {resource_id}"),
            ));
        };
        let r = &mut inner.resources[idx];
        if let Some(t) = res_type {
            r.res_type = t;
        }
        if let Some(u) = url {
            r.url = u;
        }
        let updated = r.clone();
        save_items(&self.storage_dir, "lovelace_resources", &inner.resources)?;
        Ok(updated)
    }

    pub fn delete_resource(&self, resource_id: &str) -> Result<(), (String, String)> {
        let mut inner = self.inner.lock().unwrap();
        let Some(idx) = inner.resources.iter().position(|r| r.id == resource_id) else {
            return Err((
                "not_found".to_string(),
                format!("Unable to find resource {resource_id}"),
            ));
        };
        inner.resources.remove(idx);
        save_items(&self.storage_dir, "lovelace_resources", &inner.resources)?;
        Ok(())
    }
}

fn ensure_storage_dir(storage_dir: &Path) -> Result<(), (String, String)> {
    std::fs::create_dir_all(storage_dir).map_err(|e| ("unknown_error".to_string(), e.to_string()))
}

fn load_items<T: for<'de> Deserialize<'de>>(path: &Path) -> Vec<T> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    serde_json::from_value(v["data"]["items"].clone()).unwrap_or_default()
}

fn load_config_file(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let cfg = &v["data"]["config"];
    (!cfg.is_null()).then(|| cfg.clone())
}

fn save_items<T: Serialize>(
    storage_dir: &Path,
    key: &str,
    items: &[T],
) -> Result<(), (String, String)> {
    ensure_storage_dir(storage_dir)?;
    let store = json!({
        "version": 1,
        "minor_version": 1,
        "key": key,
        "data": { "items": items },
    });
    write_store(&storage_dir.join(key), &store, false)
        .map_err(|e| ("unknown_error".to_string(), e.to_string()))
}

/// HA's `slugify` for dashboard `url_path` -> `id`: lowercase ASCII, non-alphanumeric runs to `_`.
fn slugify(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_underscore = true;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_underscore = false;
        } else if !prev_underscore {
            out.push('_');
            prev_underscore = true;
        }
    }
    if out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() {
        "dashboard".to_string()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_files_load_and_persist_like_ha() {
        let dir = std::env::temp_dir().join(format!("lean-home-lovelace-{}", random_hex(8)));
        let storage = dir.join(".storage");
        std::fs::create_dir_all(&storage).unwrap();

        let fixture: Value = serde_json::from_str(include_str!(
            "../../../compat/fixtures/step3/lovelace-local.json"
        ))
        .unwrap();
        std::fs::write(
            storage.join("lovelace"),
            fixture["storage_files"]["lovelace"].to_string(),
        )
        .unwrap();
        std::fs::write(
            storage.join("lovelace.custom_panel"),
            fixture["storage_files"]["lovelace.custom_panel"].to_string(),
        )
        .unwrap();
        std::fs::write(
            storage.join("lovelace_dashboards"),
            json!({
                "version": 1,
                "minor_version": 1,
                "key": "lovelace_dashboards",
                "data": {
                    "items": [{
                        "id": "custom_panel",
                        "url_path": "custom-panel",
                        "title": "Custom Panel",
                        "icon": "mdi:view-dashboard",
                        "show_in_sidebar": true,
                        "require_admin": false,
                        "mode": "storage"
                    }]
                }
            })
            .to_string(),
        )
        .unwrap();

        let ll = Lovelace::load(&dir);
        assert_eq!(
            ll.get_config(None),
            Some(fixture["storage_files"]["lovelace"]["data"]["config"].clone())
        );
        assert_eq!(
            ll.get_config(Some("custom-panel")),
            Some(fixture["storage_files"]["lovelace.custom_panel"]["data"]["config"].clone())
        );
        assert_eq!(ll.get_config(Some("nonexistent")), None);

        // Create a resource and reload from disk to verify persistence.
        let r = ll
            .create_resource("module".into(), "/local/sub/card.js".into())
            .unwrap();
        assert_eq!(r.id.len(), 32);
        let ll2 = Lovelace::load(&dir);
        assert_eq!(ll2.resources(), vec![r]);

        std::fs::remove_dir_all(dir).ok();
    }
}
