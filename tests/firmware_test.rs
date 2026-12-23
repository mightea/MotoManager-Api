//! Firmware releases for moto-monitor boards: drafts, the signature check,
//! and the admin tools on the MCP endpoint.

use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
};
use moto_manager_api::{auth::session::create_session, build_app, config::Config, AppState};
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::{json, Value};
use sha2::{Digest, Sha512};
use sqlx::{sqlite::SqlitePoolOptions, SqlitePool};
use tower::ServiceExt;

const SERVER_KEY: [u8; 32] = [7; 32];
const FOREIGN_KEY: [u8; 32] = [9; 32];

struct TestEnv {
    app: axum::Router,
    pool: SqlitePool,
    user: String,
    admin: String,
    admin_id: i64,
}

async fn setup(with_key: bool) -> TestEnv {
    let pool = SqlitePoolOptions::new()
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    let key = Ed25519KeyPair::from_seed_unchecked(&SERVER_KEY).unwrap();
    let config = Config {
        database_url: "sqlite::memory:".to_string(),
        port: 3001,
        rp_id: "localhost".to_string(),
        rp_name: "Test".to_string(),
        origin: "http://localhost:5173".to_string(),
        enable_registration: true,
        app_version: "test".to_string(),
        data_dir: "./test_data".to_string(),
        cache_dir: "./cache".to_string(),
        llm_base_url: None,
        llm_model: "test".to_string(),
        llm_api_key: "test".to_string(),
        backup_enabled: false,
        backup_interval_hours: 24,
        backup_keep: 14,
        frontend_version: None,
        mcp_allowed_hosts: Vec::new(),
        firmware_public_keys: if with_key {
            vec![key.public_key().as_ref().try_into().unwrap()]
        } else {
            Vec::new()
        },
        public_url: "https://api.example.com".to_string(),
    };
    let webauthn = webauthn_rs::WebauthnBuilder::new(
        "localhost",
        &url::Url::parse("http://localhost:5173").unwrap(),
    )
    .unwrap()
    .build()
    .unwrap();
    let app = build_app(AppState {
        pool: pool.clone(),
        config,
        webauthn: std::sync::Arc::new(webauthn),
        backup_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
    });

    let mut ids = Vec::new();
    for (name, role) in [("alice", "user"), ("root", "admin")] {
        let id = sqlx::query(
            "INSERT INTO users (email, username, name, passwordHash, role) VALUES (?, ?, ?, 'x', ?)",
        )
        .bind(format!("{name}@example.com"))
        .bind(name)
        .bind(name)
        .bind(role)
        .execute(&pool)
        .await
        .unwrap()
        .last_insert_rowid();
        ids.push(id);
    }
    TestEnv {
        app,
        user: create_session(&pool, ids[0]).await.unwrap(),
        admin: create_session(&pool, ids[1]).await.unwrap(),
        admin_id: ids[1],
        pool,
    }
}

/// An image as the firmware build signs it: SHA-512, pure Ed25519.
fn signed_image(version: (u8, u8, u16), seed: &[u8; 32]) -> Vec<u8> {
    let payload = [0xA5u8; 600];
    let mut image = vec![0x3D, 0xB8, 0xF3, 0x96, 0, 0, 0, 0, 32, 0, 0, 0];
    image.extend((payload.len() as u32).to_le_bytes());
    image.extend([0, 1, 0, 0, version.0, version.1]);
    image.extend(version.2.to_le_bytes());
    image.extend([0; 8]);
    image.extend(payload);

    let key = Ed25519KeyPair::from_seed_unchecked(seed).unwrap();
    let mut entries = Vec::new();
    for (kind, value) in [
        (0x12u16, Sha512::digest(&image).to_vec()),
        (0x25, vec![1]),
        (0x24, key.sign(&image).as_ref().to_vec()),
    ] {
        entries.extend(kind.to_le_bytes());
        entries.extend((value.len() as u16).to_le_bytes());
        entries.extend(value);
    }
    image.extend(0x6907u16.to_le_bytes());
    image.extend((entries.len() as u16 + 4).to_le_bytes());
    image.extend(entries);
    image
}

