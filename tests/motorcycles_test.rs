use axum::{
    body::Body,
    http::{header, Request, StatusCode},
};
use moto_manager_api::{
    auth::{password::hash_password, session::create_session},
    build_app,
    config::Config,
    AppState,
};
use serde_json::{json, Value};
use sqlx::{sqlite::SqlitePoolOptions, Row};
use std::str::FromStr;
use tower::ServiceExt;

async fn setup_test_app() -> (axum::Router, sqlx::SqlitePool, String) {
    // Match production connection options: `foreign_keys(true)` so tests exercise
    // real FK/cascade behaviour (the delete-with-history bug slipped past because
    // the old setup left FK enforcement off). `max_connections(1)` keeps every
    // query on the same in-memory database — each `sqlite::memory:` connection is
    // otherwise a distinct, empty DB.
    let options = sqlx::sqlite::SqliteConnectOptions::from_str("sqlite::memory:")
        .unwrap()
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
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
    let builder = webauthn_rs::WebauthnBuilder::new("localhost", &rp_origin).unwrap();
    let webauthn = std::sync::Arc::new(builder.build().unwrap());

    let state = AppState {
        pool: pool.clone(),
        config,
        webauthn,
        backup_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
    };

    // Create a test user
    let password_hash = hash_password("password123").unwrap();
    let user_id = sqlx::query(
        "INSERT INTO users (email, username, name, passwordHash, role) VALUES (?, ?, ?, ?, ?)",
    )
    .bind("test@example.com")
    .bind("testuser")
    .bind("Test User")
    .bind(password_hash)
    .bind("user")
    .execute(&pool)
    .await
    .unwrap()
    .last_insert_rowid();

    // Create a session
    let token = create_session(&pool, user_id).await.unwrap();

    (build_app(state), pool, token)
}

#[tokio::test]
async fn test_health_check() {
    let (app, _, _) = setup_test_app().await;

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["status"], "ok");
}

#[tokio::test]
async fn test_list_motorcycles_empty() {
    let (app, _, token) = setup_test_app().await;

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/motorcycles")
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert!(body["motorcycles"].is_array());
    assert_eq!(body["motorcycles"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn test_list_motorcycles_unauthorized() {
    let (app, _, _) = setup_test_app().await;

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/motorcycles")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_motorcycle_lifecycle() {
    let (app, pool, token) = setup_test_app().await;

    // 1. Seed a motorcycle
    let moto_id = sqlx::query(
        "INSERT INTO motorcycles (make, model, userId, initialOdo) VALUES (?, ?, ?, ?)",
    )
    .bind("BMW")
    .bind("R1250GS")
    .bind(1) // from setup_test_app
    .bind(1000)
    .execute(&pool)
    .await
    .unwrap()
    .last_insert_rowid();

    // 2. List motorcycles
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/motorcycles")
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["motorcycles"].as_array().unwrap().len(), 1);
    assert_eq!(body["motorcycles"][0]["make"], "BMW");

    // 3. Get specific motorcycle
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/motorcycles/{}", moto_id))
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["motorcycle"]["model"], "R1250GS");
    assert!(body["torqueSpecs"].is_array());

    // 4. Delete motorcycle
    let response = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/motorcycles/{}", moto_id))
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    // 5. Verify deleted
    let count: i64 = sqlx::query("SELECT COUNT(*) FROM motorcycles WHERE id = ?")
        .bind(moto_id)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 0);
}

