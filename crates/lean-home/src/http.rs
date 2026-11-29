//! HTTP routes: the frontend's static files and index page, the `/auth/*` endpoints, and the
//! config editors' `/api/config/*`.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{
    ConnectInfo, Extension, FromRequest, Multipart, Path as UrlPath, Request, State,
};
use axum::http::{HeaderMap, HeaderName, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use tower_http::services::{ServeDir, ServeFile};

use crate::App;
use crate::auth::{self, PROVIDER, Step};

static X_FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");
static X_FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");
static X_FORWARDED_HOST: HeaderName = HeaderName::from_static("x-forwarded-host");

/// An IPv4 or IPv6 address or CIDR network, as used in `.storage/http`'s `trusted_proxies`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpNet {
    V4 { net: u32, mask: u32 },
    V6 { net: u128, mask: u128 },
}

impl IpNet {
    pub fn parse(s: &str) -> Result<Self, String> {
        let (addr_str, prefix) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (s, None),
        };
        let ip: IpAddr = addr_str
            .parse()
            .map_err(|_| format!("invalid IP or CIDR: {s:?}"))?;
        match ip.to_canonical() {
            IpAddr::V4(v4) => {
                let len: u32 = match prefix {
                    Some(p) => p
                        .parse()
                        .map_err(|_| format!("invalid CIDR prefix: {s:?}"))?,
                    None => 32,
                };
                if len > 32 {
                    return Err(format!("invalid IPv4 CIDR prefix: {s:?}"));
                }
                let mask = if len == 0 { 0 } else { !0u32 << (32 - len) };
                Ok(Self::V4 {
                    net: u32::from(v4) & mask,
                    mask,
                })
            }
            IpAddr::V6(v6) => {
                let len: u32 = match prefix {
                    Some(p) => p
                        .parse()
                        .map_err(|_| format!("invalid CIDR prefix: {s:?}"))?,
                    None => 128,
                };
                if len > 128 {
                    return Err(format!("invalid IPv6 CIDR prefix: {s:?}"));
                }
                let mask = if len == 0 { 0 } else { !0u128 << (128 - len) };
                Ok(Self::V6 {
                    net: u128::from(v6) & mask,
                    mask,
                })
            }
        }
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self, ip.to_canonical()) {
            (Self::V4 { net, mask }, IpAddr::V4(v4)) => (u32::from(v4) & *mask) == *net,
            (Self::V6 { net, mask }, IpAddr::V6(v6)) => (u128::from(v6) & *mask) == *net,
            _ => false,
        }
    }
}

/// HTTP reverse-proxy settings loaded from `.storage/http` (`HTTPConfigStore` v3.1).
#[derive(Clone, Debug, Default)]
pub struct HttpConfig {
    pub use_x_forwarded_for: bool,
    pub trusted_proxies: Vec<IpNet>,
}

impl HttpConfig {
    pub fn load(config_dir: &Path) -> Result<Self, String> {
        let path = config_dir.join(".storage/http");
        let raw = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let v: Value =
            serde_json::from_str(&raw).map_err(|e| format!("{}: {e}", path.display()))?;
        let data = &v["data"];
        let active = data.get("stable").filter(|s| s.is_object()).unwrap_or(data);
        let use_x_forwarded_for = active
            .get("use_x_forwarded_for")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut trusted_proxies = Vec::new();
        if let Some(arr) = active.get("trusted_proxies").and_then(Value::as_array) {
            for item in arr {
                let s = item.as_str().ok_or_else(|| {
                    format!("{}: trusted_proxies entry must be a string", path.display())
                })?;
                trusted_proxies
                    .push(IpNet::parse(s).map_err(|e| format!("{}: {e}", path.display()))?);
            }
        }
        Ok(Self {
            use_x_forwarded_for,
            trusted_proxies,
        })
    }

    fn is_trusted(&self, ip: IpAddr) -> bool {
        self.trusted_proxies.iter().any(|net| net.contains(ip))
    }
}

