use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
};
use moto_manager_api::{
    auth::{password::hash_password, session::create_session},
    build_app,
    config::Config,
    AppState,
};
use serde_json::{json, Value};
use sqlx::sqlite::SqlitePoolOptions;
use tower::ServiceExt;

async fn setup_test_app() -> (axum::Router, String, i64, sqlx::SqlitePool) {
    let pool = SqlitePoolOptions::new()
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();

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
        firmware_public_keys: Vec::new(),
        public_url: "http://localhost:3001".to_string(),
    };

    let rp_origin = url::Url::parse("http://localhost:5173").unwrap();
    let webauthn = std::sync::Arc::new(
        webauthn_rs::WebauthnBuilder::new("localhost", &rp_origin)
            .unwrap()
            .build()
            .unwrap(),
    );
    let state = AppState {
        pool: pool.clone(),
        config,
        webauthn,
        backup_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
    };

    let user_id = sqlx::query(
        "INSERT INTO users (email, username, name, passwordHash, role) VALUES (?, ?, ?, ?, ?)",
    )
    .bind("owner@example.com")
    .bind("owner")
    .bind("Owner")
    .bind(hash_password("password123").unwrap())
    .bind("user")
    .execute(&pool)
    .await
    .unwrap()
    .last_insert_rowid();
    let token = create_session(&pool, user_id).await.unwrap();
    let motorcycle_id = sqlx::query(
        "INSERT INTO motorcycles (make, model, userId, initialOdo) VALUES (?, ?, ?, ?)",
    )
    .bind("BMW")
    .bind("R 80 G/S")
    .bind(user_id)
    .bind(1_000)
    .execute(&pool)
    .await
    .unwrap()
    .last_insert_rowid();

    (build_app(state), token, motorcycle_id, pool)
}

async fn json_request(
    app: &axum::Router,
    token: &str,
    method: Method,
    uri: String,
    body: Value,
) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                // The telemetry route is rate-limited per client address.
                .header("x-forwarded-for", "203.0.113.7")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

const INGEST: &str = "/api/telemetry/battery";
const MAC: &str = "FF:71:49:2F:A9:41";

