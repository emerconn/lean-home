//! `rest:` sensor/binary_sensor resources and `rest_command:` services.
//! Follows HA 2026.11.2 `components/rest/` and `components/rest_command/`.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::App;
use crate::http_client::{self, HttpRequest};
use crate::mqtt::slugify;
use crate::state::{Context, States};
use crate::template;

/// Parsed `rest_command:` entries from `configuration.yaml`.
#[derive(Debug, Default)]
pub struct RestCommands {
    commands: IndexMap<String, RestCommandConfig>,
}

#[derive(Debug, Clone)]
struct RestCommandConfig {
    url: String,
    method: String,
    headers: Vec<(String, String)>,
    payload: Option<String>,
    content_type: Option<String>,
    basic_auth: Option<(String, String)>,
    verify_ssl: bool,
    timeout: Duration,
}

impl RestCommands {
    pub fn load(cfg: &Map<String, Value>) -> Self {
        let mut commands = IndexMap::new();
        for (name, val) in cfg {
            let Some(obj) = val.as_object() else {
                eprintln!("rest_command.{name}: expected a dictionary");
                continue;
            };
            let Some(url) = obj.get("url").and_then(Value::as_str) else {
                eprintln!("rest_command.{name}: missing required 'url'");
                continue;
            };
            let method = obj
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("GET")
                .to_ascii_uppercase();
            let headers = parse_headers(obj.get("headers"));
            let payload = obj.get("payload").and_then(Value::as_str).map(String::from);
            let content_type = obj
                .get("content_type")
                .and_then(Value::as_str)
                .map(String::from);
            let basic_auth = match (
                obj.get("username").and_then(Value::as_str),
                obj.get("password").and_then(Value::as_str),
            ) {
                (Some(u), Some(p)) => Some((u.to_string(), p.to_string())),
                (Some(u), None) => Some((u.to_string(), String::new())),
                _ => None,
            };
            let verify_ssl = obj
                .get("verify_ssl")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let timeout = parse_duration(obj.get("timeout"), Duration::from_secs(10));
            commands.insert(
                name.clone(),
                RestCommandConfig {
                    url: url.to_string(),
                    method,
                    headers,
                    payload,
                    content_type,
                    basic_auth,
                    verify_ssl,
                    timeout,
                },
            );
        }
        Self { commands }
    }

    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    pub fn describe(&self) -> Value {
        let mut out = Map::new();
        for name in self.commands.keys() {
            out.insert(name.clone(), json!({"fields": {}}));
        }
        Value::Object(out)
    }

    pub async fn call(
        &self,
        states: &Arc<States>,
        service: &str,
        data: &Value,
    ) -> Result<Option<Value>, (&'static str, String)> {
        let Some(cmd) = self.commands.get(service) else {
            return Err((
                "not_found",
                format!("Service rest_command.{service} not found."),
            ));
        };
        let vars = if data.is_object() { data } else { &json!({}) };
        let url = render_str(states, &cmd.url, vars)
            .map_err(|e| ("unknown_error", format!("rest_command.{service} url: {e}")))?;
        let mut headers = Vec::with_capacity(cmd.headers.len() + 1);
        let mut has_ct = false;
        for (k, v) in &cmd.headers {
            if k.eq_ignore_ascii_case("content-type") {
                has_ct = true;
            }
            let rendered = render_str(states, v, vars).map_err(|e| {
                (
                    "unknown_error",
                    format!("rest_command.{service} header {k}: {e}"),
                )
            })?;
            headers.push((k.clone(), rendered));
        }
        if !has_ct && let Some(ct) = &cmd.content_type {
            headers.push(("Content-Type".to_string(), ct.clone()));
        }
        let body = match &cmd.payload {
            Some(p) => Some(render_str(states, p, vars).map_err(|e| {
                (
                    "unknown_error",
                    format!("rest_command.{service} payload: {e}"),
                )
            })?),
            None => None,
        };

        let resp = http_client::send(HttpRequest {
            method: cmd.method.clone(),
            url,
            headers,
            body,
            basic_auth: cmd.basic_auth.clone(),
            verify_ssl: cmd.verify_ssl,
            timeout: cmd.timeout,
        })
        .await
        .map_err(|e| ("unknown_error", format!("rest_command.{service}: {e}")))?;

        let is_json = resp.headers.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("content-type")
                && v.as_str()
                    .is_some_and(|s| s.to_ascii_lowercase().contains("json"))
        });
        let content = if is_json {
            serde_json::from_str::<Value>(&resp.body)
                .unwrap_or_else(|_| Value::String(resp.body.clone()))
        } else {
            Value::String(resp.body)
        };
        Ok(Some(json!({
            "content": content,
            "status": resp.status,
            "headers": resp.headers,
        })))
    }
}