#[tokio::test]
async fn test_delete_motorcycle_with_history() {
    // Regression: deleting a bike that has maintenance/issue/location history used
    // to raise `FOREIGN KEY constraint failed` (those tables are ON DELETE NO ACTION)
    // and surface as a 500. The handler now cascades them in a transaction.
    let (app, pool, token) = setup_test_app().await;

    let moto_id = sqlx::query(
        "INSERT INTO motorcycles (make, model, userId, initialOdo) VALUES (?, ?, ?, ?)",
    )
    .bind("Triumph")
    .bind("Bonneville")
    .bind(1)
    .bind(12000)
    .execute(&pool)
    .await
    .unwrap()
    .last_insert_rowid();

    // History across all three NO ACTION child tables.
    sqlx::query(
        "INSERT INTO maintenanceRecords (motorcycleId, date, odo, type) VALUES (?, ?, ?, ?)",
    )
    .bind(moto_id)
    .bind("2025-06-01")
    .bind(12500)
    .bind("oil_change")
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO issues (motorcycleId, odo, title) VALUES (?, ?, ?)")
        .bind(moto_id)
        .bind(12600)
        .bind("Rattle")
        .execute(&pool)
        .await
        .unwrap();
    let loc_id = sqlx::query("INSERT INTO locations (name, type, userId) VALUES (?, ?, ?)")
        .bind("Garage")
        .bind("storage")
        .bind(1)
        .execute(&pool)
        .await
        .unwrap()
        .last_insert_rowid();
    sqlx::query(
        "INSERT INTO locationRecords (motorcycleId, locationId, odometer, date) VALUES (?, ?, ?, ?)",
    )
    .bind(moto_id)
    .bind(loc_id)
    .bind(12700)
    .bind("2025-06-02")
    .execute(&pool)
    .await
    .unwrap();

    // Delete must succeed (not 500).
    let response = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/motorcycles/{}", moto_id))
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    // Motorcycle and all its history are gone.
    let counts: [(&str, i64); 4] = [
        (
            "motorcycles",
            scalar_count(
                &pool,
                "SELECT COUNT(*) FROM motorcycles WHERE id = ?",
                moto_id,
            )
            .await,
        ),
        (
            "maintenanceRecords",
            scalar_count(
                &pool,
                "SELECT COUNT(*) FROM maintenanceRecords WHERE motorcycleId = ?",
                moto_id,
            )
            .await,
        ),
        (
            "issues",
            scalar_count(
                &pool,
                "SELECT COUNT(*) FROM issues WHERE motorcycleId = ?",
                moto_id,
            )
            .await,
        ),
        (
            "locationRecords",
            scalar_count(
                &pool,
                "SELECT COUNT(*) FROM locationRecords WHERE motorcycleId = ?",
                moto_id,
            )
            .await,
        ),
    ];
    for (table, count) in counts {
        assert_eq!(count, 0, "expected no rows left in {table}");
    }
}

