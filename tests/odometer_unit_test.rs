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

async fn setup_test_app() -> (axum::Router, String, i64) {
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

    (build_app(state), token, motorcycle_id)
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

const BIKE: &str = "/api/motorcycles";

async fn add_maintenance(
    app: &axum::Router,
    token: &str,
    motorcycle_id: i64,
    body: Value,
) -> Value {
    let (status, body) = json_request(
        app,
        token,
        Method::POST,
        format!("{BIKE}/{motorcycle_id}/maintenance"),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body["maintenanceRecord"].clone()
}

async fn set_unit(app: &axum::Router, token: &str, id: i64, body: Value) -> (StatusCode, Value) {
    json_request(
        app,
        token,
        Method::PUT,
        format!("{BIKE}/{id}/odometer-unit"),
        body,
    )
    .await
}

async fn get_bike(app: &axum::Router, token: &str, id: i64) -> Value {
    let (status, body) =
        json_request(app, token, Method::GET, format!("{BIKE}/{id}"), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    body
}

async fn update_bike(
    app: &axum::Router,
    token: &str,
    id: i64,
    field: &str,
    value: &str,
) -> StatusCode {
    let body = format!(
        "--XX\r\nContent-Disposition: form-data; name=\"{field}\"\r\n\r\n{value}\r\n--XX--\r\n"
    );
    app.clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri(format!("{BIKE}/{id}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "multipart/form-data; boundary=XX")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

fn odo_on(bike: &Value, date: &str) -> i64 {
    bike["maintenanceRecords"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["date"] == date)
        .unwrap()["odo"]
        .as_i64()
        .unwrap()
}

/// Switching only the display unit leaves every stored value alone, and an
/// edit from a client that does not know the field keeps the unit.
#[tokio::test]
async fn unit_defaults_to_km_and_survives_old_clients() {
    let (app, token, id) = setup_test_app().await;
    add_maintenance(
        &app,
        &token,
        id,
        json!({ "date": "2024-01-01", "odo": 5_000, "type": "repair" }),
    )
    .await;
    assert_eq!(
        get_bike(&app, &token, id).await["motorcycle"]["odometerUnit"],
        "km"
    );

    let (status, body) = set_unit(&app, &token, id, json!({ "unit": "mi" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["motorcycle"]["odometerUnit"], "mi");
    assert_eq!(body["convertedRecords"], 0);

    assert_eq!(
        update_bike(&app, &token, id, "model", "R 100 GS").await,
        StatusCode::OK
    );
    let bike = get_bike(&app, &token, id).await;
    assert_eq!(bike["motorcycle"]["odometerUnit"], "mi");
    assert_eq!(bike["motorcycle"]["initialOdo"], 1_000);
    assert_eq!(odo_on(&bike, "2024-01-01"), 5_000);

    let (_, home) = json_request(
        &app,
        &token,
        Method::GET,
        "/api/home".to_string(),
        Value::Null,
    )
    .await;
    assert_eq!(home["motorcycles"][0]["odometerUnit"], "mi", "{home}");
}

/// Mile readings typed into km fields become kilometres once; consumption
/// follows, and a repeated request does not convert again.
#[tokio::test]
async fn converting_readings_happens_exactly_once() {
    let (app, token, id) = setup_test_app().await;
    for (date, odo) in [("2024-01-01", 5_000), ("2024-02-01", 5_100)] {
        add_maintenance(
            &app,
            &token,
            id,
            json!({ "date": date, "odo": odo, "type": "fuel", "fuelAmount": 8.0, "fullTank": true }),
        )
        .await;
    }
    let request = json!({ "unit": "mi", "convertReadings": true });
    let (status, body) = set_unit(&app, &token, id, request.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["convertedRecords"], 2);

    let check = |bike: &Value| {
        assert_eq!(bike["motorcycle"]["initialOdo"], 1_609);
        assert_eq!(odo_on(bike, "2024-01-01"), 8_047);
        assert_eq!(odo_on(bike, "2024-02-01"), 8_208);
        let fill = bike["maintenanceRecords"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["date"] == "2024-02-01")
            .unwrap();
        assert_eq!(fill["tripDistance"], 161.0);
        let consumption = fill["fuelConsumption"].as_f64().unwrap();
        assert!((consumption - 8.0 / 161.0 * 100.0).abs() < 1e-6);
    };
    check(&get_bike(&app, &token, id).await);

    let (status, _) = set_unit(&app, &token, id, request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    check(&get_bike(&app, &token, id).await);
}

/// With a replaced instrument the reading, not the total, is converted, so it
/// still shows as the same miles afterwards.
#[tokio::test]
async fn converting_keeps_instrument_readings_exact() {
    let (app, token, id) = setup_test_app().await;
    let (status, body) = json_request(
        &app,
        &token,
        Method::POST,
        format!("{BIKE}/{id}/odometer-changes"),
        json!({ "date": "2020-06-01", "readingBefore": 70_001, "readingAfter": 3 }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    // Instrument shows 1'234 mi.
    add_maintenance(
        &app,
        &token,
        id,
        json!({ "date": "2021-01-01", "odo": 1_234, "odoOffset": 0, "type": "repair" }),
    )
    .await;

    let (status, body) = set_unit(
        &app,
        &token,
        id,
        json!({ "unit": "mi", "convertReadings": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let bike = get_bike(&app, &token, id).await;
    let offset = bike["motorcycle"]["odometerOffset"].as_i64().unwrap();
    assert_eq!(offset, 112_656 - 5);
    assert_eq!(odo_on(&bike, "2021-01-01") - offset, 1_986); // 1'234 mi
}

#[tokio::test]
async fn invalid_requests_are_rejected() {
    let (app, token, id) = setup_test_app().await;
    for body in [
        json!({ "unit": "furlong" }),
        json!({ "unit": "" }),
        json!({ "unit": "km", "convertReadings": true }),
    ] {
        let (status, _) = set_unit(&app, &token, id, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (status, _) = set_unit(&app, &token, id + 1, json!({ "unit": "mi" })).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        update_bike(&app, &token, id, "odometerUnit", "furlong").await,
        StatusCode::BAD_REQUEST
    );
}