/// Parsed `rest:` resources from `configuration.yaml`.
#[derive(Debug, Default)]
pub struct RestResources {
    resources: Vec<RestResource>,
}

#[derive(Debug, Clone)]
pub struct RestResource {
    resource: String,
    is_resource_template: bool,
    method: String,
    headers: Vec<(String, String)>,
    payload: Option<String>,
    basic_auth: Option<(String, String)>,
    verify_ssl: bool,
    timeout: Duration,
    scan_interval: Duration,
    entities: Vec<RestEntity>,
}

#[derive(Debug, Clone)]
struct RestEntity {
    entity_id: String,
    is_binary: bool,
    name: String,
    value_template: Option<String>,
    availability: Option<String>,
    json_attributes: Vec<String>,
    json_attributes_path: Option<String>,
    payload_on: Option<String>,
    payload_off: Option<String>,
    unit_of_measurement: Option<Value>,
    device_class: Option<Value>,
    state_class: Option<Value>,
    icon: Option<Value>,
}

impl RestResources {
    pub fn load(entries: &[Value]) -> Self {
        let mut resources = Vec::new();
        let mut seen_ids = HashSet::new();
        for entry in entries {
            let Some(obj) = entry.as_object() else {
                continue;
            };
            let (resource, is_resource_template) =
                if let Some(r) = obj.get("resource_template").and_then(Value::as_str) {
                    (r.to_string(), true)
                } else if let Some(r) = obj.get("resource").and_then(Value::as_str) {
                    (r.to_string(), false)
                } else {
                    eprintln!("rest: resource entry missing 'resource' or 'resource_template'");
                    continue;
                };
            let method = obj
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("GET")
                .to_ascii_uppercase();
            let headers = parse_headers(obj.get("headers"));
            let payload = obj
                .get("payload_template")
                .or_else(|| obj.get("payload"))
                .and_then(Value::as_str)
                .map(String::from);
            let basic_auth = match (
                obj.get("username").and_then(Value::as_str),
                obj.get("password").and_then(Value::as_str),
            ) {
                (Some(u), Some(p)) => Some((u.to_string(), p.to_string())),
                (Some(u), None) => Some((u.to_string(), String::new())),
                _ => None,
            };
            let verify_ssl = obj
                .get("verify_ssl")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let timeout = parse_duration(obj.get("timeout"), Duration::from_secs(10));
            let scan_interval = parse_duration(obj.get("scan_interval"), Duration::from_secs(60));

            let mut entities = Vec::new();
            for (key, is_binary) in [("sensor", false), ("binary_sensor", true)] {
                let items = match obj.get(key) {
                    Some(Value::Array(a)) => a.as_slice(),
                    Some(v @ Value::Object(_)) => std::slice::from_ref(v),
                    _ => &[],
                };
                for item in items {
                    if let Some(ent) = parse_rest_entity(item, is_binary, &mut seen_ids) {
                        entities.push(ent);
                    }
                }
            }
            if !entities.is_empty() {
                resources.push(RestResource {
                    resource,
                    is_resource_template,
                    method,
                    headers,
                    payload,
                    basic_auth,
                    verify_ssl,
                    timeout,
                    scan_interval,
                    entities,
                });
            }
        }
        Self { resources }
    }

    pub fn is_empty(&self) -> bool {
        self.resources.is_empty()
    }
}