async fn telemetry_token(app: &axum::Router, session: &str) -> (String, i64) {
    let (status, body) = json_request(
        app,
        session,
        Method::POST,
        "/api/settings/telemetry-tokens".to_string(),
        json!({ "name": "Home Assistant" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert!(body["telemetryToken"].get("tokenHash").is_none());
    (
        body["token"].as_str().unwrap().to_string(),
        body["telemetryToken"]["id"].as_i64().unwrap(),
    )
}

async fn ingest(app: &axum::Router, token: &str, readings: Value) -> (StatusCode, Value) {
    json_request(
        app,
        token,
        Method::POST,
        INGEST.to_string(),
        json!({ "readings": readings }),
    )
    .await
}

fn reading(at: &str, voltage: f64, running: bool, charging: bool, crank: f64) -> Value {
    json!({
        "monitor": MAC, "recordedAt": at, "voltage": voltage, "stateOfCharge": 85.0,
        "temperature": 8.8, "crankMinimum": crank, "isRunning": running,
        "isCharging": charging, "isLow": false, "isCold": false, "isOvervoltage": false,
        "rssi": -71.0, "source": "homeAssistant",
    })
}

async fn monitors(app: &axum::Router, session: &str) -> Vec<Value> {
    let (status, body) = json_request(
        app,
        session,
        Method::GET,
        "/api/battery-monitors".to_string(),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["batteryMonitors"].as_array().unwrap().clone()
}

/// A relay's first post creates the monitor without a bike; the user then
/// assigns it and reads the history through the motorcycle.
#[tokio::test]
async fn relay_reports_a_monitor_and_the_user_assigns_it() {
    let (app, session, motorcycle_id, _pool) = setup_test_app().await;
    let (token, _) = telemetry_token(&app, &session).await;

    let (status, body) = ingest(
        &app,
        &token,
        json!([{
            "monitor": "ff:71:49:2f:a9:41", "name": "moto-monitor A941",
            "recordedAt": "2026-12-20T10:00:00+01:00", "voltage": 12.72,
            "stateOfCharge": 91.0, "crankMinimum": 0, "isRunning": false, "isCharging": false,
            "source": "homeAssistant",
        }]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({ "accepted": 1, "duplicates": 0, "skipped": 0 })
    );

    let list = monitors(&app, &session).await;
    assert_eq!(list.len(), 1);
    let monitor = &list[0];
    assert_eq!(monitor["identifier"], MAC);
    assert_eq!(monitor["name"], "moto-monitor A941");
    assert_eq!(monitor["motorcycleId"], Value::Null);
    assert_eq!(monitor["lastSeenAt"], "2026-12-20T09:00:00Z");
    assert_eq!(monitor["latest"]["voltage"], 12.72);
    assert_eq!(monitor["latest"]["stateOfCharge"], 91);
    // 0 V is the board's "no crank yet".
    assert_eq!(monitor["latest"]["crankMinimum"], Value::Null);
    assert!(monitor.get("userId").is_none());

    let battery_uri = format!("/api/motorcycles/{motorcycle_id}/battery?days=730");
    let (status, body) = json_request(
        &app,
        &session,
        Method::GET,
        battery_uri.clone(),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["monitor"], Value::Null);
    assert_eq!(body["readings"], json!([]));

    let id = monitor["id"].as_i64().unwrap();
    let (status, body) = json_request(
        &app,
        &session,
        Method::PUT,
        format!("/api/battery-monitors/{id}"),
        json!({ "motorcycleId": motorcycle_id, "batteryType": "agm" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["batteryMonitor"]["motorcycleId"], motorcycle_id);
    assert_eq!(body["batteryMonitor"]["batteryType"], "agm");
    // Keys that were not sent stay as they are.
    assert_eq!(body["batteryMonitor"]["name"], "moto-monitor A941");

    let (status, body) = json_request(&app, &session, Method::GET, battery_uri, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["monitor"]["id"], id);
    assert_eq!(body["latest"]["voltage"], 12.72);
    assert_eq!(body["readings"].as_array().unwrap().len(), 1);
    assert_eq!(body["readings"][0]["recordedAt"], "2026-12-20T09:00:00Z");
    assert_eq!(body["readings"][0]["isRunning"], false);
}

#[tokio::test]
async fn a_ride_and_a_charge_become_events() {
    let (app, session, motorcycle_id, _pool) = setup_test_app().await;
    let (token, _) = telemetry_token(&app, &session).await;

    let (status, body) = ingest(
        &app,
        &token,
        json!([
            // Sent out of order on purpose.
            reading("2026-12-20T10:00:10Z", 13.9, true, true, 10.2),
            reading("2026-12-20T09:00:00Z", 12.7, false, false, 0.0),
            reading("2026-12-20T10:30:00Z", 12.9, false, false, 10.2),
            reading("2026-12-20T12:00:00Z", 13.4, false, true, 10.2),
            reading("2026-12-20T14:00:00Z", 13.0, false, false, 10.2),
        ]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accepted"], 5);

    // The same batch again changes nothing.
    let (_, body) = ingest(
        &app,
        &token,
        json!([reading("2026-12-20T10:00:10Z", 13.9, true, true, 10.2)]),
    )
    .await;
    assert_eq!(
        body,
        json!({ "accepted": 0, "duplicates": 1, "skipped": 0 })
    );

    // A late reading from another relay does not invent events.
    let (_, body) = ingest(
        &app,
        &token,
        json!([reading("2026-12-20T09:30:00Z", 14.0, true, true, 9.9)]),
    )
    .await;
    assert_eq!(body["accepted"], 1);

    let id = monitors(&app, &session).await[0]["id"].as_i64().unwrap();
    json_request(
        &app,
        &session,
        Method::PUT,
        format!("/api/battery-monitors/{id}"),
        json!({ "motorcycleId": motorcycle_id }),
    )
    .await;
    let (_, body) = json_request(
        &app,
        &session,
        Method::GET,
        format!("/api/motorcycles/{motorcycle_id}/battery?days=730"),
        Value::Null,
    )
    .await;
    let events: Vec<(String, String)> = body["events"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .map(|e| {
            (
                e["occurredAt"].as_str().unwrap()[11..16].to_string(),
                e["kind"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let expected = [
        ("10:00", "crank"),
        ("10:00", "rideStart"),
        ("10:30", "rideEnd"),
        ("12:00", "chargeStart"),
        ("14:00", "chargeEnd"),
    ]
    .map(|(at, kind)| (at.to_string(), kind.to_string()));
    assert_eq!(events, expected);
    let crank = body["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "crank")
        .unwrap();
    assert_eq!(crank["voltage"], 10.2);
}

/// Kinds of the stored events with their time of day, oldest first.
async fn events(pool: &sqlx::SqlitePool) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT substr(occurredAt, 12, 8), kind FROM batteryEvents ORDER BY occurredAt, id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

fn expected(events: &[(&str, &str)]) -> Vec<(String, String)> {
    events
        .iter()
        .map(|(at, kind)| (at.to_string(), kind.to_string()))
        .collect()
}

/// The board shows a rising voltage as "on a charger" until it recognises
/// the engine, so an engine start must not leave a charger in the history.
#[tokio::test]
async fn an_engine_start_is_not_a_charger() {
    // Directly from "on a charger" to running, and with a reading between.
    for torn in [false, true] {
        let (app, session, _, pool) = setup_test_app().await;
        let mut readings = vec![
            reading("2026-12-20T09:00:00Z", 12.8, false, false, 0.0),
            reading("2026-12-20T09:10:27Z", 12.8, false, true, 0.0),
        ];
        if torn {
            readings.push(reading("2026-12-20T09:10:36Z", 13.7, false, false, 0.0));
        }
        readings.push(reading("2026-12-20T09:10:37Z", 13.7, true, false, 0.0));
        // One post each, as a relay does it.
        for reading in readings {
            ingest(&app, &session, json!([reading])).await;
        }
        assert_eq!(
            events(&pool).await,
            expected(&[("09:10:37", "rideStart")]),
            "torn: {torn}"
        );
    }

    // A charger that was on for longer stays, also if the engine ends it.
    let (app, session, _, pool) = setup_test_app().await;
    ingest(
        &app,
        &session,
        json!([
            reading("2026-12-20T09:00:00Z", 12.8, false, false, 0.0),
            reading("2026-12-20T09:10:00Z", 13.2, false, true, 0.0),
            reading("2026-12-20T11:00:00Z", 13.0, false, false, 0.0),
            reading("2026-12-20T11:01:00Z", 13.7, true, false, 0.0),
            reading("2026-12-20T12:00:00Z", 12.8, false, false, 0.0),
            reading("2026-12-20T13:00:00Z", 13.2, false, true, 0.0),
            reading("2026-12-20T15:00:00Z", 13.7, true, true, 0.0),
        ]),
    )
    .await;
    assert_eq!(
        events(&pool).await,
        expected(&[
            ("09:10:00", "chargeStart"),
            ("11:00:00", "chargeEnd"),
            ("11:01:00", "rideStart"),
            ("12:00:00", "rideEnd"),
            ("13:00:00", "chargeStart"),
            ("15:00:00", "rideStart"),
            ("15:00:00", "chargeEnd"),
        ])
    );
}

/// Home Assistant changes its entities one after the other and posts on each
/// change: two posts in the same second, the second one with the new state.
#[tokio::test]
async fn a_change_of_state_in_the_same_second_is_kept() {
    let (app, session, _, pool) = setup_test_app().await;
    ingest(
        &app,
        &session,
        json!([reading("2026-12-20T09:00:00Z", 12.8, false, false, 0.0)]),
    )
    .await;
    let posts = [
        reading("2026-12-20T09:10:36Z", 13.7, false, false, 0.0),
        reading("2026-12-20T09:10:36Z", 13.7, true, false, 10.2),
    ];
    for post in &posts {
        let (_, body) = ingest(&app, &session, json!([post])).await;
        assert_eq!(body["accepted"], 1);
    }
    assert_eq!(
        events(&pool).await,
        expected(&[("09:10:37", "crank"), ("09:10:37", "rideStart")])
    );
    // Sending both again is still harmless.
    for post in &posts {
        let (_, body) = ingest(&app, &session, json!([post])).await;
        assert_eq!(body["duplicates"], 1);
    }
}

#[tokio::test]
async fn unavailable_readings_are_skipped_and_nonsense_is_rejected() {
    let (app, session, _, _pool) = setup_test_app().await;
    let (token, _) = telemetry_token(&app, &session).await;

    // Home Assistant sends null for an unavailable sensor; a missing
    // recordedAt means now.
    let (status, body) = ingest(
        &app,
        &token,
        json!([
            { "monitor": MAC, "voltage": null, "stateOfCharge": null },
            { "monitor": MAC, "voltage": 12.6 },
        ]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({ "accepted": 1, "duplicates": 0, "skipped": 1 })
    );
    assert_eq!(
        monitors(&app, &session).await[0]["latest"]["source"],
        "other"
    );

    for bad in [
        json!([{ "monitor": MAC, "voltage": 120.0 }]),
        json!([{ "monitor": "", "voltage": 12.0 }]),
        json!([{ "monitor": MAC, "voltage": 12.0, "stateOfCharge": 140 }]),
        json!([{ "monitor": MAC, "voltage": 12.0, "recordedAt": "yesterday" }]),
        json!([{ "monitor": MAC, "voltage": 12.0, "source": "carrier pigeon" }]),
    ] {
        let (status, body) = ingest(&app, &token, bad.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad} -> {body}");
    }
}

/// A telemetry token posts readings and does nothing else; the iOS app
/// relays with its session.
#[tokio::test]
async fn telemetry_tokens_only_post_readings() {
    let (app, session, motorcycle_id, _pool) = setup_test_app().await;
    let (token, token_id) = telemetry_token(&app, &session).await;

    for uri in [
        "/api/battery-monitors".to_string(),
        "/api/motorcycles".to_string(),
        format!("/api/motorcycles/{motorcycle_id}/battery"),
        "/api/settings/telemetry-tokens".to_string(),
    ] {
        let (status, _) = json_request(&app, &token, Method::GET, uri.clone(), Value::Null).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
    }

    let (status, _) = ingest(&app, &session, json!([{ "monitor": MAC, "voltage": 12.5 }])).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = ingest(&app, "nonsense", json!([])).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = json_request(
        &app,
        &session,
        Method::GET,
        "/api/settings/telemetry-tokens".to_string(),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["telemetryTokens"].as_array().unwrap().len(), 1);
    assert!(body["telemetryTokens"][0]["tokenPrefix"]
        .as_str()
        .unwrap()
        .starts_with("mmt_"));

    let (status, _) = json_request(
        &app,
        &session,
        Method::DELETE,
        format!("/api/settings/telemetry-tokens/{token_id}"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = ingest(&app, &token, json!([{ "monitor": MAC, "voltage": 12.5 }])).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn monitors_belong_to_one_user() {
    let (app, session, motorcycle_id, pool) = setup_test_app().await;
    ingest(&app, &session, json!([{ "monitor": MAC, "voltage": 12.5 }])).await;
    let id = monitors(&app, &session).await[0]["id"].as_i64().unwrap();

    let other_id = sqlx::query(
        "INSERT INTO users (email, username, name, passwordHash, role) VALUES (?, ?, ?, ?, ?)",
    )
    .bind("other@example.com")
    .bind("other")
    .bind("Other")
    .bind(hash_password("password123").unwrap())
    .bind("user")
    .execute(&pool)
    .await
    .unwrap()
    .last_insert_rowid();
    let other = create_session(&pool, other_id).await.unwrap();

    assert!(monitors(&app, &other).await.is_empty());
    let monitor_uri = format!("/api/battery-monitors/{id}");
    let (status, _) = json_request(
        &app,
        &other,
        Method::PUT,
        monitor_uri.clone(),
        json!({ "name": "mine now" }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = json_request(
        &app,
        &other,
        Method::DELETE,
        monitor_uri.clone(),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = json_request(
        &app,
        &other,
        Method::GET,
        format!("/api/motorcycles/{motorcycle_id}/battery"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The same board reported by the other user is their own monitor.
    ingest(&app, &other, json!([{ "monitor": MAC, "voltage": 11.9 }])).await;
    assert_eq!(monitors(&app, &other).await.len(), 1);
    assert_eq!(monitors(&app, &session).await[0]["latest"]["voltage"], 12.5);

    // Someone else's bike cannot be assigned.
    let other_monitor = monitors(&app, &other).await[0]["id"].as_i64().unwrap();
    let (status, _) = json_request(
        &app,
        &other,
        Method::PUT,
        format!("/api/battery-monitors/{other_monitor}"),
        json!({ "motorcycleId": motorcycle_id }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Taking it off the bike and deleting it.
    let (status, body) = json_request(
        &app,
        &session,
        Method::PUT,
        monitor_uri.clone(),
        json!({ "motorcycleId": motorcycle_id }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, body) = json_request(
        &app,
        &session,
        Method::PUT,
        monitor_uri.clone(),
        json!({ "motorcycleId": null }),
    )
    .await;
    assert_eq!(body["batteryMonitor"]["motorcycleId"], Value::Null);
    let (status, _) = json_request(&app, &session, Method::DELETE, monitor_uri, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert!(monitors(&app, &session).await.is_empty());
    let readings: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM batteryReadings")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(readings, 1, "only the other user's reading is left");
}

#[tokio::test]
async fn the_same_measurement_from_several_relays_is_stored_once() {
    let (app, session, _motorcycle_id, _pool) = setup_test_app().await;
    let (token, _) = telemetry_token(&app, &session).await;

    let from = |source: &str, at: &str, voltage: f64, running: bool, crank: f64| {
        let mut value = reading(at, voltage, running, running, crank);
        value["source"] = json!(source);
        value
    };

    // Home Assistant, the iOS app and a gateway hear the same broadcast and
    // stamp it a few seconds apart.
    let (_, body) = ingest(
        &app,
        &token,
        json!([from(
            "homeAssistant",
            "2026-12-20T09:00:00Z",
            12.70,
            false,
            0.0
        )]),
    )
    .await;
    assert_eq!(body["accepted"], 1);
    let (_, body) = ingest(
        &app,
        &session,
        json!([
            from("ios", "2026-12-20T09:00:04Z", 12.70, false, 0.0),
            from("ios", "2026-12-20T08:59:50Z", 12.71, false, 0.0),
        ]),
    )
    .await;
    assert_eq!(
        body,
        json!({ "accepted": 0, "duplicates": 2, "skipped": 0 })
    );
    let (_, body) = ingest(
        &app,
        &token,
        json!([from("gateway", "2026-12-20T09:00:29Z", 12.69, false, 0.0)]),
    )
    .await;
    assert_eq!(body["duplicates"], 1);

    // A relay that does not know a flag still matches.
    let (_, body) = ingest(
        &app,
        &token,
        json!([{ "monitor": MAC, "recordedAt": "2026-12-20T09:00:10Z", "voltage": 12.7 }]),
    )
    .await;
    assert_eq!(body["duplicates"], 1);

    // A change of state inside the window is news, once.
    let (_, body) = ingest(
        &app,
        &session,
        json!([from("ios", "2026-12-20T09:00:12Z", 13.9, true, 10.1)]),
    )
    .await;
    assert_eq!(body["accepted"], 1);
    let (_, body) = ingest(
        &app,
        &token,
        json!([from(
            "homeAssistant",
            "2026-12-20T09:00:15Z",
            13.9,
            true,
            10.1
        )]),
    )
    .await;
    assert_eq!(body["duplicates"], 1);

    // Outside the window it is the next measurement.
    let (_, body) = ingest(
        &app,
        &token,
        json!([from(
            "homeAssistant",
            "2026-12-20T09:00:50Z",
            13.9,
            true,
            10.1
        )]),
    )
    .await;
    assert_eq!(body["accepted"], 1);
}

#[tokio::test]
async fn a_relay_that_only_knows_the_bike_reports_by_motorcycle() {
    let (app, session, motorcycle_id, _pool) = setup_test_app().await;
    let by_bike = |at: &str, voltage: f64| {
        json!({
            "motorcycleId": motorcycle_id, "recordedAt": at, "voltage": voltage,
            "isRunning": false, "isCharging": false, "source": "ios",
        })
    };

    let (status, body) = ingest(
        &app,
        &session,
        json!([by_bike("2026-12-20T09:00:00Z", 12.6)]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accepted"], 1);
    let list = monitors(&app, &session).await;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["motorcycleId"], motorcycle_id);
    assert_eq!(list[0]["identifier"], format!("bike:{motorcycle_id}"));

    // Neither a reading without a target nor one for a foreign bike.
    let (status, _) = ingest(&app, &session, json!([{ "voltage": 12.6 }])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = ingest(
        &app,
        &session,
        json!([{ "motorcycleId": motorcycle_id + 999, "voltage": 12.6 }]),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The app says what the board runs; that goes to the same monitor.
    let (status, _) = json_request(
        &app,
        &session,
        Method::PUT,
        format!("/api/motorcycles/{motorcycle_id}/battery/firmware"),
        json!({ "firmwareVersion": "0.2.10", "hardware": 1 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Home Assistant reports the board by its address; the user assigns it.
    ingest(
        &app,
        &session,
        json!([
            reading("2026-12-20T09:00:05Z", 12.6, false, false, 0.0),
            reading("2026-12-20T11:00:00Z", 12.5, false, false, 0.0),
        ]),
    )
    .await;
    let list = monitors(&app, &session).await;
    assert_eq!(list.len(), 2);
    let board = list.iter().find(|m| m["identifier"] == MAC).unwrap()["id"]
        .as_i64()
        .unwrap();
    let (status, _) = json_request(
        &app,
        &session,
        Method::PUT,
        format!("/api/battery-monitors/{board}"),
        json!({ "motorcycleId": motorcycle_id }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // The bike's stand-in monitor is gone and its history is on the board.
    let list = monitors(&app, &session).await;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["id"], board);
    assert_eq!(list[0]["firmwareVersion"], "0.2.10");
    assert_eq!(list[0]["hardware"], 1);
    let (_, body) = json_request(
        &app,
        &session,
        Method::GET,
        format!("/api/motorcycles/{motorcycle_id}/battery?days=730"),
        Value::Null,
    )
    .await;
    assert_eq!(body["monitor"]["id"], board);
    assert_eq!(body["latest"]["recordedAt"], "2026-12-20T11:00:00Z");

    // From now on the app's readings land on the board and are compared
    // with what Home Assistant sent.
    let (_, body) = ingest(
        &app,
        &session,
        json!([
            by_bike("2026-12-20T11:00:08Z", 12.5),
            by_bike("2026-12-20T13:00:00Z", 12.4),
        ]),
    )
    .await;
    assert_eq!(
        body,
        json!({ "accepted": 1, "duplicates": 1, "skipped": 0 })
    );
    assert_eq!(monitors(&app, &session).await.len(), 1);
}

/// Assigns a monitor to a bike and returns the monitors afterwards.
async fn assign(
    app: &axum::Router,
    session: &str,
    monitor: &Value,
    motorcycle_id: i64,
) -> Vec<Value> {
    let (status, body) = json_request(
        app,
        session,
        Method::PUT,
        format!("/api/battery-monitors/{}", monitor["id"]),
        json!({ "motorcycleId": motorcycle_id }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    monitors(app, session).await
}

/// The app reported for one bike, then the user moved that stand-in to
/// another. It keeps its first identifier, but belongs to the second bike.
#[tokio::test]
async fn a_stand_in_moved_to_another_bike_is_merged_there() {
    // The board is assigned to the bike the stand-in moved to, or to the one
    // it was made for.
    for to_the_new_bike in [true, false] {
        let (app, session, first_bike, pool) = setup_test_app().await;
        let second_bike = sqlx::query(
            "INSERT INTO motorcycles (make, model, userId, initialOdo) \
             SELECT make, 'K 75 S', userId, 0 FROM motorcycles WHERE id = ?",
        )
        .bind(first_bike)
        .execute(&pool)
        .await
        .unwrap()
        .last_insert_rowid();

        ingest(
            &app,
            &session,
            json!([{
                "motorcycleId": first_bike, "recordedAt": "2026-12-20T09:00:00Z",
                "voltage": 12.6, "source": "ios",
            }]),
        )
        .await;
        let stand_in = monitors(&app, &session).await.remove(0);
        assign(&app, &session, &stand_in, second_bike).await;

        ingest(
            &app,
            &session,
            json!([reading("2026-12-20T11:00:00Z", 12.5, false, false, 0.0)]),
        )
        .await;
        let list = monitors(&app, &session).await;
        let board = list.iter().find(|m| m["identifier"] == MAC).unwrap();
        let target = if to_the_new_bike {
            second_bike
        } else {
            first_bike
        };
        let list = assign(&app, &session, board, target).await;

        let readings_of = |monitor: &Value| {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM batteryReadings WHERE monitorId = ?")
                .bind(monitor["id"].as_i64().unwrap())
                .fetch_one(&pool)
        };
        if to_the_new_bike {
            assert_eq!(list.len(), 1);
            assert_eq!(list[0]["id"], board["id"]);
            assert_eq!(readings_of(board).await.unwrap(), 2);
        } else {
            // The other bike keeps its stand-in and history.
            assert_eq!(list.len(), 2);
            assert_eq!(readings_of(board).await.unwrap(), 1);
            assert_eq!(readings_of(&stand_in).await.unwrap(), 1);
        }
    }
}

// ---- Firmware distribution -------------------------------------------------

/// An MCUboot image: 32-byte header with the version, then a body.
fn firmware_image(major: u8, minor: u8, revision: u16) -> Vec<u8> {
    let body = vec![0xA5u8; 600];
    let mut image = vec![0x3D, 0xB8, 0xF3, 0x96, 0, 0, 0, 0];
    image.extend_from_slice(&32u16.to_le_bytes());
    image.extend_from_slice(&0u16.to_le_bytes());
    image.extend_from_slice(&(body.len() as u32).to_le_bytes());
    image.extend_from_slice(&0u32.to_le_bytes());
    image.extend_from_slice(&[major, minor]);
    image.extend_from_slice(&revision.to_le_bytes());
    image.extend_from_slice(&[0; 8]);
    image.extend_from_slice(&body);
    image
}

async fn raw_request(
    app: &axum::Router,
    token: &str,
    method: Method,
    uri: &str,
    body: Vec<u8>,
) -> (StatusCode, Vec<u8>) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, bytes.to_vec())
}

async fn admin_session(pool: &sqlx::SqlitePool) -> String {
    let admin_id = sqlx::query(
        "INSERT INTO users (email, username, name, passwordHash, role) VALUES (?, ?, ?, ?, ?)",
    )
    .bind("admin@example.com")
    .bind("admin")
    .bind("Admin")
    .bind("x")
    .bind("admin")
    .execute(pool)
    .await
    .unwrap()
    .last_insert_rowid();
    create_session(pool, admin_id).await.unwrap()
}

#[tokio::test]
async fn admins_upload_firmware_and_every_user_can_load_it() {
    let (app, user, _, pool) = setup_test_app().await;
    let admin = admin_session(&pool).await;
    let upload =
        "/api/battery-firmware?hardware=0&fileName=zephyr.signed.bin&notes=Erste%20Version";

    // Only admins upload.
    let (status, _) = raw_request(&app, &user, Method::POST, upload, firmware_image(0, 2, 8)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let old = firmware_image(0, 2, 8);
    let (status, body) = raw_request(&app, &admin, Method::POST, upload, old.clone()).await;
    assert_eq!(status, StatusCode::CREATED);
    let created: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(created["version"], "0.2.8");
    assert_eq!(created["hardware"], 0);
    assert_eq!(created["size"], old.len() as i64);
    assert_eq!(created["fileName"], "zephyr.signed.bin");
    assert_eq!(created["notes"], "Erste Version");
    assert_eq!(created["sha256"].as_str().unwrap().len(), 64);
    assert!(created.get("image").is_none());

    // The same version again is refused; a file that is no image too.
    let (status, _) = raw_request(&app, &admin, Method::POST, upload, old.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = raw_request(
        &app,
        &admin,
        Method::POST,
        "/api/battery-firmware",
        b":10000000".repeat(20),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let mut cut = firmware_image(0, 4, 0);
    cut.truncate(100);
    let (status, _) = raw_request(&app, &admin, Method::POST, "/api/battery-firmware", cut).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // 0.10.0 is newer than 0.9.3, and another board variant is kept apart.
    for (uri, image) in [
        ("/api/battery-firmware", firmware_image(0, 9, 3)),
        ("/api/battery-firmware", firmware_image(0, 10, 0)),
        ("/api/battery-firmware?hardware=1", firmware_image(1, 0, 0)),
    ] {
        let (status, _) = raw_request(&app, &admin, Method::POST, uri, image).await;
        assert_eq!(status, StatusCode::CREATED);
    }
    let (status, list) = json_request(
        &app,
        &user,
        Method::GET,
        "/api/battery-firmware?hardware=0".to_string(),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let versions: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["version"].as_str().unwrap())
        .collect();
    assert_eq!(versions, ["0.10.0", "0.9.3", "0.2.8"]);
    let (_, all) = json_request(
        &app,
        &user,
        Method::GET,
        "/api/battery-firmware".to_string(),
        Value::Null,
    )
    .await;
    assert_eq!(all.as_array().unwrap().len(), 4);

    // A user downloads exactly what was uploaded.
    let id = created["id"].as_i64().unwrap();
    let download = format!("/api/battery-firmware/{id}/download");
    let (status, bytes) = raw_request(&app, &user, Method::GET, &download, Vec::new()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, old);

    // Only admins delete.
    let item = format!("/api/battery-firmware/{id}");
    let (status, _) = raw_request(&app, &user, Method::DELETE, &item, Vec::new()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = raw_request(&app, &admin, Method::DELETE, &item, Vec::new()).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = raw_request(&app, &user, Method::GET, &download, Vec::new()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