async fn scalar_count(pool: &sqlx::SqlitePool, sql: &'static str, moto_id: i64) -> i64 {
    sqlx::query(sql)
        .bind(moto_id)
        .fetch_one(pool)
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
async fn test_motorcycle_deletion_file_cleanup() {
    let (app, pool, token) = setup_test_app().await;

    // 1. Create a dummy image file
    tokio::fs::create_dir_all("./test_data/images")
        .await
        .unwrap();
    tokio::fs::create_dir_all("./cache/resized").await.unwrap();

    let filename = "test_bike.webp";
    tokio::fs::write("./test_data/images/test_bike.webp", b"original")
        .await
        .unwrap();
    tokio::fs::write("./cache/resized/test_bike_400x400.webp", b"resized")
        .await
        .unwrap();

    // 2. Seed motorcycle with that image
    let moto_id = sqlx::query(
        "INSERT INTO motorcycles (make, model, userId, initialOdo, image) VALUES (?, ?, ?, ?, ?)",
    )
    .bind("Suzuki")
    .bind("DR650")
    .bind(1)
    .bind(10000)
    .bind(filename)
    .execute(&pool)
    .await
    .unwrap()
    .last_insert_rowid();

    // 3. Delete motorcycle
    let response = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/motorcycles/{}", moto_id))
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    // 4. Verify files are gone
    assert!(!std::path::Path::new("./test_data/images/test_bike.webp").exists());
    assert!(!std::path::Path::new("./cache/resized/test_bike_400x400.webp").exists());

    // Cleanup
    let _ = tokio::fs::remove_dir_all("./test_data").await;
    let _ = tokio::fs::remove_dir_all("./cache").await;
}
#[tokio::test]
async fn test_issue_lifecycle() {
    let (app, pool, token) = setup_test_app().await;

    // 1. Seed a motorcycle
    let moto_id = sqlx::query(
        "INSERT INTO motorcycles (make, model, userId, initialOdo) VALUES (?, ?, ?, ?)",
    )
    .bind("Honda")
    .bind("CB500X")
    .bind(1)
    .bind(5000)
    .execute(&pool)
    .await
    .unwrap()
    .last_insert_rowid();

    // 2. Create an issue
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/motorcycles/{}/issues", moto_id))
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "odo": 5100,
                        "title": "Strange engine noise",
                        "description": "Strange noise from engine",
                        "priority": "high"
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::CREATED);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    let issue_id = body["issue"]["id"].as_i64().unwrap();

    // 3. List issues
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/motorcycles/{}/issues", moto_id))
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["issues"].as_array().unwrap().len(), 1);

    // 4. Update issue
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/motorcycles/{}/issues/{}", moto_id, issue_id))
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "status": "in_progress"
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    // 5. Delete issue
    let response = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/motorcycles/{}/issues/{}", moto_id, issue_id))
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_maintenance_lifecycle() {
    let (app, pool, token) = setup_test_app().await;

    // 1. Seed a motorcycle
    let moto_id = sqlx::query(
        "INSERT INTO motorcycles (make, model, userId, initialOdo) VALUES (?, ?, ?, ?)",
    )
    .bind("Yamaha")
    .bind("MT-07")
    .bind(1)
    .bind(2000)
    .execute(&pool)
    .await
    .unwrap()
    .last_insert_rowid();

    // 2. Create a maintenance record
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/motorcycles/{}/maintenance", moto_id))
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "date": "2026-03-14",
                        "odo": 2500,
                        "type": "oil_change",
                        "description": "Regular maintenance"
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::CREATED);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    let mid = body["maintenanceRecord"]["id"].as_i64().unwrap();

    // 3. List maintenance records
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/motorcycles/{}/maintenance", moto_id))
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["maintenanceRecords"].as_array().unwrap().len(), 1);

    // 4. Update maintenance record
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/motorcycles/{}/maintenance/{}", moto_id, mid))
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "description": "Oil and filter change"
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    // 5. Delete maintenance record
    let response = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/motorcycles/{}/maintenance/{}", moto_id, mid))
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_get_motorcycle_not_found() {
    let (app, _, token) = setup_test_app().await;

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/motorcycles/999")
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_get_home_data() {
    let (app, pool, token) = setup_test_app().await;

    // 1. Seed data
    let moto_id = sqlx::query(
        "INSERT INTO motorcycles (make, model, userId, initialOdo, firstRegistration) VALUES (?, ?, ?, ?, ?)",
    )
    .bind("Ducati")
    .bind("Monster")
    .bind(1)
    .bind(1000)
    .bind("2020-01-01")
    .execute(&pool)
    .await
    .unwrap()
    .last_insert_rowid();

    // Add an inspection record
    sqlx::query(
        "INSERT INTO maintenanceRecords (motorcycleId, date, odo, type, description) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(moto_id)
    .bind("2024-03-01")
    .bind(2500)
    .bind("inspection")
    .bind("Regular MFK")
    .execute(&pool)
    .await
    .unwrap();

    // Add an issue
    sqlx::query(
        "INSERT INTO issues (motorcycleId, date, odo, title, description, priority, status) VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(moto_id)
    .bind("2026-03-10")
    .bind(3000)
    .bind("Tire low pressure")
    .bind("Tire low pressure")
    .bind("medium")
    .bind("open")
    .execute(&pool)
    .await
    .unwrap();

    // Add a motorcycle without any maintenance entries
    sqlx::query(
        "INSERT INTO motorcycles (make, model, userId, initialOdo, firstRegistration) VALUES (?, ?, ?, ?, ?)",
    )
    .bind("Yamaha")
    .bind("Tenere")
    .bind(1)
    .bind(500)
    .bind("2022-05-01")
    .execute(&pool)
    .await
    .unwrap();

    // 2. Fetch home data
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/home")
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();

    assert!(body["motorcycles"].is_array());
    let motos = body["motorcycles"].as_array().unwrap();
    assert_eq!(motos.len(), 2);

    // Check Ducati (with inspection)
    let ducati = motos.iter().find(|m| m["make"] == "Ducati").unwrap();
    assert_eq!(ducati["make"], "Ducati");
    assert_eq!(ducati["numberOfIssues"], 1);
    assert_eq!(ducati["odometer"], 3000);
    assert!(ducati["nextInspection"].is_object());
    assert_eq!(ducati["nextInspection"]["dueDateISO"], "2027-03-01");

    // Check Yamaha (without inspection)
    let yamaha = motos.iter().find(|m| m["make"] == "Yamaha").unwrap();
    assert_eq!(yamaha["make"], "Yamaha");
    assert!(yamaha["nextInspection"].is_null());
}

#[tokio::test]
async fn test_home_data_location_logic() {
    let (app, pool, token) = setup_test_app().await;

    // 1. Seed base data
    let moto_id = sqlx::query(
        "INSERT INTO motorcycles (make, model, userId, initialOdo) VALUES (?, ?, ?, ?)",
    )
    .bind("BMW")
    .bind("R80GS")
    .bind(1)
    .bind(50000)
    .execute(&pool)
    .await
    .unwrap()
    .last_insert_rowid();

    // Garages are normal homes; workshops qualify only for an explicit
    // `location` record, not an ordinary service visit.
    let loc1_id = sqlx::query("INSERT INTO locations (name, type, userId) VALUES (?, ?, ?)")
        .bind("Location 1")
        .bind("storage")
        .bind(1)
        .execute(&pool)
        .await
        .unwrap()
        .last_insert_rowid();
    let loc2_id = sqlx::query("INSERT INTO locations (name, type, userId) VALUES (?, ?, ?)")
        .bind("Location 2")
        .bind("storage")
        .bind(1)
        .execute(&pool)
        .await
        .unwrap()
        .last_insert_rowid();
    let workshop_id = sqlx::query("INSERT INTO locations (name, type, userId) VALUES (?, ?, ?)")
        .bind("Workshop")
        .bind("maintenance_shop")
        .bind(1)
        .execute(&pool)
        .await
        .unwrap()
        .last_insert_rowid();

    // SCENARIO 1: Only maintenance record has location
    sqlx::query("INSERT INTO maintenanceRecords (motorcycleId, date, odo, type, locationId) VALUES (?, ?, ?, ?, ?)")
        .bind(moto_id).bind("2025-01-01").bind(51000).bind("oil_change").bind(loc1_id).execute(&pool).await.unwrap();

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/home")
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    let moto = &body["motorcycles"][0];
    assert_eq!(moto["currentLocationId"], loc1_id);
    assert_eq!(moto["currentLocationName"], "Location 1");

    // SCENARIO 2: Add a newer location record
    sqlx::query("INSERT INTO locationRecords (motorcycleId, locationId, date, odometer) VALUES (?, ?, ?, ?)")
        .bind(moto_id).bind(loc2_id).bind("2025-02-01").bind(52000).execute(&pool).await.unwrap();

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/home")
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    let moto = &body["motorcycles"][0];
    assert_eq!(moto["currentLocationId"], loc2_id);
    assert_eq!(moto["currentLocationName"], "Location 2");

    // SCENARIO 3: Add an even newer maintenance record with a different location
    sqlx::query("INSERT INTO maintenanceRecords (motorcycleId, date, odo, type, locationId) VALUES (?, ?, ?, ?, ?)")
        .bind(moto_id).bind("2025-03-01").bind(53000).bind("tire").bind(loc1_id).execute(&pool).await.unwrap();

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/home")
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    let moto = &body["motorcycles"][0];
    assert_eq!(moto["currentLocationId"], loc1_id);
    assert_eq!(moto["currentLocationName"], "Location 1");

    // SCENARIO 4: A service visit at a workshop does not move the bike.
    sqlx::query("INSERT INTO maintenanceRecords (motorcycleId, date, odo, type, locationId) VALUES (?, ?, ?, ?, ?)")
        .bind(moto_id).bind("2025-04-01").bind(54000).bind("service").bind(workshop_id).execute(&pool).await.unwrap();

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/home")
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    let moto = &body["motorcycles"][0];
    assert_eq!(moto["currentLocationId"], loc1_id);
    assert_eq!(moto["currentLocationName"], "Location 1");

    // SCENARIO 5: An explicit location change may move the bike to a workshop.
    sqlx::query("INSERT INTO maintenanceRecords (motorcycleId, date, odo, type, locationId) VALUES (?, ?, ?, ?, ?)")
        .bind(moto_id).bind("2025-05-01").bind(55000).bind("location").bind(workshop_id).execute(&pool).await.unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/home")
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    let moto = &body["motorcycles"][0];
    assert_eq!(moto["currentLocationId"], workshop_id);
    assert_eq!(moto["currentLocationName"], "Workshop");
}

#[tokio::test]
async fn test_maintenance_filtering() {
    let (app, pool, token) = setup_test_app().await;

    // 1. Seed a motorcycle
    let moto_id = sqlx::query(
        "INSERT INTO motorcycles (make, model, userId, initialOdo) VALUES (?, ?, ?, ?)",
    )
    .bind("Kawasaki")
    .bind("Z900RS")
    .bind(1)
    .bind(0)
    .execute(&pool)
    .await
    .unwrap()
    .last_insert_rowid();

    // 2. Seed maintenance records of different types
    let types = ["oil", "tire", "fuel", "general"];
    for (i, t) in types.iter().enumerate() {
        sqlx::query(
            "INSERT INTO maintenanceRecords (motorcycleId, date, odo, type) VALUES (?, ?, ?, ?)",
        )
        .bind(moto_id)
        .bind(format!("2025-01-0{}", i + 1))
        .bind(((i + 1) * 100) as i64)
        .bind(t)
        .execute(&pool)
        .await
        .unwrap();
    }

    // 3. Test unfiltered
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/motorcycles/{}/maintenance", moto_id))
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["maintenanceRecords"].as_array().unwrap().len(), 4);

    // 4. Test filtering by single type (oil)
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/motorcycles/{}/maintenance?types=oil",
                    moto_id
                ))
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    let records = body["maintenanceRecords"].as_array().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["type"], "oil");

    // 5. Test filtering by multiple types (tire, fuel)
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/motorcycles/{}/maintenance?types=tire,fuel",
                    moto_id
                ))
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    let records = body["maintenanceRecords"].as_array().unwrap();
    assert_eq!(records.len(), 2);
    let record_types: Vec<_> = records
        .iter()
        .map(|r| r["type"].as_str().unwrap())
        .collect();
    assert!(record_types.contains(&"tire"));
    assert!(record_types.contains(&"fuel"));

    // 6. Test filtering with empty types list
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!("/api/motorcycles/{}/maintenance?types=", moto_id))
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["maintenanceRecords"].as_array().unwrap().len(), 4);
}