async fn send(
    env: &TestEnv,
    bearer: &str,
    method: Method,
    uri: &str,
    content_type: &str,
    body: Vec<u8>,
) -> (StatusCode, Value) {
    let response = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header(header::HOST, "localhost")
                .header("x-forwarded-for", "127.0.0.1")
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .header(header::ACCEPT, "application/json, text/event-stream")
                .header(header::CONTENT_TYPE, content_type)
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

async fn send_json(
    env: &TestEnv,
    bearer: &str,
    method: Method,
    uri: &str,
    body: Value,
) -> (StatusCode, Value) {
    let body = body.to_string().into_bytes();
    send(env, bearer, method, uri, "application/json", body).await
}

async fn upload(env: &TestEnv, bearer: &str, query: &str, image: Vec<u8>) -> (StatusCode, Value) {
    let uri = format!("/api/battery-firmware{query}");
    let kind = "application/octet-stream";
    send(env, bearer, Method::POST, &uri, kind, image).await
}

async fn listed(env: &TestEnv, bearer: &str, query: &str) -> Vec<String> {
    let uri = format!("/api/battery-firmware{query}");
    let (status, list) = send_json(env, bearer, Method::GET, &uri, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    list.as_array()
        .unwrap()
        .iter()
        .map(|f| f["version"].as_str().unwrap().to_string())
        .collect()
}

async fn mint(env: &TestEnv, session: &str, body: Value) -> (StatusCode, String) {
    let (status, body) =
        send_json(env, session, Method::POST, "/api/settings/api-tokens", body).await;
    (status, body["token"].as_str().unwrap_or_default().into())
}

async fn rpc(env: &TestEnv, token: &str, method: &str, params: Value) -> Value {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    send_json(env, token, Method::POST, "/mcp", body).await.1
}

/// Result of a tool call: whether it failed, and its text.
async fn call(env: &TestEnv, token: &str, tool: &str, arguments: Value) -> (bool, String) {
    let params = json!({ "name": tool, "arguments": arguments });
    let body = rpc(env, token, "tools/call", params).await;
    let result = &body["result"];
    (
        result["isError"] == true,
        result["content"][0]["text"].as_str().unwrap().to_string(),
    )
}

async fn tool_names(env: &TestEnv, token: &str) -> Vec<String> {
    let body = rpc(env, token, "tools/list", json!({})).await;
    let tools = body["result"]["tools"].as_array().unwrap();
    tools
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn drafts_stay_with_admins_until_published() {
    let env = setup(true).await;
    let image = signed_image((0, 3, 0), &SERVER_KEY);
    let (status, draft) = upload(&env, &env.admin, "?draft=true", image).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(draft["publishedAt"], Value::Null);
    assert_eq!(draft["signatureVerified"], true);

    let item = format!("/api/battery-firmware/{}", draft["id"]);
    let download = format!("{item}/download");
    let get = |bearer| send_json(&env, bearer, Method::GET, &download, Value::Null);

    // Not offered to anyone, not even to the admin's own app.
    assert!(listed(&env, &env.user, "").await.is_empty());
    assert!(listed(&env, &env.admin, "").await.is_empty());
    assert_eq!(
        listed(&env, &env.admin, "?includeDrafts=true").await,
        ["0.3.0"]
    );
    let all = "/api/battery-firmware?includeDrafts=true";
    let (status, _) = send_json(&env, &env.user, Method::GET, all, Value::Null).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(get(&env.user).await.0, StatusCode::NOT_FOUND);
    assert_eq!(get(&env.admin).await.0, StatusCode::OK);

    let put = |bearer, body| send_json(&env, bearer, Method::PUT, &item, body);
    let (status, _) = put(&env.user, json!({ "isPublished": true })).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, published) =
        put(&env.admin, json!({ "isPublished": true, "notes": " Neu " })).await;
    assert_eq!(status, StatusCode::OK);
    assert!(published["publishedAt"].is_string());
    assert_eq!(published["notes"], "Neu");
    assert_eq!(listed(&env, &env.user, "").await, ["0.3.0"]);
    assert_eq!(get(&env.user).await.0, StatusCode::OK);

    // Notes alone leave the release alone, and the other way round.
    let (_, edited) = put(&env.admin, json!({ "notes": "" })).await;
    assert_eq!(edited["notes"], Value::Null);
    assert_eq!(edited["publishedAt"], published["publishedAt"]);

    let (_, withdrawn) = put(&env.admin, json!({ "isPublished": false })).await;
    assert_eq!(withdrawn["publishedAt"], Value::Null);
    assert!(listed(&env, &env.user, "").await.is_empty());
}

#[tokio::test]
async fn an_upload_without_the_draft_flag_is_published_as_before() {
    let env = setup(false).await;
    let image = signed_image((0, 3, 0), &FOREIGN_KEY);
    let (status, firmware) = upload(&env, &env.admin, "", image).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(firmware["publishedAt"].is_string());
    // Without a key on the server nothing is claimed about the signature.
    assert_eq!(firmware["signatureVerified"], false);
    assert_eq!(listed(&env, &env.user, "").await, ["0.3.0"]);
}

#[tokio::test]
async fn images_signed_with_another_key_or_changed_are_refused() {
    let env = setup(true).await;
    let good = signed_image((0, 3, 0), &SERVER_KEY);
    let mut changed = good.clone();
    changed[100] ^= 1;
    let mut version_raised = good.clone();
    version_raised[22] = 9;
    let mut no_signature = good.clone();
    no_signature.truncate(632);
    for image in [
        signed_image((0, 3, 0), &FOREIGN_KEY),
        changed,
        version_raised,
        no_signature,
    ] {
        let (status, _) = upload(&env, &env.admin, "", image).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (status, firmware) = upload(&env, &env.admin, "", good).await;
    assert_eq!(status, StatusCode::CREATED);

    // An image stored before the key was set cannot be published either.
    sqlx::query("UPDATE batteryFirmware SET image = ?, publishedAt = NULL")
        .bind(signed_image((0, 3, 0), &FOREIGN_KEY))
        .execute(&env.pool)
        .await
        .unwrap();
    let item = format!("/api/battery-firmware/{}", firmware["id"]);
    let publish = json!({ "isPublished": true });
    let (status, _) = send_json(&env, &env.admin, Method::PUT, &item, publish).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(listed(&env, &env.user, "").await.is_empty());
}

#[tokio::test]
async fn firmware_tools_need_a_token_an_admin_gave_that_access() {
    let env = setup(true).await;
    let with_access = json!({ "name": "fw", "scope": "write", "firmwareAccess": true });
    let read_only = json!({ "name": "fw", "scope": "read", "firmwareAccess": true });
    assert_eq!(
        mint(&env, &env.user, with_access.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        mint(&env, &env.admin, read_only).await.0,
        StatusCode::BAD_REQUEST
    );

    // An admin's ordinary token gains nothing.
    let (_, plain) = mint(&env, &env.admin, json!({ "name": "p", "scope": "write" })).await;
    let (_, token) = mint(&env, &env.admin, with_access).await;
    let firmware_tools =
        |names: Vec<String>| names.iter().filter(|n| n.contains("firmware")).count();
    assert_eq!(firmware_tools(tool_names(&env, &plain).await), 0);
    assert_eq!(firmware_tools(tool_names(&env, &token).await), 7);

    let calls = [
        ("list_firmware", json!({})),
        ("list_firmware_installations", json!({})),
        ("start_firmware_upload", json!({ "hardware": 0 })),
        (
            "update_firmware_notes",
            json!({ "firmware_id": 1, "notes": "x" }),
        ),
        ("publish_firmware", json!({ "firmware_id": 1 })),
        ("withdraw_firmware", json!({ "firmware_id": 1 })),
        ("delete_firmware_draft", json!({ "firmware_id": 1 })),
    ];
    for (tool, args) in &calls {
        let (failed, text) = call(&env, &plain, tool, args.clone()).await;
        assert!(failed && text.starts_with("Forbidden"), "{tool}: {text}");
    }
    assert!(!call(&env, &token, "list_firmware", json!({})).await.0);

    // The access ends with the admin role.
    sqlx::query("UPDATE users SET role = 'user' WHERE id = ?")
        .bind(env.admin_id)
        .execute(&env.pool)
        .await
        .unwrap();
    for (tool, args) in &calls {
        assert!(call(&env, &token, tool, args.clone()).await.0, "{tool}");
    }
    assert_eq!(firmware_tools(tool_names(&env, &token).await), 0);
}

#[tokio::test]
async fn an_mcp_client_uploads_a_draft_and_publishes_it() {
    let env = setup(true).await;
    let body = json!({ "name": "fw", "scope": "write", "firmwareAccess": true });
    let (_, token) = mint(&env, &env.admin, body).await;
    let args = json!({ "hardware": 1, "notes": "Ladeerkennung" });
    let (_, text) = call(&env, &token, "start_firmware_upload", args).await;
    let started: Value = serde_json::from_str(&text).unwrap();
    let command = started["command"].as_str().unwrap();
    assert!(command.contains("https://api.example.com/api/battery-firmware/uploads"));
    let permit = &command[command.find("mmu_").unwrap()..][..52];

    // Only a permit works here, and a refused image does not use it up.
    let good = signed_image((0, 3, 0), &SERVER_KEY);
    let (status, _) = upload(&env, &env.admin, "/uploads", good.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let foreign = signed_image((0, 3, 0), &FOREIGN_KEY);
    let (status, _) = upload(&env, permit, "/uploads", foreign).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, draft) = upload(&env, permit, "/uploads", good).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(draft["hardware"], 1);
    assert_eq!(draft["notes"], "Ladeerkennung");
    assert_eq!(draft["publishedAt"], Value::Null);
    let again = signed_image((0, 4, 0), &SERVER_KEY);
    let (status, _) = upload(&env, permit, "/uploads", again.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let id = json!({ "firmware_id": draft["id"] });
    assert!(!call(&env, &token, "publish_firmware", id.clone()).await.0);
    assert_eq!(listed(&env, &env.user, "").await, ["0.3.0"]);
    // Published images are safe from the delete tool until withdrawn.
    let delete = "delete_firmware_draft";
    assert!(call(&env, &token, delete, id.clone()).await.0);
    assert!(!call(&env, &token, "withdraw_firmware", id.clone()).await.0);
    assert!(listed(&env, &env.user, "").await.is_empty());
    assert!(!call(&env, &token, delete, id).await.0);

    // Revoking the token ends permits it handed out; so does their expiry.
    for end in [
        "UPDATE batteryFirmwareUploads SET expiresAt = '2020-01-01T00:00:00+00:00'",
        "UPDATE apiTokens SET revokedAt = '2026-01-01T00:00:00+00:00'",
    ] {
        let args = json!({ "hardware": 1 });
        let (_, text) = call(&env, &token, "start_firmware_upload", args).await;
        let permit = &text[text.find("mmu_").unwrap()..][..52];
        sqlx::query(end).execute(&env.pool).await.unwrap();
        let (status, _) = upload(&env, permit, "/uploads", again.clone()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn admins_see_which_firmware_the_boards_run() {
    let env = setup(true).await;
    let mut bikes = Vec::new();
    for owner in ["alice", "root"] {
        let id = sqlx::query(
            "INSERT INTO motorcycles (make, model, userId) \
             SELECT 'BMW', 'R 100', id FROM users WHERE username = ?",
        )
        .bind(owner)
        .execute(&env.pool)
        .await
        .unwrap()
        .last_insert_rowid();
        bikes.push(id);
    }
    let report = |bike: i64| format!("/api/motorcycles/{bike}/battery/firmware");
    let list = "/api/battery-firmware/installations";

    // Every user reports their own bikes only; reading the list is for admins.
    let body = json!({ "firmwareVersion": "0.2.10", "hardware": 0, "name": "moto-monitor A941" });
    let (status, answer) = send_json(
        &env,
        &env.user,
        Method::PUT,
        &report(bikes[0]),
        body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["batteryMonitor"]["firmwareVersion"], "0.2.10");
    assert_eq!(answer["batteryMonitor"]["hardware"], 0);
    let (status, _) = send_json(&env, &env.user, Method::PUT, &report(bikes[1]), body).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for bad in [
        json!({ "firmwareVersion": " " }),
        json!({ "firmwareVersion": "0.2.10", "hardware": 300 }),
    ] {
        let (status, _) = send_json(&env, &env.user, Method::PUT, &report(bikes[0]), bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (status, _) = send_json(&env, &env.user, Method::GET, list, Value::Null).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Without a release for the hardware nobody can tell; a draft is none.
    let installed = || async {
        let (status, body) = send_json(&env, &env.admin, Method::GET, list, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        body["installations"].clone()
    };
    let image = signed_image((0, 3, 0), &SERVER_KEY);
    let (_, draft) = upload(&env, &env.admin, "?hardware=0&draft=true", image).await;
    let boards = installed().await;
    assert_eq!(boards.as_array().unwrap().len(), 1);
    assert_eq!(boards[0]["username"], "alice");
    assert_eq!(boards[0]["motorcycle"], "BMW R 100");
    assert_eq!(boards[0]["updateAvailable"], Value::Null);
    let item = format!("/api/battery-firmware/{}", draft["id"]);
    let publish = json!({ "isPublished": true });
    send_json(&env, &env.admin, Method::PUT, &item, publish).await;
    assert_eq!(installed().await[0]["updateAvailable"], true);
    assert_eq!(installed().await[0]["latestVersion"], "0.3.0");

    // After the update. A late reading with the old version changes nothing.
    let body = json!({ "firmwareVersion": "0.3.0" });
    send_json(&env, &env.user, Method::PUT, &report(bikes[0]), body).await;
    let late = json!({ "readings": [{
        "motorcycleId": bikes[0], "voltage": 12.6, "firmwareVersion": "0.2.10",
        "recordedAt": "2026-12-01T10:00:00Z",
    }] });
    let (status, _) = send_json(
        &env,
        &env.user,
        Method::POST,
        "/api/telemetry/battery",
        late,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let board = &installed().await[0];
    assert_eq!(board["firmwareVersion"], "0.3.0");
    assert_eq!(board["hardware"], 0);
    assert_eq!(board["updateAvailable"], false);

    let body = json!({ "name": "fw", "scope": "write", "firmwareAccess": true });
    let (_, token) = mint(&env, &env.admin, body).await;
    let (failed, text) = call(&env, &token, "list_firmware_installations", json!({})).await;
    assert!(!failed && text.contains("0.3.0"), "{text}");
}

#[tokio::test]
async fn a_changelog_may_be_long() {
    let env = setup(true).await;
    let image = signed_image((0, 3, 0), &SERVER_KEY);
    let (_, draft) = upload(&env, &env.admin, "?hardware=0&draft=true", image).await;
    let item = format!("/api/battery-firmware/{}", draft["id"]);
    let line = "- Erkennt den Motorstart zuverlässiger\n";
    let notes = line.repeat(80);
    let change = json!({ "notes": notes });
    let (status, updated) = send_json(&env, &env.admin, Method::PUT, &item, change).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["notes"], notes.trim());
}