fn parse_rest_entity(
    val: &Value,
    is_binary: bool,
    seen_ids: &mut HashSet<String>,
) -> Option<RestEntity> {
    let obj = val.as_object()?;
    let domain = if is_binary { "binary_sensor" } else { "sensor" };
    let default_name = if is_binary {
        "REST Binary Sensor"
    } else {
        "REST Sensor"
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
    let json_attributes_path = obj
        .get("json_attributes_path")
        .and_then(Value::as_str)
        .map(String::from);
    let payload_on = obj
        .get("payload_on")
        .and_then(Value::as_str)
        .map(String::from);
    let payload_off = obj
        .get("payload_off")
        .and_then(Value::as_str)
        .map(String::from);
    Some(RestEntity {
        entity_id,
        is_binary,
        name,
        value_template,
        availability,
        json_attributes,
        json_attributes_path,
        payload_on,
        payload_off,
        unit_of_measurement: obj.get("unit_of_measurement").cloned(),
        device_class: obj.get("device_class").cloned(),
        state_class: obj.get("state_class").cloned(),
        icon: obj.get("icon").cloned(),
    })
}

/// Perform initial poll for all `rest:` resources and spawn periodic polling tasks.
pub async fn start(app: &Arc<App>) {
    refresh_all(app).await;
    for (idx, res) in app.rest_resources.resources.iter().enumerate() {
        let app = app.clone();
        let interval = res.scan_interval;
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.tick().await; // skip immediate tick (already polled above)
            loop {
                ticker.tick().await;
                poll_resource(&app, &app.rest_resources.resources[idx]).await;
            }
        });
    }
}

/// Poll all `rest:` resources once.
pub async fn refresh_all(app: &Arc<App>) {
    for res in &app.rest_resources.resources {
        poll_resource(app, res).await;
    }
}

/// Poll any `rest:` resource that owns at least one of `entity_ids`.
pub async fn refresh_entities(app: &Arc<App>, entity_ids: &[String]) {
    for res in &app.rest_resources.resources {
        if res
            .entities
            .iter()
            .any(|e| entity_ids.iter().any(|id| id == &e.entity_id))
        {
            poll_resource(app, res).await;
        }
    }
}

