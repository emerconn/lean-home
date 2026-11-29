//! End to end over real sockets: the frontend's login flow, token exchange, then the WebSocket.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;

pub(crate) fn fixture_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lean-home-test-{}", crate::auth::random_hex(8)));
    let storage = dir.join("config/.storage");
    std::fs::create_dir_all(&storage).unwrap();
    std::fs::create_dir_all(dir.join("frontend")).unwrap();
    std::fs::write(
        dir.join("frontend/index.html"),
        "<meta name=theme-color content={{ theme_color }}>",
    )
    .unwrap();
    let hash = STANDARD.encode(bcrypt::hash("secret", 4).unwrap());
    let provider = json!({"version": 1, "minor_version": 1, "key": "auth_provider.homeassistant",
        "data": {"users": [{"username": "Dev", "password": hash}]}});
    let auth = json!({"version": 1, "minor_version": 1, "key": "auth", "data": {
        "users": [{"id": "u1", "group_ids": ["system-admin"], "is_owner": true, "is_active": true, "name": "Dev", "system_generated": false, "local_only": false}],
        "groups": [], "refresh_tokens": [],
        "credentials": [{"id": "c1", "user_id": "u1", "auth_provider_type": "homeassistant", "auth_provider_id": null, "data": {"username": "dev"}}],
    }});
    std::fs::write(
        storage.join("auth_provider.homeassistant"),
        provider.to_string(),
    )
    .unwrap();
    std::fs::write(storage.join("auth"), auth.to_string()).unwrap();
    dir
}

/// Minimal HTTP/1.1 client: returns (status, body).
async fn http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    content_type: &str,
    body: &str,
) -> (u16, String) {
    request(
        addr,
        method,
        path,
        &format!("Content-Type: {content_type}\r\n"),
        body,
    )
    .await
}

/// `http` with any headers, each ending in CRLF.
async fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &str,
    body: &str,
) -> (u16, String) {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    let status = out[9..12].parse().unwrap();
    let body = out.split_once("\r\n\r\n").unwrap().1.to_string();
    (status, body)
}