/// Resolved client IP attached to each request by `forwarded_middleware`.
#[derive(Clone, Copy, Debug)]
pub struct ClientIp(pub IpAddr);

#[derive(Clone, Debug, PartialEq, Eq)]
struct ForwardedInfo {
    remote: IpAddr,
    scheme: Option<String>,
    host: Option<String>,
}

fn split_header_items<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Result<Vec<&'a str>, ()> {
    let mut items = Vec::new();
    for val in headers.get_all(name) {
        let s = val.to_str().map_err(|_| ())?;
        for part in s.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                return Err(());
            }
            items.push(trimmed);
        }
    }
    Ok(items)
}

/// Matches HA's `forwarded_middleware` (`homeassistant/components/http/forwarded.py`).
fn resolve_forwarded(
    cfg: &HttpConfig,
    peer_ip: IpAddr,
    headers: &HeaderMap,
) -> Result<ForwardedInfo, ()> {
    let peer_ip = peer_ip.to_canonical();
    let has_forwarded = headers.contains_key(&X_FORWARDED_FOR)
        || headers.contains_key(&X_FORWARDED_PROTO)
        || headers.contains_key(&X_FORWARDED_HOST);

    if !has_forwarded {
        return Ok(ForwardedInfo {
            remote: peer_ip,
            scheme: None,
            host: None,
        });
    }
    if !cfg.use_x_forwarded_for || !cfg.is_trusted(peer_ip) {
        return Err(());
    }

    let xff_items = split_header_items(headers, &X_FORWARDED_FOR)?;
    let mut xff_ips = Vec::with_capacity(xff_items.len());
    for item in xff_items {
        let ip: IpAddr = item.parse().map_err(|_| ())?;
        xff_ips.push(ip.to_canonical());
    }

    let (remote, chosen_idx) = if xff_ips.is_empty() {
        (peer_ip, None)
    } else {
        let idx = xff_ips
            .iter()
            .enumerate()
            .rev()
            .find(|(_, ip)| !cfg.is_trusted(**ip))
            .map(|(i, _)| i)
            .unwrap_or(0);
        (xff_ips[idx], Some(idx))
    };

    let proto_items = split_header_items(headers, &X_FORWARDED_PROTO)?;
    let scheme = if proto_items.is_empty() {
        None
    } else if proto_items.len() == 1 {
        Some(proto_items[0].to_string())
    } else {
        let idx = chosen_idx.ok_or(())?;
        if proto_items.len() != xff_ips.len() {
            return Err(());
        }
        Some(proto_items[idx].to_string())
    };

    let host_items = split_header_items(headers, &X_FORWARDED_HOST)?;
    let host = host_items.last().map(|s| (*s).to_string());

    Ok(ForwardedInfo {
        remote,
        scheme,
        host,
    })
}

async fn forwarded_middleware(
    State(app): State<Arc<App>>,
    mut req: Request,
    next: Next,
) -> Response {
    let peer_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip().to_canonical())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    match resolve_forwarded(&app.http, peer_ip, req.headers()) {
        Ok(info) => {
            req.extensions_mut().insert(ClientIp(info.remote));
            next.run(req).await
        }
        Err(()) => (StatusCode::BAD_REQUEST, "400: Bad Request").into_response(),
    }
}