async fn poll_resource(app: &Arc<App>, res: &RestResource) {
    let empty_vars = json!({});
    let url = if res.is_resource_template {
        match render_str(&app.states, &res.resource, &empty_vars) {
            Ok(u) => u,
            Err(e) => {
                eprintln!("rest resource_template error: {e}");
                mark_failed(&app.states, res);
                return;
            }
        }
    } else {
        res.resource.clone()
    };

    let mut headers = Vec::with_capacity(res.headers.len());
    for (k, v) in &res.headers {
        match render_str(&app.states, v, &empty_vars) {
            Ok(val) => headers.push((k.clone(), val)),
            Err(e) => {
                eprintln!("rest header {k} template error: {e}");
                mark_failed(&app.states, res);
                return;
            }
        }
    }
    let body = match &res.payload {
        Some(p) => match render_str(&app.states, p, &empty_vars) {
            Ok(b) => Some(b),
            Err(e) => {
                eprintln!("rest payload template error: {e}");
                mark_failed(&app.states, res);
                return;
            }
        },
        None => None,
    };

    let resp = match http_client::send(HttpRequest {
        method: res.method.clone(),
        url,
        headers,
        body,
        basic_auth: res.basic_auth.clone(),
        verify_ssl: res.verify_ssl,
        timeout: res.timeout,
    })
    .await
    {
        Ok(r) if r.status < 400 => r,
        Ok(r) => {
            eprintln!("rest {}: HTTP status {}", res.resource, r.status);
            mark_failed(&app.states, res);
            return;
        }
        Err(e) => {
            eprintln!("rest {}: {e}", res.resource);
            mark_failed(&app.states, res);
            return;
        }
    };

    let parsed_json = serde_json::from_str::<Value>(&resp.body).ok();
    for ent in &res.entities {
        let mut vars = json!({
            "value": resp.body,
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
            continue;
        }

        let extracted_attrs = extract_json_attributes(
            parsed_json.as_ref(),
            ent.json_attributes_path.as_deref(),
            &ent.json_attributes,
        );
        let attrs = static_attrs(ent, extracted_attrs.as_ref());

        let raw_val = match &ent.value_template {
            Some(tpl) => match template::render(&app.states, tpl, &vars, false) {
                Ok((s, _)) => Some(s),
                Err(e) => {
                    eprintln!("rest {}: value_template error: {e}", ent.entity_id);
                    None
                }
            },
            None => Some(resp.body.clone()),
        };

        let state = match (ent.is_binary, raw_val) {
            (false, Some(s)) => s,
            (false, None) => "unknown".to_string(),
            (true, Some(s)) => {
                eval_rest_binary(&s, ent.payload_on.as_deref(), ent.payload_off.as_deref())
            }
            (true, None) => "off".to_string(),
        };

        app.states
            .set(&ent.entity_id, &state, attrs, Context::new(None));
    }
}

fn mark_failed(states: &States, res: &RestResource) {
    for ent in &res.entities {
        let attrs = static_attrs(ent, None);
        let state = if ent.is_binary { "off" } else { "unknown" };
        states.set(&ent.entity_id, state, attrs, Context::new(None));
    }
}

fn static_attrs(ent: &RestEntity, json_attrs: Option<&Map<String, Value>>) -> Map<String, Value> {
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

fn eval_rest_binary(val: &str, payload_on: Option<&str>, payload_off: Option<&str>) -> String {
    let trimmed = val.trim();
    if let Some(on) = payload_on {
        if trimmed == on {
            return "on".into();
        }
        if let Some(off) = payload_off
            && trimmed == off
        {
            return "off".into();
        }
        return "off".into();
    }
    if matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "true" | "on" | "yes" | "1"
    ) {
        "on".into()
    } else {
        "off".into()
    }
}

pub(crate) fn extract_json_attributes(
    json: Option<&Value>,
    path: Option<&str>,
    keys: &[String],
) -> Option<Map<String, Value>> {
    if keys.is_empty() {
        return None;
    }
    let root = json?;
    let target = match path {
        Some(p) => resolve_jsonpath(root, p)?,
        None => root,
    };
    let obj = target.as_object()?;
    let mut out = Map::new();
    for k in keys {
        if let Some(v) = obj.get(k) {
            out.insert(k.clone(), v.clone());
        }
    }
    Some(out)
}

/// Minimal JSONPath resolver supporting `$`, `$.a.b`, `$.a[0]`, `$['key']`.
pub(crate) fn resolve_jsonpath<'a>(mut cur: &'a Value, path: &str) -> Option<&'a Value> {
    let mut rest = path.trim();
    if rest.is_empty() || rest == "$" {
        return Some(cur);
    }
    rest = rest.strip_prefix('$').unwrap_or(rest);
    while !rest.is_empty() {
        if let Some(after_dot) = rest.strip_prefix('.') {
            let end = after_dot.find(['.', '[']).unwrap_or(after_dot.len());
            let key = &after_dot[..end];
            cur = cur.get(key)?;
            rest = &after_dot[end..];
        } else {
            let after_bracket = rest.strip_prefix('[')?;
            let close = after_bracket.find(']')?;
            let inner = after_bracket[..close].trim();
            if (inner.starts_with('\'') && inner.ends_with('\''))
                || (inner.starts_with('"') && inner.ends_with('"'))
            {
                let key = &inner[1..inner.len() - 1];
                cur = cur.get(key)?;
            } else {
                let idx: usize = inner.parse().ok()?;
                cur = cur.get(idx)?;
            }
            rest = &after_bracket[close + 1..];
        }
    }
    Some(cur)
}

pub(crate) fn eval_availability(states: &Arc<States>, tpl: &str, vars: &Value) -> bool {
    match template::render(states, tpl, vars, false) {
        Ok((s, _)) => matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "true" | "on" | "yes" | "1"
        ),
        Err(_) => false,
    }
}

pub(crate) fn render_str(states: &Arc<States>, tpl: &str, vars: &Value) -> Result<String, String> {
    if tpl.contains("{{") || tpl.contains("{%") {
        template::render(states, tpl, vars, false).map(|(s, _)| s)
    } else {
        Ok(tpl.to_string())
    }
}