fn multipart_field(boundary: &str, name: &str, value: &str) -> String {
    format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
}

/// Every field on the edit screen must round-trip: values save, empty fields
/// clear (multipart can't send null), absent fields keep their value, and the
/// webapp's legacy "vehicleIdNr" key still reaches the vehicleNr column.
#[tokio::test]
async fn test_update_motorcycle_saves_all_fields() {
    let (app, pool, token) = setup_test_app().await;

    let series_id =
        sqlx::query("SELECT id FROM modelSeries WHERE name = 'K569 (K 75, K 75 c, K 75 s, K 75 RT)' AND userId IS NULL")
            .fetch_one(&pool)
            .await
            .unwrap()
            .get::<i64, _>("id");

    let moto_id = sqlx::query(
        "INSERT INTO motorcycles \
         (make, model, userId, initialOdo, vehicleNr, purchasePrice, normalizedPurchasePrice, \
          currencyCode, status, isVeteran, seriesId, numberPlate, fuelTankSize) \
         VALUES ('BMW', 'K75S', 1, 1000, 'OLD-NR', 5000, 5000, 'CHF', 'sold', 1, ?, 'ZH 1', 21)",
    )
    .bind(series_id)
    .execute(&pool)
    .await
    .unwrap()
    .last_insert_rowid();

    // Full edit: change values, clear others, set status back to active, and use
    // the legacy vehicleIdNr field name the webapp posted historically.
    let boundary = "moto-update-boundary";
    let mut body = String::new();
    for (name, value) in [
        ("make", "BMW"),
        ("model", "K 75 S"),
        ("fabricationDate", "07/1986"),
        ("vin", "0103596"),
        ("vehicleIdNr", "010 359 6"),
        ("numberPlate", ""),             // clear
        ("purchasePrice", ""),           // clear
        ("normalizedPurchasePrice", ""), // clear (webapp action mirrors this)
        ("fuelTankSize", "22.5"),
        ("status", "active"),
        ("isVeteran", "true"),
        ("seriesId", ""), // clear
        ("initialOdo", "1200"),
    ] {
        body.push_str(&multipart_field(boundary, name, value));
    }
    body.push_str(&format!("--{boundary}--\r\n"));

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/motorcycles/{moto_id}"))
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    let m = &json["motorcycle"];
    assert_eq!(m["model"], "K 75 S");
    assert_eq!(m["fabricationDate"], "07/1986");
    assert_eq!(m["vin"], "0103596");
    assert_eq!(
        m["vehicleNr"], "010 359 6",
        "legacy vehicleIdNr key must save"
    );
    assert!(m["numberPlate"].is_null(), "empty field must clear: {m}");
    assert!(m["purchasePrice"].is_null(), "empty field must clear: {m}");
    assert!(m["normalizedPurchasePrice"].is_null(), "{m}");
    assert_eq!(m["fuelTankSize"], 22.5);
    assert_eq!(m["status"], "active", "status change must save");
    assert!(m["isArchived"].is_null(), "isArchived removed from the API");
    assert_eq!(m["isVeteran"], true);
    assert!(m["seriesId"].is_null(), "empty seriesId must clear: {m}");
    assert_eq!(m["initialOdo"], 1200);
    assert_eq!(m["currencyCode"], "CHF", "absent field must keep its value");

    // Partial edit: absent fields keep their values.
    let mut body = String::new();
    for (name, value) in [("make", "BMW"), ("model", "K 75 S Sport")] {
        body.push_str(&multipart_field(boundary, name, value));
    }
    body.push_str(&format!("--{boundary}--\r\n"));
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/motorcycles/{moto_id}"))
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    let m = &json["motorcycle"];
    assert_eq!(m["model"], "K 75 S Sport");
    assert_eq!(m["vehicleNr"], "010 359 6");
    assert_eq!(m["fuelTankSize"], 22.5);
    assert_eq!(m["isVeteran"], true);
}