#[tokio::test]
async fn login_then_websocket() {
    let dir = fixture_dir();
    std::fs::write(
        dir.join("config/configuration.yaml"),
        "script:\n  hello:\n    sequence:\n      - action: switch.turn_on\n        target:\n          entity_id: switch.fan\n",
    )
    .unwrap();
    // What the editors read: automations.yaml and scripts.yaml, whether included or not.
    std::fs::write(
        dir.join("config/automations.yaml"),
        "- id: '17'\n  alias: Seventeen\n  triggers: []\n  actions: []\n",
    )
    .unwrap();
    let app = Arc::new(crate::App::load(&dir.join("config"), &dir.join("frontend"), true).unwrap());
    let router = crate::http::router(app, &dir.join("frontend"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let base = format!("http://{addr}/");

    let (status, body) = http(addr, "GET", "/lovelace/0", "text/plain", "").await;
    assert_eq!(
        (status, body.as_str()),
        (200, "<meta name=theme-color content=#2980b9>")
    );

    // The frontend only uses PKCE if this advertises S256.
    let (status, body) = http(
        addr,
        "GET",
        "/.well-known/oauth-authorization-server",
        "text/plain",
        "",
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["code_challenge_methods_supported"],
        json!(["S256"])
    );
    assert_eq!(
        http(addr, "GET", "/.well-known/other", "text/plain", "")
            .await
            .0,
        404
    );
    assert_eq!(
        http(addr, "GET", "/api/nothing", "text/plain", "").await.0,
        404
    );

    // Login flow, as the frontend sends it: JSON bodies with a text/plain content type, PKCE.
    let verifier = "a".repeat(43);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
    let start = json!({"client_id": base, "handler": ["homeassistant", null], "redirect_uri": format!("{base}?auth_callback=1"),
        "code_challenge": challenge, "code_challenge_method": "S256", "response_type": "code"});
    let (status, body) = http(
        addr,
        "POST",
        "/auth/login_flow",
        "text/plain;charset=UTF-8",
        &start.to_string(),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let flow: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(flow["type"], "form");
    let flow_path = format!("/auth/login_flow/{}", flow["flow_id"].as_str().unwrap());

    let wrong = json!({"client_id": base, "username": "dev", "password": "nope"}).to_string();
    let (_, body) = http(addr, "POST", &flow_path, "text/plain", &wrong).await;
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["errors"]["base"],
        "invalid_auth"
    );

    // Usernames are case-insensitive, as in HA.
    let right = json!({"client_id": base, "username": "DEV ", "password": "secret"}).to_string();
    let (_, body) = http(addr, "POST", &flow_path, "text/plain", &right).await;
    let done: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(done["type"], "create_entry", "{body}");
    let code = done["result"].as_str().unwrap();

    // Token exchange as multipart, like the frontend; a wrong verifier is refused.
    let multipart = |fields: &[(&str, &str)]| {
        let mut b = String::new();
        for (k, v) in fields {
            b += &format!("--XX\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n");
        }
        b + "--XX--\r\n"
    };
    let ct = "multipart/form-data; boundary=XX";
    let mut fields = vec![
        ("grant_type", "authorization_code"),
        ("client_id", base.as_str()),
        ("code", code),
        ("code_verifier", "b"),
    ];
    let (status, _) = http(addr, "POST", "/auth/token", ct, &multipart(&fields)).await;
    assert_eq!(status, 400);
    fields[3].1 = &verifier;
    // The failed attempt consumed the code, as in HA (codes are single use).
    let (status, _) = http(addr, "POST", "/auth/token", ct, &multipart(&fields)).await;
    assert_eq!(status, 400);

    // Log in again and exchange properly.
    let (_, body) = http(
        addr,
        "POST",
        "/auth/login_flow",
        "text/plain",
        &start.to_string(),
    )
    .await;
    let flow: Value = serde_json::from_str(&body).unwrap();
    let flow_path = format!("/auth/login_flow/{}", flow["flow_id"].as_str().unwrap());
    let (_, body) = http(addr, "POST", &flow_path, "text/plain", &right).await;
    let code = serde_json::from_str::<Value>(&body).unwrap()["result"]
        .as_str()
        .unwrap()
        .to_string();
    fields[2].1 = &code;
    let (status, body) = http(addr, "POST", "/auth/token", ct, &multipart(&fields)).await;
    assert_eq!(status, 200, "{body}");
    let tokens: Value = serde_json::from_str(&body).unwrap();
    let access = tokens["access_token"].as_str().unwrap();

    // The refresh token was persisted in HA's format.
    let stored: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("config/.storage/auth")).unwrap())
            .unwrap();
    assert_eq!(
        stored["data"]["refresh_tokens"][0]["token"],
        tokens["refresh_token"]
    );
    assert_eq!(stored["data"]["refresh_tokens"][0]["credential_id"], "c1");

    let refresh = format!(
        "grant_type=refresh_token&client_id={base}&refresh_token={}",
        tokens["refresh_token"].as_str().unwrap()
    );
    let (status, body) = http(
        addr,
        "POST",
        "/auth/token",
        "application/x-www-form-urlencoded",
        &refresh,
    )
    .await;
    assert_eq!(status, 200, "{body}");

    // WebSocket: a bad token is rejected.
    let url = format!("ws://{addr}/api/websocket");
    let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    let recv = async |ws: &mut tokio_tungstenite::WebSocketStream<_>| -> Value {
        let Some(Ok(Message::Text(t))) = ws.next().await else {
            panic!("socket closed")
        };
        serde_json::from_str(&t).unwrap()
    };
    assert_eq!(recv(&mut ws).await["type"], "auth_required");
    ws.send(Message::text(
        json!({"type": "auth", "access_token": "x.y.z"}).to_string(),
    ))
    .await
    .unwrap();
    assert_eq!(recv(&mut ws).await["type"], "auth_invalid");

    let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    recv(&mut ws).await;
    ws.send(Message::text(
        json!({"type": "auth", "access_token": access}).to_string(),
    ))
    .await
    .unwrap();
    assert_eq!(
        recv(&mut ws).await,
        json!({"type": "auth_ok", "ha_version": crate::HA_VERSION})
    );

    let cmd = |v: Value| Message::text(v.to_string());
    ws.send(cmd(json!({"id": 1, "type": "subscribe_entities"})))
        .await
        .unwrap();
    assert_eq!(recv(&mut ws).await["result"], Value::Null);
    let snapshot = recv(&mut ws).await;
    assert_eq!(snapshot["event"]["a"]["light.kitchen"]["s"], "off");

    ws.send(cmd(
        json!({"id": 2, "type": "call_service", "domain": "light", "service": "toggle",
        "service_data": {"entity_id": "light.kitchen"}, "return_response": false}),
    ))
    .await
    .unwrap();
    // As in HA: the state change reaches subscribers before the call's result.
    let change = recv(&mut ws).await;
    assert_eq!(change["id"], 1);
    assert_eq!(change["event"]["c"]["light.kitchen"]["+"]["s"], "on");
    assert_eq!(
        change["event"]["c"]["light.kitchen"]["+"]["c"]["user_id"],
        "u1"
    );
    let res = recv(&mut ws).await;
    assert_eq!(
        (res["id"].clone(), res["success"].clone()),
        (json!(2), json!(true))
    );

    ws.send(cmd(json!({"id": 2, "type": "ping"})))
        .await
        .unwrap();
    assert_eq!(recv(&mut ws).await["error"]["code"], "id_reuse");
    ws.send(cmd(json!({"id": 3, "type": "no/such_command"})))
        .await
        .unwrap();
    assert_eq!(recv(&mut ws).await["error"]["code"], "unknown_command");

    // render_template: acknowledged, rendered, then re-rendered when what it read changes.
    ws.send(cmd(json!({"id": 4, "type": "render_template",
        "template": "{{ is_state('switch.fan', 'on') }} {{ states.light.kitchen.state }}"})))
        .await
        .unwrap();
    assert_eq!(recv(&mut ws).await["success"], true);
    assert_eq!(
        recv(&mut ws).await["event"],
        json!({"result": "False on", "listeners": {"all": false, "domains": [],
            "entities": ["switch.fan", "light.kitchen"], "time": false}})
    );
    ws.send(cmd(
        json!({"id": 5, "type": "call_service", "domain": "switch", "service": "toggle",
        "service_data": {"entity_id": "switch.fan"}}),
    ))
    .await
    .unwrap();
    // The entities diff (id 1) and the new render (id 4) come in either order, then the result.
    let mut by_id = std::collections::HashMap::new();
    for _ in 0..3 {
        let m = recv(&mut ws).await;
        by_id.insert(m["id"].as_u64().unwrap(), m);
    }
    assert_eq!(by_id[&4]["event"]["result"], "True on");
    assert_eq!(by_id[&5]["success"], true);
    // Results are parsed like HA's: a number stays a number.
    ws.send(cmd(
        json!({"id": 6, "type": "render_template", "template": "{{ 1 + 1 }}"}),
    ))
    .await
    .unwrap();
    recv(&mut ws).await;
    assert_eq!(recv(&mut ws).await["event"]["result"], 2);

    // A script call is answered when the run ends, after the state changes it caused; its
    // trace is then listed and readable.
    ws.send(cmd(json!({"id": 7, "type": "call_service", "domain": "script", "service": "hello", "service_data": {}})))
        .await
        .unwrap();
    let mut got = vec![];
    loop {
        let m = recv(&mut ws).await;
        let done = m["id"] == 7;
        got.push(m);
        if done {
            break;
        }
    }
    let last = got.last().unwrap();
    assert_eq!(
        (last["type"].clone(), last["success"].clone()),
        (json!("result"), json!(true))
    );
    assert!(
        got.iter()
            .any(|m| m["event"]["c"]["script.hello"]["+"]["s"] == "off"),
        "{got:?}"
    );
    ws.send(cmd(
        json!({"id": 8, "type": "trace/list", "domain": "script", "item_id": "hello"}),
    ))
    .await
    .unwrap();
    let list = recv(&mut ws).await;
    assert_eq!(list["result"][0]["script_execution"], "finished");
    let run_id = list["result"][0]["run_id"].clone();
    ws.send(cmd(json!({"id": 9, "type": "trace/get", "domain": "script", "item_id": "hello", "run_id": run_id})))
        .await
        .unwrap();
    let t = recv(&mut ws).await;
    assert_eq!(
        t["result"]["trace"]["sequence/0"][0]["result"]["params"]["service"],
        "turn_on"
    );

    // The automation editor's REST reads: admins only, by id, from automations.yaml as written.
    let get = |path: &str, token: Option<&str>| {
        let h = token.map_or(String::new(), |t| format!("Authorization: Bearer {t}\r\n"));
        let path = path.to_string();
        async move { request(addr, "GET", &path, &h, "").await }
    };
    let auto = "/api/config/automation/config/17";
    assert_eq!(get(auto, None).await.0, 401);
    assert_eq!(get(auto, Some("x.y.z")).await.0, 401);
    let (status, body) = get(auto, Some(access)).await;
    assert_eq!(status, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"id": "17", "alias": "Seventeen", "triggers": [], "actions": []})
    );
    let (status, body) = get("/api/config/automation/config/18", Some(access)).await;
    assert_eq!(
        (status, body.as_str()),
        (404, r#"{"message":"Resource not found"}"#)
    );
    // No scripts.yaml: nothing to edit (hello is in configuration.yaml)
    assert_eq!(
        get("/api/config/script/config/hello", Some(access)).await.0,
        404
    );

    // The editors' WebSocket commands.
    ws.send(cmd(
        json!({"id": 10, "type": "manifest/list", "integrations": ["light", "nope"]}),
    ))
    .await
    .unwrap();
    let m = recv(&mut ws).await;
    assert_eq!(m["result"].as_array().unwrap().len(), 1);
    assert_eq!(m["result"][0]["name"], "Light");
    ws.send(cmd(json!({"id": 11, "type": "config_entries/subscribe"})))
        .await
        .unwrap();
    assert_eq!(recv(&mut ws).await["success"], true);
    assert_eq!(recv(&mut ws).await["event"], json!([]));
    // subscribe_condition: the result now, then again only when it changes.
    ws.send(cmd(json!({"id": 12, "type": "subscribe_condition",
        "condition": {"condition": "state", "entity_id": "switch.fan", "state": "on"}})))
        .await
        .unwrap();
    assert_eq!(recv(&mut ws).await["success"], true);
    assert_eq!(recv(&mut ws).await["event"], json!({"result": true}));
    ws.send(cmd(
        json!({"id": 13, "type": "call_service", "domain": "switch", "service": "turn_off",
        "service_data": {"entity_id": "switch.fan"}}),
    ))
    .await
    .unwrap();
    let mut by_id = std::collections::HashMap::new();
    while !by_id.contains_key(&13) {
        let m = recv(&mut ws).await;
        by_id.insert(m["id"].as_u64().unwrap(), m);
    }
    assert_eq!(by_id[&12]["event"], json!({"result": false}));
    ws.send(cmd(
        json!({"id": 14, "type": "subscribe_condition", "condition": {"condition": "sun"}}),
    ))
    .await
    .unwrap();
    assert_eq!(recv(&mut ws).await["error"]["code"], "invalid_format");

    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn login_backoff_behind_trusted_proxy() {
    let dir = fixture_dir();
    std::fs::write(
        dir.join("config/.storage/http"),
        json!({
            "version": 3,
            "minor_version": 1,
            "key": "http",
            "data": {
                "stable": {
                    "use_x_forwarded_for": true,
                    "trusted_proxies": ["127.0.0.1/32"]
                },
                "pending": null,
                "yaml_migration_done": true
            }
        })
        .to_string(),
    )
    .unwrap();
    let app =
        Arc::new(crate::App::load(&dir.join("config"), &dir.join("frontend"), false).unwrap());
    let router = crate::http::router(app.clone(), &dir.join("frontend"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    // Public client IP behind trusted 127.0.0.1 proxy -> preselect_remember_me: false.
    let (status, body) = request(
        addr,
        "GET",
        "/auth/providers",
        "X-Forwarded-For: 198.51.100.10\r\n",
        "",
    )
    .await;
    assert_eq!(status, 200);
    let providers: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(providers["preselect_remember_me"], false);

    // Invalid X-Forwarded-For -> 400: Bad Request.
    let (status, body) = request(
        addr,
        "GET",
        "/auth/providers",
        "X-Forwarded-For: not-an-ip\r\n",
        "",
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(body, "400: Bad Request");

    let client_a: std::net::IpAddr = "198.51.100.10".parse().unwrap();
    let client_b: std::net::IpAddr = "198.51.100.20".parse().unwrap();
    let proxy_ip: std::net::IpAddr = "127.0.0.1".parse().unwrap();

    // 5 failed logins from client_a via X-Forwarded-For trigger backoff only on client_a.
    let cid = format!("http://{addr}/");
    for _ in 0..5 {
        let (s, b) = request(
            addr,
            "POST",
            "/auth/login_flow",
            "Content-Type: text/plain\r\nX-Forwarded-For: 198.51.100.10\r\n",
            &json!({"client_id": cid, "handler": ["homeassistant", null], "redirect_uri": cid})
                .to_string(),
        )
        .await;
        assert_eq!(s, 200);
        let flow_id = serde_json::from_str::<Value>(&b).unwrap()["flow_id"]
            .as_str()
            .unwrap()
            .to_string();
        let (s, b) = request(
            addr,
            "POST",
            &format!("/auth/login_flow/{flow_id}"),
            "Content-Type: text/plain\r\nX-Forwarded-For: 198.51.100.10\r\n",
            &json!({"client_id": cid, "username": "dev", "password": "wrong"}).to_string(),
        )
        .await;
        assert_eq!(s, 200);
        assert_eq!(
            serde_json::from_str::<Value>(&b).unwrap()["errors"]["base"],
            "invalid_auth"
        );
    }

    assert_eq!(
        app.auth.guard.delay(client_a),
        std::time::Duration::from_secs(1)
    );
    assert_eq!(app.auth.guard.delay(client_b), std::time::Duration::ZERO);
    assert_eq!(app.auth.guard.delay(proxy_ip), std::time::Duration::ZERO);

    // A successful login from client_b works with zero delay and doesn't clear client_a.
    let (s, b) = request(
        addr,
        "POST",
        "/auth/login_flow",
        "Content-Type: text/plain\r\nX-Forwarded-For: 198.51.100.20\r\n",
        &json!({"client_id": cid, "handler": ["homeassistant", null], "redirect_uri": cid})
            .to_string(),
    )
    .await;
    assert_eq!(s, 200);
    let flow_b = serde_json::from_str::<Value>(&b).unwrap()["flow_id"]
        .as_str()
        .unwrap()
        .to_string();
    let (s, b) = request(
        addr,
        "POST",
        &format!("/auth/login_flow/{flow_b}"),
        "Content-Type: text/plain\r\nX-Forwarded-For: 198.51.100.20\r\n",
        &json!({"client_id": cid, "username": "dev", "password": "secret"}).to_string(),
    )
    .await;
    assert_eq!(s, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&b).unwrap()["type"],
        "create_entry"
    );
    assert_eq!(
        app.auth.guard.delay(client_a),
        std::time::Duration::from_secs(1)
    );

    std::fs::remove_dir_all(dir).ok();
}

/// Raw HTTP/1.1 request returning `(status, headers_lowercase, body)`.
async fn http_raw(addr: SocketAddr, path: &str) -> (u16, String, String) {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    let status = head[9..12].parse().unwrap();
    (status, head.to_ascii_lowercase(), body.to_string())
}

#[tokio::test]
async fn lovelace_and_local_match_ha_recording() {
    let dir = fixture_dir();
    std::fs::create_dir_all(dir.join("config/www/sub")).unwrap();
    std::fs::write(dir.join("config/www/hello.txt"), "hello from www\n").unwrap();
    std::fs::write(
        dir.join("config/www/sub/card.js"),
        "export const version = 1;\n",
    )
    .unwrap();
    std::fs::write(dir.join("config/configuration.yaml"), "homeassistant:\n").unwrap();

    let app =
        Arc::new(crate::App::load(&dir.join("config"), &dir.join("frontend"), false).unwrap());
    let router = crate::http::router(app.clone(), &dir.join("frontend"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let fixture: Value = serde_json::from_str(include_str!(
        "../../../compat/fixtures/step3/lovelace-local.json"
    ))
    .unwrap();

    // 1. /local/* HTTP serving against HA recording.
    for case in fixture["local_http"].as_array().unwrap() {
        let path = case["path"].as_str().unwrap();
        let want_status = case["status"].as_u64().unwrap() as u16;
        let (status, headers, body) = http_raw(addr, path).await;
        assert_eq!(status, want_status, "path {path}");
        if want_status == 200 {
            assert_eq!(body, case["body"].as_str().unwrap(), "body for {path}");
            let want_ct = case["content_type"].as_str().unwrap();
            assert!(
                headers.contains(&format!("content-type: {want_ct}")),
                "headers for {path}: {headers}"
            );
            let want_cc = case["cache_control"].as_str().unwrap();
            assert!(
                headers.contains(&format!("cache-control: {want_cc}")),
                "headers for {path}: {headers}"
            );
        } else {
            assert!(
                !body.contains("homeassistant:"),
                "path traversal leaked config for {path}"
            );
        }
    }
    let (status, _, _) = http_raw(addr, "/local/%2e%2e/configuration.yaml").await;
    assert_eq!(status, 404);

    // 2. Lovelace WS commands against HA recording.
    let ip = std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
    let flow = app.auth.new_flow(ip, "http://localhost/".into(), None);
    let crate::auth::Step::Done(code) =
        app.auth
            .finish_flow(&flow, ip, "http://localhost/", "dev", true)
    else {
        panic!("auth flow failed");
    };
    let token = app
        .auth
        .exchange_code("http://localhost/", &code, None, ip)
        .unwrap()["access_token"]
        .as_str()
        .unwrap()
        .to_string();
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/websocket"))
        .await
        .unwrap();
    async fn recv(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    ) -> Value {
        let msg = ws.next().await.unwrap().unwrap();
        serde_json::from_str::<Value>(msg.to_text().unwrap()).unwrap()
    }
    assert_eq!(recv(&mut ws).await["type"], "auth_required");
    ws.send(Message::Text(
        json!({"type": "auth", "access_token": token})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    assert_eq!(recv(&mut ws).await["type"], "auth_ok");

    let recorded_res_id = "5fa34b86c7b34094bdf91f0df1c0876c";
    let mut actual_res_id = String::new();
    for step in fixture["lovelace_ws"].as_array().unwrap() {
        let name = step["name"].as_str().unwrap();
        let mut req = step["request"].clone();
        let want = step["response"].clone();
        let id = want["id"].as_u64().unwrap();
        req["id"] = json!(id);
        if req.get("resource_id").and_then(Value::as_str) == Some(recorded_res_id) {
            req["resource_id"] = json!(actual_res_id);
        }
        ws.send(Message::Text(req.to_string().into()))
            .await
            .unwrap();
        let mut got = recv(&mut ws).await;
        if name == "lovelace_resources_create" {
            actual_res_id = got["result"]["id"].as_str().unwrap().to_string();
            assert_eq!(actual_res_id.len(), 32);
            got["result"]["id"] = json!(recorded_res_id);
        } else if name == "lovelace_resources_list_one" || name == "lovelace_resources_update" {
            let s = got.to_string().replace(&actual_res_id, recorded_res_id);
            got = serde_json::from_str(&s).unwrap();
        }
        assert_eq!(got, want, "step {name}");
    }

    // Verify get_panels includes storage dashboards.
    ws.send(Message::Text(
        json!({
            "id": 100,
            "type": "lovelace/dashboards/create",
            "url_path": "admin-panel",
            "title": "Admin Panel",
            "require_admin": true
        })
        .to_string()
        .into(),
    ))
    .await
    .unwrap();
    assert_eq!(recv(&mut ws).await["success"], true);
    ws.send(Message::Text(
        json!({"id": 101, "type": "get_panels"}).to_string().into(),
    ))
    .await
    .unwrap();
    let panels = recv(&mut ws).await;
    assert_eq!(
        panels["result"]["admin-panel"]["component_name"],
        "lovelace"
    );
    assert_eq!(panels["result"]["admin-panel"]["title"], "Admin Panel");
    assert_eq!(panels["result"]["admin-panel"]["require_admin"], true);

    std::fs::remove_dir_all(dir).ok();
}