pub(crate) fn unique_entity_id(domain: &str, name: &str, seen: &mut HashSet<String>) -> String {
    let base = format!("{domain}.{}", slugify(name));
    if seen.insert(base.clone()) {
        return base;
    }
    for i in 2.. {
        let candidate = format!("{base}_{i}");
        if seen.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!()
}

pub(crate) fn parse_duration(val: Option<&Value>, default: Duration) -> Duration {
    let Some(v) = val else {
        return default;
    };
    if let Some(n) = v.as_f64() {
        return Duration::from_secs_f64(n.max(0.1));
    }
    if let Some(s) = v.as_str() {
        let parts: Vec<&str> = s.split(':').collect();
        if parts.len() == 3
            && let (Ok(h), Ok(m), Ok(sec)) = (
                parts[0].parse::<f64>(),
                parts[1].parse::<f64>(),
                parts[2].parse::<f64>(),
            )
        {
            return Duration::from_secs_f64((h * 3600.0 + m * 60.0 + sec).max(0.1));
        }
    }
    if let Some(obj) = v.as_object() {
        let secs = obj.get("days").and_then(Value::as_f64).unwrap_or(0.0) * 86400.0
            + obj.get("hours").and_then(Value::as_f64).unwrap_or(0.0) * 3600.0
            + obj.get("minutes").and_then(Value::as_f64).unwrap_or(0.0) * 60.0
            + obj.get("seconds").and_then(Value::as_f64).unwrap_or(0.0);
        if secs > 0.0 {
            return Duration::from_secs_f64(secs);
        }
    }
    default
}

fn parse_headers(val: Option<&Value>) -> Vec<(String, String)> {
    let Some(obj) = val.and_then(Value::as_object) else {
        return vec![];
    };
    obj.iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use axum::Router;
    use axum::extract::State as AxumState;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{get, post};

    use super::*;
    use crate::command_line;
    use crate::services;

    #[tokio::test]
    async fn replay_command_rest_fixture_matches_ha() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../compat/fixtures/command-rest/cases.json"
        ))
        .unwrap();

        #[derive(Clone)]
        struct MockState {
            fail_rest: Arc<AtomicBool>,
            received: Arc<Mutex<Vec<Value>>>,
        }

        let mock = MockState {
            fail_rest: Arc::new(AtomicBool::new(false)),
            received: Arc::new(Mutex::new(Vec::new())),
        };

        let app_router = Router::new()
            .route(
                "/api/status",
                get(|AxumState(st): AxumState<MockState>| async move {
                    if st.fail_rest.load(Ordering::SeqCst) {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "Internal Error").into_response();
                    }
                    axum::Json(json!({
                        "status": "ok",
                        "metrics": {"temp": 23.4, "humidity": 48},
                        "active": true,
                    }))
                    .into_response()
                }),
            )
            .route(
                "/api/action",
                post(
                    |AxumState(st): AxumState<MockState>, headers: HeaderMap, body: String| async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .map(String::from);
                        let content_type = headers
                            .get("content-type")
                            .and_then(|v| v.to_str().ok())
                            .map(String::from);
                        st.received.lock().unwrap().push(json!({
                            "method": "POST",
                            "path": "/api/action",
                            "auth": auth,
                            "content_type": content_type,
                            "body": body,
                        }));
                        (
                            StatusCode::ACCEPTED,
                            axum::Json(json!({"accepted": true, "echo": body})),
                        )
                    },
                ),
            )
            .with_state(mock.clone());

        use axum::response::IntoResponse;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(listener, app_router).await.unwrap();
        });

        let dir = crate::e2e_tests::fixture_dir();
        let cfg_yaml = format!(
            r#"homeassistant:
command_line:
  - sensor:
      name: CPU Temp Mock
      command: 'echo "{{\"temp\": 42.5, \"unit\": \"C\"}}"'
      value_template: "{{{{ value_json.temp }}}}"
      json_attributes:
        - unit
      unit_of_measurement: "°C"
      scan_interval: 60
  - sensor:
      name: Failing Command
      command: "exit 1"
      scan_interval: 60
  - binary_sensor:
      name: Service Up
      command: "echo UP"
      payload_on: "UP"
      payload_off: "DOWN"
      scan_interval: 60
rest:
  - resource: http://127.0.0.1:{mock_port}/api/status
    scan_interval: 60
    sensor:
      - name: REST Temp
        value_template: "{{{{ value_json.metrics.temp }}}}"
        json_attributes_path: "$.metrics"
        json_attributes:
          - humidity
        unit_of_measurement: "°C"
    binary_sensor:
      - name: REST Active
        value_template: "{{{{ value_json.active }}}}"
rest_command:
  send_alert:
    url: http://127.0.0.1:{mock_port}/api/action
    method: POST
    headers:
      Authorization: "Bearer test-secret"
    content_type: "application/json"
    payload: '{{"level": "{{{{ level }}}}", "msg": "{{{{ msg }}}}"}}'
"#
        );
        std::fs::write(dir.join("config/configuration.yaml"), cfg_yaml).unwrap();

        let app = Arc::new(App::load(&dir.join("config"), &dir.join("frontend"), false).unwrap());
        command_line::refresh_all(&app).await;
        refresh_all(&app).await;

        let comps = app.components();
        for expected in ["command_line", "rest", "rest_command", "binary_sensor"] {
            assert!(comps.contains(&expected), "missing component {expected}");
        }
        let desc = services::describe(&app);
        assert!(desc["rest_command"]["send_alert"].is_object());
        assert!(desc["homeassistant"]["update_entity"].is_object());

        for (eid, expected) in fixture["initial_states"].as_object().unwrap() {
            let actual = app
                .states
                .get(eid)
                .unwrap_or_else(|| panic!("missing state for {eid}"));
            assert_eq!(actual.state, expected["state"], "state mismatch for {eid}");
            assert_eq!(
                Value::Object(actual.attributes.clone()),
                expected["attributes"],
                "attributes mismatch for {eid}"
            );
        }

        let outcome = services::dispatch(
            &app,
            "rest_command",
            "send_alert",
            json!({"level": "warn", "msg": "high temp"}),
            Value::Null,
            Context::new(None),
            vec![],
        )
        .await
        .unwrap();
        let resp = outcome.response.expect("rest_command response");
        assert_eq!(resp["status"], fixture["rest_command_response"]["status"]);
        assert_eq!(resp["content"], fixture["rest_command_response"]["content"]);
        assert!(resp["headers"]["content-type"].is_string());
        assert_eq!(
            *mock.received.lock().unwrap(),
            *fixture["mock_server_received"].as_array().unwrap()
        );

        mock.fail_rest.store(true, Ordering::SeqCst);
        services::dispatch(
            &app,
            "homeassistant",
            "update_entity",
            json!({"entity_id": ["sensor.rest_temp", "binary_sensor.rest_active"]}),
            Value::Null,
            Context::new(None),
            vec![],
        )
        .await
        .unwrap();

        for (eid, expected) in fixture["after_rest_500"].as_object().unwrap() {
            let actual = app.states.get(eid).unwrap();
            assert_eq!(
                actual.state, expected["state"],
                "after_rest_500 state mismatch for {eid}"
            );
            assert_eq!(
                Value::Object(actual.attributes.clone()),
                expected["attributes"],
                "after_rest_500 attributes mismatch for {eid}"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn rest_post_basic_auth_and_jsonpath() {
        let app_router = Router::new().route(
            "/data",
            post(|headers: HeaderMap, body: String| async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth != "Basic dXNlcjpwYXNz" {
                    return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
                }
                axum::Json(json!({
                    "echo": body,
                    "items": [{"val": 10}, {"val": 99, "extra": "ok"}]
                }))
                .into_response()
            }),
        );
        use axum::response::IntoResponse;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(listener, app_router).await.unwrap();
        });

        let dir = crate::e2e_tests::fixture_dir();
        std::fs::write(
            dir.join("config/configuration.yaml"),
            format!(
                r#"rest:
  - resource_template: "http://127.0.0.1:{port}/data"
    method: POST
    authentication: basic
    username: user
    password: pass
    payload: "ping"
    sensor:
      - name: Auth Sensor
        value_template: "{{{{ value_json.items[1].val }}}}"
        json_attributes_path: "$.items[1]"
        json_attributes:
          - extra
"#
            ),
        )
        .unwrap();

        let app = Arc::new(App::load(&dir.join("config"), &dir.join("frontend"), false).unwrap());
        refresh_all(&app).await;
        let st = app.states.get("sensor.auth_sensor").unwrap();
        assert_eq!(st.state, "99");
        assert_eq!(st.attributes["extra"], "ok");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