pub fn router(app: Arc<App>, frontend: &Path) -> Router {
    let mut r = Router::new()
        .route("/api/websocket", get(crate::ws::upgrade))
        .route("/auth/providers", get(providers))
        .route(
            "/auth/login_flow",
            post(flow_start).get(|| async { StatusCode::METHOD_NOT_ALLOWED }),
        )
        .route(
            "/auth/login_flow/{flow_id}",
            post(flow_step).delete(flow_abort).get(flow_get),
        )
        .route(
            "/api/config/automation/config/{id}",
            get(automation_config)
                .post(automation_config)
                .delete(automation_config),
        )
        .route(
            "/api/config/script/config/{key}",
            get(script_config).post(script_config).delete(script_config),
        )
        .route("/auth/token", post(token))
        .route("/auth/revoke", post(revoke))
        .route("/manifest.json", get(manifest))
        .route(
            "/.well-known/oauth-authorization-server",
            get(oauth_metadata),
        )
        .route_service(
            "/auth/authorize",
            ServeFile::new(frontend.join("authorize.html")),
        )
        .fallback(get(index));
    for f in [
        "service_worker.js",
        "sw-modern.js",
        "sw-modern.js.map",
        "sw-legacy.js",
        "sw-legacy.js.map",
        "robots.txt",
    ] {
        r = r.route_service(&format!("/{f}"), ServeFile::new(frontend.join(f)));
    }
    for d in ["static", "frontend_latest", "frontend_es5"] {
        let dir = ServeDir::new(frontend.join(d))
            .precompressed_br()
            .precompressed_gzip();
        r = r.nest_service(&format!("/{d}"), dir);
    }
    let local_dir = ServeDir::new(app.config_dir.join("www"));
    r = r.nest_service(
        "/local",
        axum::routing::get_service(local_dir).layer(axum::middleware::map_response(
            |mut resp: Response| async move {
                if resp.status().is_success() || resp.status() == StatusCode::NOT_MODIFIED {
                    resp.headers_mut().insert(
                        header::CACHE_CONTROL,
                        header::HeaderValue::from_static("public, max-age=2678400"),
                    );
                }
                resp
            },
        )),
    );
    r.layer(middleware::from_fn_with_state(
        app.clone(),
        forwarded_middleware,
    ))
    .with_state(app)
}

async fn automation_config(
    s: State<Arc<App>>,
    m: axum::http::Method,
    h: axum::http::HeaderMap,
    p: UrlPath<String>,
    body: Bytes,
) -> Response {
    editor_config(s, m, h, p, crate::editor::Kind::Automation, body).await
}

async fn script_config(
    s: State<Arc<App>>,
    m: axum::http::Method,
    h: axum::http::HeaderMap,
    p: UrlPath<String>,
    body: Bytes,
) -> Response {
    editor_config(s, m, h, p, crate::editor::Kind::Script, body).await
}

/// The automation and script editors' `/api/config/{automation,script}/config/<key>`: `GET`,
/// `POST` (save) and `DELETE` (`editor.rs`). Admins only, as HA's views.
async fn editor_config(
    State(app): State<Arc<App>>,
    method: axum::http::Method,
    headers: axum::http::HeaderMap,
    UrlPath(key): UrlPath<String>,
    kind: crate::editor::Kind,
    body: Bytes,
) -> Response {
    let admin = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .and_then(|t| app.auth.validate(t))
        .is_some_and(|u| u.is_admin);
    if !admin {
        return message(StatusCode::UNAUTHORIZED, "Unauthorized");
    }
    let (status, v) = match method {
        axum::http::Method::POST => crate::editor::save(&app, kind, &key, &body).await,
        axum::http::Method::DELETE => crate::editor::delete(&app, kind, &key).await,
        _ => crate::editor::get(&app, kind, &key).await,
    };
    (status, Json(v)).into_response()
}

/// HA renders `index.html` as a Jinja template (frontend IndexView).
pub fn render_index(frontend: &Path) -> Result<String, String> {
    let tpl = std::fs::read_to_string(frontend.join("index.html"))
        .map_err(|e| format!("frontend index.html: {e}"))?;
    let ctx = minijinja::context! {
        theme_color => THEME_COLOR,
        extra_modules => Vec::<String>::new(),
        extra_js_es5 => Vec::<String>::new(),
    };
    minijinja::Environment::new()
        .render_str(&tpl, ctx)
        .map_err(|e| e.to_string())
}

const THEME_COLOR: &str = "#2980b9";

// shortcut: unmatched GETs serve the app shell; HA 404s paths that aren't a registered panel.
// Upgrade when panels are registered dynamically.
async fn index(State(app): State<Arc<App>>, uri: axum::http::Uri) -> Response {
    // Never for API-ish paths: clients probe these and must see a 404, not HTML.
    if ["/.", "/api/", "/auth/"]
        .iter()
        .any(|p| uri.path().starts_with(p))
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    Html(app.index_html.clone()).into_response()
}