/// Per-wheel brake types save via multipart, clear on empty, and keep their
/// value when the field is absent (mirrors hasSidecar/seriesId semantics).
#[tokio::test]
async fn test_update_motorcycle_brake_types() {
    let (app, pool, token) = setup_test_app().await;

    let moto_id = sqlx::query(
        "INSERT INTO motorcycles (make, model, userId, initialOdo) VALUES ('BMW', 'R80', 1, 1000)",
    )
    .execute(&pool)
    .await
    .unwrap()
    .last_insert_rowid();

    let boundary = "brake-boundary";
    let put = |fields: Vec<(&'static str, &'static str)>| {
        let app = app.clone();
        let token = token.clone();
        async move {
            let mut body = String::new();
            for (name, value) in fields {
                body.push_str(&multipart_field(boundary, name, value));
            }
            body.push_str(&format!("--{boundary}--\r\n"));
            let response = app
                .oneshot(
                    Request::builder()
                        .method("PUT")
                        .uri(format!("/api/motorcycles/{moto_id}"))
                        .header(header::AUTHORIZATION, format!("Bearer {}", token))
                        .header(
                            header::CONTENT_TYPE,
                            format!("multipart/form-data; boundary={boundary}"),
                        )
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        }
    };

    // Set all three brakes plus the drivetrain.
    let json = put(vec![
        ("make", "BMW"),
        ("model", "R80"),
        ("frontBrakeType", "disc"),
        ("rearBrakeType", "drum"),
        ("sidecarBrakeType", "disc"),
        ("driveType", "shaft"),
    ])
    .await;
    let m = &json["motorcycle"];
    assert_eq!(m["frontBrakeType"], "disc");
    assert_eq!(m["rearBrakeType"], "drum");
    assert_eq!(m["sidecarBrakeType"], "disc");
    assert_eq!(m["driveType"], "shaft");

    // Clear rear (empty), leave front/sidecar/driveType absent → keep values.
    let json = put(vec![
        ("make", "BMW"),
        ("model", "R80"),
        ("rearBrakeType", ""),
    ])
    .await;
    let m = &json["motorcycle"];
    assert_eq!(m["frontBrakeType"], "disc", "absent field keeps value: {m}");
    assert!(m["rearBrakeType"].is_null(), "empty field clears: {m}");
    assert_eq!(
        m["sidecarBrakeType"], "disc",
        "absent field keeps value: {m}"
    );
    assert_eq!(m["driveType"], "shaft", "absent field keeps value: {m}");
}

/// Status + sale details round-trip via multipart.
#[tokio::test]
async fn test_update_motorcycle_status_and_sale() {
    let (app, pool, token) = setup_test_app().await;
    let moto_id = sqlx::query(
        "INSERT INTO motorcycles (make, model, userId, initialOdo) VALUES ('BMW', 'R80', 1, 1000)",
    )
    .execute(&pool)
    .await
    .unwrap()
    .last_insert_rowid();

    let boundary = "sale-boundary";
    let put = |fields: Vec<(&'static str, &'static str)>| {
        let app = app.clone();
        let token = token.clone();
        async move {
            let mut body = String::new();
            for (name, value) in fields {
                body.push_str(&multipart_field(boundary, name, value));
            }
            body.push_str(&format!("--{boundary}--\r\n"));
            let response = app
                .oneshot(
                    Request::builder()
                        .method("PUT")
                        .uri(format!("/api/motorcycles/{moto_id}"))
                        .header(header::AUTHORIZATION, format!("Bearer {}", token))
                        .header(
                            header::CONTENT_TYPE,
                            format!("multipart/form-data; boundary={boundary}"),
                        )
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        }
    };

    let json = put(vec![
        ("make", "BMW"),
        ("model", "R80"),
        ("status", "sold"),
        ("soldDate", "2026-06-01"),
        ("salePrice", "4200"),
        ("saleCurrencyCode", "CHF"),
        ("buyerName", "Hans Muster"),
        ("saleOdo", "48250"),
    ])
    .await;
    let m = &json["motorcycle"];
    assert_eq!(m["status"], "sold");
    assert_eq!(m["saleOdo"], 48250);
    assert!(
        m["isArchived"].is_null(),
        "isArchived removed from the API: {m}"
    );
    assert_eq!(m["soldDate"], "2026-06-01");
    assert_eq!(m["salePrice"], 4200.0);
    assert_eq!(m["saleCurrencyCode"], "CHF");
    assert_eq!(m["buyerName"], "Hans Muster");

    // Old clients don't send saleOdo: the stored value is kept.
    let json = put(vec![("make", "BMW"), ("model", "R80"), ("status", "sold")]).await;
    assert_eq!(json["motorcycle"]["saleOdo"], 48250);

    // An empty value clears it.
    let json = put(vec![("make", "BMW"), ("model", "R80"), ("saleOdo", "")]).await;
    assert!(json["motorcycle"]["saleOdo"].is_null());

    // Back to active.
    let json = put(vec![
        ("make", "BMW"),
        ("model", "R80"),
        ("status", "active"),
    ])
    .await;
    let m = &json["motorcycle"];
    assert_eq!(m["status"], "active");
}

/// A sold bike is still returned by /home (for the "show sold" toggle) but no
/// longer counts toward active issues, and surfaces no attention items.
#[tokio::test]
async fn test_home_excludes_sold_bike_from_active_counts() {
    let (app, pool, token) = setup_test_app().await;
    let moto_id = sqlx::query(
        "INSERT INTO motorcycles (make, model, userId, initialOdo) VALUES ('BMW', 'R80', 1, 1000)",
    )
    .execute(&pool)
    .await
    .unwrap()
    .last_insert_rowid();
    sqlx::query("INSERT INTO issues (motorcycleId, odo, title, status) VALUES (?, ?, ?, 'open')")
        .bind(moto_id)
        .bind(1200)
        .bind("Oil leak")
        .execute(&pool)
        .await
        .unwrap();

    let home = |app: axum::Router, token: String| async move {
        let r = app
            .oneshot(
                Request::builder()
                    .uri("/api/home")
                    .header(header::AUTHORIZATION, format!("Bearer {}", token))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(r.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice::<Value>(&bytes).unwrap()
    };

    // Active: the issue counts and the bike is on the dashboard.
    let body = home(app.clone(), token.clone()).await;
    assert_eq!(body["stats"]["totalActiveIssues"], 1);
    assert_eq!(body["stats"]["totalMotorcycles"], 1);

    // Sell it.
    sqlx::query("UPDATE motorcycles SET status = 'sold' WHERE id = ?")
        .bind(moto_id)
        .execute(&pool)
        .await
        .unwrap();

    let body = home(app.clone(), token.clone()).await;
    assert_eq!(
        body["stats"]["totalActiveIssues"], 0,
        "sold issue not active"
    );
    assert_eq!(
        body["stats"]["totalMotorcycles"], 0,
        "sold not in active fleet"
    );
    // Still returned so the web client can show it behind a toggle, but with no attention.
    let cards = body["motorcycles"].as_array().unwrap();
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0]["status"], "sold");
    assert_eq!(cards[0]["numberOfIssues"], 0);
    assert_eq!(cards[0]["hasOverdueMaintenance"], false);
}

/// The sale odometer is validated and counts as the bike's latest reading.
#[tokio::test]
async fn test_sale_odo_validation_and_latest_odo() {
    let (app, pool, token) = setup_test_app().await;
    let moto_id = sqlx::query(
        "INSERT INTO motorcycles (make, model, userId, initialOdo) VALUES ('BMW', 'R80', 1, 1000)",
    )
    .execute(&pool)
    .await
    .unwrap()
    .last_insert_rowid();
    sqlx::query(
        "INSERT INTO maintenanceRecords (date, odo, motorcycleId, type) VALUES ('2026-01-01', 2000, ?, 'service')",
    )
    .bind(moto_id)
    .execute(&pool)
    .await
    .unwrap();

    let boundary = "sale-odo-boundary";
    let put = |sale_odo: &'static str| {
        let app = app.clone();
        let token = token.clone();
        async move {
            let mut body = String::new();
            for (name, value) in [
                ("make", "BMW"),
                ("model", "R80"),
                ("status", "sold"),
                ("saleOdo", sale_odo),
            ] {
                body.push_str(&multipart_field(boundary, name, value));
            }
            body.push_str(&format!("--{boundary}--\r\n"));
            app.oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/motorcycles/{moto_id}"))
                    .header(header::AUTHORIZATION, format!("Bearer {}", token))
                    .header(
                        header::CONTENT_TYPE,
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
        }
    };

    assert_eq!(put("-5").await, StatusCode::BAD_REQUEST);
    assert_eq!(put("2500").await, StatusCode::OK);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/motorcycles")
                .header(header::AUTHORIZATION, format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    let m = &json["motorcycles"][0];
    assert_eq!(m["saleOdo"], 2500);
    assert_eq!(m["latestOdo"], 2500);
}

// Regression: `?width=` on a tall, thin image used to *enlarge* it keeping the
// aspect ratio (1×8000 → 2048×16 384 000), so one tiny upload plus one public
// GET could exhaust the server's memory. Resizing must only ever shrink.
#[tokio::test]
async fn image_resize_never_enlarges_a_thin_image() {
    let (app, _pool, _token) = setup_test_app().await;
    tokio::fs::create_dir_all("./test_data/images")
        .await
        .unwrap();
    tokio::fs::create_dir_all("./cache/resized").await.unwrap();

    let mut png = std::io::Cursor::new(Vec::new());
    image::GrayImage::new(1, 8000)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    tokio::fs::write("./test_data/images/thin_resize_test.png", png.into_inner())
        .await
        .unwrap();
    let _ = tokio::fs::remove_file("./cache/resized/thin_resize_test_2048x0.png").await;

    let response = app
        .oneshot(
            Request::builder()
                .uri("/images/thin_resize_test.png?width=2048")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::X_CONTENT_TYPE_OPTIONS],
        "nosniff"
    );
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let out = image::load_from_memory(&bytes).unwrap();
    assert_eq!((out.width(), out.height()), (1, 2048));

    let _ = tokio::fs::remove_file("./test_data/images/thin_resize_test.png").await;
    let _ = tokio::fs::remove_file("./cache/resized/thin_resize_test_2048x0.png").await;
}