/// RFC 8414 metadata. The frontend only uses PKCE when this advertises S256.
async fn oauth_metadata() -> Response {
    // shortcut: relative URLs and no `issuer` (HA's fallback when it can't tell its own URL);
    // add both once external_url/internal_url are read from core.config.
    let body = json!({
        "authorization_endpoint": "/auth/authorize",
        "token_endpoint": "/auth/token",
        "revocation_endpoint": "/auth/revoke",
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "token_endpoint_auth_methods_supported": ["none"],
        "revocation_endpoint_auth_methods_supported": ["none"],
        // HA says true; we don't fetch client_id documents (see auth::redirect_ok).
        "client_id_metadata_document_supported": false,
        "code_challenge_methods_supported": ["S256"],
        "response_types_supported": ["code"],
        "service_documentation": "https://contributors.home-assistant.io/core/internals/auth-api/",
    });
    ([(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")], Json(body)).into_response()
}

async fn manifest() -> Response {
    let sizes = |s: &[u32], name: &str, purpose: &str| -> Vec<Value> {
        s.iter()
            .map(|n| json!({"src": format!("/static/icons/{name}-{n}x{n}.png"), "sizes": format!("{n}x{n}"), "type": "image/png", "purpose": purpose}))
            .collect()
    };
    let mut icons = sizes(&[192, 384, 512, 1024], "favicon", "any");
    icons.extend(sizes(
        &[48, 72, 96, 128, 192, 384, 512],
        "maskable_icon",
        "maskable",
    ));
    let body = json!({
        "background_color": "#FFFFFF",
        "description": "Home automation platform that puts local control and privacy first.",
        "dir": "ltr",
        "display": "standalone",
        "icons": icons,
        "screenshots": [{"src": "/static/images/screenshots/screenshot-1.png", "sizes": "413x792", "type": "image/png"}],
        "lang": "en-US",
        "name": "Home Assistant",
        "short_name": "Home Assistant",
        "start_url": "/?homescreen=1",
        "id": "/?homescreen=1",
        "theme_color": THEME_COLOR,
        "prefer_related_applications": true,
        "related_applications": [{"platform": "play", "id": "io.homeassistant.companion.android"}],
    });
    (
        [
            (header::CONTENT_TYPE, "application/manifest+json"),
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        ],
        body.to_string(),
    )
        .into_response()
}

fn message(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({"message": msg}))).into_response()
}

async fn providers(Extension(ClientIp(ip)): Extension<ClientIp>) -> Json<Value> {
    let local = ip.is_loopback()
        || match ip {
            IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
            IpAddr::V6(v6) => v6.is_unique_local() || v6.is_unicast_link_local(),
        };
    Json(json!({
        "providers": [{"name": "Home Assistant Local", "id": null, "type": PROVIDER}],
        "preselect_remember_me": local,
    }))
}

#[derive(Deserialize)]
struct FlowStart {
    client_id: String,
    handler: (String, Option<String>),
    redirect_uri: String,
    code_challenge: Option<String>,
    code_challenge_method: Option<String>,
    response_type: Option<String>,
}

fn form(flow_id: &str, errors: Value) -> Value {
    json!({
        "type": "form",
        "flow_id": flow_id,
        "handler": [PROVIDER, null],
        "data_schema": [
            {"type": "string", "name": "username", "required": true},
            {"type": "string", "name": "password", "required": true},
        ],
        "errors": errors,
        "description_placeholders": null,
        "last_step": null,
        "preview": null,
        "step_id": "init",
    })
}

async fn flow_start(
    State(app): State<Arc<App>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    body: Bytes,
) -> Response {
    // JSON whatever the content type says (the frontend sends text/plain), as in HA.
    let Ok(req) = serde_json::from_slice::<FlowStart>(&body) else {
        return message(StatusCode::BAD_REQUEST, "Message format incorrect");
    };
    if !auth::client_id_ok(&req.client_id) {
        return message(StatusCode::BAD_REQUEST, "Invalid client id");
    }
    if req.response_type.as_deref().is_some_and(|t| t != "code") {
        return message(StatusCode::BAD_REQUEST, "Response type not supported");
    }
    if req.code_challenge_method.is_some() && req.code_challenge.is_none() {
        return message(
            StatusCode::BAD_REQUEST,
            "code_challenge required when code_challenge_method is provided",
        );
    }
    if let Some(ch) = &req.code_challenge {
        if req.code_challenge_method.as_deref() != Some("S256") {
            return message(StatusCode::BAD_REQUEST, "Transform algorithm not supported");
        }
        // S256 challenges are always 43 unpadded base64url characters.
        if ch.len() != 43
            || !ch
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return message(StatusCode::BAD_REQUEST, "Message format incorrect");
        }
    }
    if req.handler != (PROVIDER.to_string(), None) {
        return message(StatusCode::NOT_FOUND, "Invalid handler specified");
    }
    let id = app.auth.new_flow(ip, req.redirect_uri, req.code_challenge);
    Json(form(&id, json!({}))).into_response()
}

async fn flow_step(
    State(app): State<Arc<App>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    UrlPath(flow_id): UrlPath<String>,
    body: Bytes,
) -> Response {
    let Ok(mut req) = serde_json::from_slice::<HashMap<String, Value>>(&body) else {
        return message(StatusCode::BAD_REQUEST, "Message format incorrect");
    };
    let Some(client_id) = req
        .remove("client_id")
        .and_then(|v| v.as_str().map(String::from))
    else {
        return message(StatusCode::BAD_REQUEST, "Message format incorrect");
    };
    if !auth::client_id_ok(&client_id) {
        return message(StatusCode::BAD_REQUEST, "Invalid client id");
    }
    if !app.auth.has_flow(&flow_id) {
        return message(StatusCode::NOT_FOUND, "Invalid flow specified");
    }
    let field = |k: &str| req.get(k).and_then(Value::as_str).map(String::from);
    let (Some(username), Some(password)) = (field("username"), field("password")) else {
        return message(StatusCode::BAD_REQUEST, "User input malformed");
    };
    let guard = &app.auth.guard;
    tokio::time::sleep(guard.delay(ip)).await;
    let ok = guard.verify(&password, app.auth.hash_for(&username)).await;
    let step = app
        .auth
        .finish_flow(&flow_id, ip, &client_id, &username, ok);
    let failed = matches!(step, Step::InvalidAuth);
    if failed || matches!(step, Step::Done(_)) {
        guard.record(ip, !failed);
    }
    if failed {
        // HA logs this too (http/ban.py); usernames are left out of the log on purpose.
        eprintln!("Login attempt with invalid authentication from {ip}");
    }
    match step {
        Step::NotFound => message(StatusCode::NOT_FOUND, "Invalid flow specified"),
        Step::IpChanged => message(StatusCode::BAD_REQUEST, "IP address changed"),
        Step::BadRedirect => message(StatusCode::FORBIDDEN, "Invalid redirect URI"),
        Step::InvalidAuth => Json(form(&flow_id, json!({"base": "invalid_auth"}))).into_response(),
        Step::Done(code) => Json(json!({
            "type": "create_entry",
            "flow_id": flow_id,
            "handler": [PROVIDER, null],
            "description": null,
            "description_placeholders": null,
            "result": code,
        }))
        .into_response(),
    }
}

async fn flow_get() -> Response {
    message(StatusCode::NOT_FOUND, "Invalid flow specified")
}

async fn flow_abort(State(app): State<Arc<App>>, UrlPath(flow_id): UrlPath<String>) -> Response {
    if app.auth.abort_flow(&flow_id) {
        message(StatusCode::OK, "Flow aborted")
    } else {
        message(StatusCode::NOT_FOUND, "Invalid flow specified")
    }
}

/// The frontend posts `/auth/token` as multipart/form-data, other clients urlencoded; HA accepts both.
async fn form_pairs(req: Request) -> Option<Vec<(String, String)>> {
    let multipart = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("multipart/form-data"));
    if !multipart {
        return Form::<Vec<(String, String)>>::from_request(req, &())
            .await
            .ok()
            .map(|Form(p)| p);
    }
    let mut mp = Multipart::from_request(req, &()).await.ok()?;
    let mut pairs = vec![];
    while let Some(field) = mp.next_field().await.ok()? {
        let name = field.name().unwrap_or_default().to_string();
        pairs.push((name, field.text().await.ok()?));
    }
    Some(pairs)
}

async fn token(
    State(app): State<Arc<App>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    req: Request,
) -> Response {
    let Some(pairs) = form_pairs(req).await else {
        return token_reply(Err((400, json!({"error": "invalid_request"}))));
    };
    let data: HashMap<_, _> = pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    // RFC 6749 3.2: parameters must not be included more than once.
    if data.len() != pairs.len() {
        return token_reply(Err((400, json!({"error": "invalid_request"}))));
    }
    if data.get("action") == Some(&"revoke") {
        app.auth
            .revoke(data.get("token").copied().unwrap_or_default());
        return StatusCode::OK.into_response();
    }
    let client_id = data.get("client_id").copied();
    if client_id.is_some_and(|c| !auth::client_id_ok(c)) {
        return token_reply(Err((
            400,
            json!({"error": "invalid_request", "error_description": "Invalid client id"}),
        )));
    }
    token_reply(match data.get("grant_type").copied() {
        Some("authorization_code") => match (client_id, data.get("code")) {
            (None, _) => Err((
                400,
                json!({"error": "invalid_request", "error_description": "Invalid client id"}),
            )),
            (_, None) => Err((
                400,
                json!({"error": "invalid_request", "error_description": "Invalid code"}),
            )),
            (Some(c), Some(code)) => {
                app.auth
                    .exchange_code(c, code, data.get("code_verifier").copied(), ip)
            }
        },
        Some("refresh_token") => match data.get("refresh_token") {
            None => Err((400, json!({"error": "invalid_request"}))),
            Some(t) => app.auth.refresh(client_id, t, ip),
        },
        _ => Err((400, json!({"error": "unsupported_grant_type"}))),
    })
}

fn token_reply(r: Result<Value, auth::TokenError>) -> Response {
    let (status, body) = r.map_or_else(|e| e, |ok| (200, ok));
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST);
    (
        status,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::PRAGMA, "no-cache"),
        ],
        Json(body),
    )
        .into_response()
}

async fn revoke(
    State(app): State<Arc<App>>,
    Form(data): Form<HashMap<String, String>>,
) -> StatusCode {
    if let Some(t) = data.get("token") {
        app.auth.revoke(t);
    }
    StatusCode::OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ip_net_parsing_and_matching() {
        let v4_host = IpNet::parse("127.0.0.1").unwrap();
        assert!(v4_host.contains("127.0.0.1".parse().unwrap()));
        assert!(v4_host.contains("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!v4_host.contains("127.0.0.2".parse().unwrap()));

        let v4_cidr = IpNet::parse("172.16.0.0/12").unwrap();
        assert!(v4_cidr.contains("172.16.0.1".parse().unwrap()));
        assert!(v4_cidr.contains("172.31.255.254".parse().unwrap()));
        assert!(!v4_cidr.contains("172.32.0.1".parse().unwrap()));

        let v4_zero = IpNet::parse("0.0.0.0/0").unwrap();
        assert!(v4_zero.contains("203.0.113.5".parse().unwrap()));

        let v6_host = IpNet::parse("::1/128").unwrap();
        assert!(v6_host.contains("::1".parse().unwrap()));
        assert!(!v6_host.contains("::2".parse().unwrap()));

        let v6_cidr = IpNet::parse("fd00::/8").unwrap();
        assert!(v6_cidr.contains("fd12:3456::1".parse().unwrap()));
        assert!(!v6_cidr.contains("fe80::1".parse().unwrap()));

        assert!(IpNet::parse("not-an-ip").is_err());
        assert!(IpNet::parse("127.0.0.1/33").is_err());
        assert!(IpNet::parse("::1/129").is_err());
    }

    #[test]
    fn load_storage_http_matches_ha_fixture() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../compat/fixtures/step3/http-proxy.json"
        ))
        .unwrap();
        let dir = std::env::temp_dir().join(format!("lean-home-http-{}", auth::random_hex(8)));
        let storage = dir.join(".storage");
        std::fs::create_dir_all(&storage).unwrap();

        // Missing file -> defaults.
        let def = HttpConfig::load(&dir).unwrap();
        assert!(!def.use_x_forwarded_for);
        assert!(def.trusted_proxies.is_empty());

        // v3.1 after_promote_pending from HA fixture.
        std::fs::write(
            storage.join("http"),
            fixture["storage_http"]["after_promote_pending"].to_string(),
        )
        .unwrap();
        let cfg = HttpConfig::load(&dir).unwrap();
        assert!(cfg.use_x_forwarded_for);
        assert_eq!(cfg.trusted_proxies.len(), 3);
        assert!(cfg.is_trusted("127.0.0.1".parse().unwrap()));
        assert!(cfg.is_trusted("172.20.0.5".parse().unwrap()));
        assert!(cfg.is_trusted("::1".parse().unwrap()));
        assert!(!cfg.is_trusted("8.8.8.8".parse().unwrap()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn forwarded_middleware_matches_ha_fixture() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../compat/fixtures/step3/http-proxy.json"
        ))
        .unwrap();
        let peer: IpAddr = "127.0.0.1".parse().unwrap();

        let run_group = |cfg: &HttpConfig, cases: &[Value]| {
            for case in cases {
                let name = case["name"].as_str().unwrap();
                let mut headers = HeaderMap::new();
                for pair in case["headers"].as_array().unwrap() {
                    let k = HeaderName::from_bytes(pair[0].as_str().unwrap().as_bytes()).unwrap();
                    let v = pair[1].as_str().unwrap().parse().unwrap();
                    headers.append(k, v);
                }
                let expected_status = case["status"].as_u64().unwrap();
                let res = resolve_forwarded(cfg, peer, &headers);
                if expected_status == 400 {
                    assert!(res.is_err(), "case {name}: expected 400, got {res:?}");
                } else {
                    let info = res.unwrap_or_else(|_| panic!("case {name}: expected 200"));
                    let body = &case["body"];
                    assert_eq!(
                        info.remote.to_string(),
                        body["remote"].as_str().unwrap(),
                        "case {name}: remote mismatch"
                    );
                    if let Some(scheme) = &info.scheme {
                        assert_eq!(
                            scheme,
                            body["scheme"].as_str().unwrap(),
                            "case {name}: scheme mismatch"
                        );
                    }
                    if let Some(host) = &info.host {
                        assert_eq!(
                            host,
                            body["host"].as_str().unwrap(),
                            "case {name}: host mismatch"
                        );
                    }
                }
            }
        };

        let disabled = HttpConfig {
            use_x_forwarded_for: false,
            trusted_proxies: vec![IpNet::parse("127.0.0.1").unwrap()],
        };
        run_group(
            &disabled,
            fixture["forwarded"]["use_x_forwarded_for_false"]
                .as_array()
                .unwrap(),
        );

        let untrusted = HttpConfig {
            use_x_forwarded_for: true,
            trusted_proxies: vec![IpNet::parse("10.0.0.0/8").unwrap()],
        };
        run_group(
            &untrusted,
            fixture["forwarded"]["untrusted_peer"].as_array().unwrap(),
        );

        let trusted = HttpConfig {
            use_x_forwarded_for: true,
            trusted_proxies: vec![
                IpNet::parse("127.0.0.1").unwrap(),
                IpNet::parse("10.0.0.0/8").unwrap(),
                IpNet::parse("172.16.0.0/12").unwrap(),
            ],
        };
        run_group(
            &trusted,
            fixture["forwarded"]["trusted_peer"].as_array().unwrap(),
        );
    }
}
