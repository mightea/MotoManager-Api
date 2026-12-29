pub mod auth;
pub mod backup;
pub mod config;
pub mod currency_rates;
pub mod error;
pub mod firmware_signature;
pub mod fleet_analysis;
pub mod handlers;
pub mod image_limits;
pub mod map_analysis;
pub mod markup;
pub mod mcp;
pub mod models;
pub mod oauth;
pub mod ocr;
pub mod pdfium_lib;
pub mod rate_limit;

use axum::{
    extract::DefaultBodyLimit,
    http::{HeaderName, HeaderValue, Method},
    routing::{delete, get, post, put},
    Json, Router,
};
use serde_json::json;
use sqlx::SqlitePool;
use std::sync::Arc;
use tower_governor::{governor::GovernorConfigBuilder, GovernorLayer};
use tower_http::cors::{AllowOrigin, CorsLayer};
use webauthn_rs::Webauthn;

use config::Config;

#[derive(Clone)]
pub struct AppState {
    pub pool: SqlitePool,
    pub config: Config,
    pub webauthn: Arc<Webauthn>,
    /// Guards backup runs so scheduled and manual backups never overlap.
    pub backup_lock: backup::BackupGuard,
}

impl axum::extract::FromRef<AppState> for SqlitePool {
    fn from_ref(state: &AppState) -> Self {
        state.pool.clone()
    }
}

impl axum::extract::FromRef<AppState> for Config {
    fn from_ref(state: &AppState) -> Self {
        state.config.clone()
    }
}

impl axum::extract::FromRef<AppState> for Arc<Webauthn> {
    fn from_ref(state: &AppState) -> Self {
        state.webauthn.clone()
    }
}

impl axum::extract::FromRef<AppState> for backup::BackupGuard {
    fn from_ref(state: &AppState) -> Self {
        state.backup_lock.clone()
    }
}

/// Make ring the process-wide rustls crypto provider. Idempotent: a second
/// call (e.g. from a test or a client builder) is a no-op, and a provider
/// installed by someone else is left alone.
pub fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Body-size cap for the multipart upload routes (motorcycle images, documents).
/// Axum's default is 2 MB, which silently 413s ordinary phone photos; everything
/// else keeps the small default so JSON endpoints can't be used to buffer megabytes.
const UPLOAD_BODY_LIMIT: usize = 30 * 1024 * 1024;

/// Machine-readable compatibility boundary for the independently deployed
/// web, iOS, and API projects. Keeping this embedded makes an invalid document
/// a test/startup failure rather than a broken production link.
pub fn openapi_document() -> serde_json::Value {
    let mut document: serde_json::Value = serde_json::from_str(include_str!("../openapi.json"))
        .expect("embedded OpenAPI document must be valid JSON");
    // `info.version` is derived from the crate version rather than maintained by
    // hand: release-please bumps Cargo.toml only, so a literal here silently
    // drifts one release behind — and trips the contract test below — on every
    // release. The value in openapi.json is therefore only a placeholder.
    document["info"]["version"] = serde_json::Value::String(env!("CARGO_PKG_VERSION").to_string());
    document
}

pub fn build_app(state: AppState) -> Router {
    let app_version = state.config.app_version.clone();

    let router = Router::new()
        .route(
            "/api/health",
            get(move || async move { Json(json!({ "status": "ok", "version": app_version })) }),
        )
        .route(
            "/api/openapi.json",
            get(|| async { Json(openapi_document()) }),
        )
        .route("/api/auth/status", get(handlers::auth::status))
        .route("/api/auth/logout", post(handlers::auth::logout))
        .route("/api/auth/me", get(handlers::auth::me))
        .route(
            "/api/auth/passkey/register-options",
            get(handlers::passkey::register_options),
        )
        .route(
            "/api/motorcycles",
            get(handlers::motorcycles::list_motorcycles)
                .post(handlers::motorcycles::create_motorcycle)
                .layer(DefaultBodyLimit::max(UPLOAD_BODY_LIMIT)),
        )
        .route(
            "/api/motorcycles/{id}",
            get(handlers::motorcycles::get_motorcycle)
                .put(handlers::motorcycles::update_motorcycle)
                .delete(handlers::motorcycles::delete_motorcycle)
                .layer(DefaultBodyLimit::max(UPLOAD_BODY_LIMIT)),
        )
        .route(
            "/api/motorcycles/{id}/issues",
            get(handlers::issues::list_issues).post(handlers::issues::create_issue),
        )
        .route(
            "/api/motorcycles/{id}/issues/{issue_id}",
            put(handlers::issues::update_issue).delete(handlers::issues::delete_issue),
        )
        .route(
            "/api/motorcycles/{id}/maintenance",
            get(handlers::maintenance::list_maintenance)
                .post(handlers::maintenance::create_maintenance),
        )
        .route(
            "/api/motorcycles/{id}/maintenance/{mid}",
            put(handlers::maintenance::update_maintenance)
                .delete(handlers::maintenance::delete_maintenance),
        )
        .route(
            "/api/motorcycles/{id}/previous-owners",
            get(handlers::previous_owners::list_previous_owners)
                .post(handlers::previous_owners::create_previous_owner),
        )
        .route(
            "/api/motorcycles/{id}/previous-owners/order",
            put(handlers::previous_owners::reorder_previous_owners),
        )
        .route(
            "/api/motorcycles/{id}/previous-owners/{oid}",
            put(handlers::previous_owners::update_previous_owner)
                .delete(handlers::previous_owners::delete_previous_owner),
        )
        .route(
            "/api/motorcycles/{id}/odometer-unit",
            put(handlers::odometer_unit::set_odometer_unit),
        )
        .route(
            "/api/motorcycles/{id}/odometer-changes",
            get(handlers::odometer_changes::list_odometer_changes)
                .post(handlers::odometer_changes::create_odometer_change),
        )
        .route(
            "/api/motorcycles/{id}/odometer-changes/{cid}",
            put(handlers::odometer_changes::update_odometer_change)
                .delete(handlers::odometer_changes::delete_odometer_change),
        )
        .route(
            "/api/motorcycles/{id}/battery",
            get(handlers::battery::get_motorcycle_battery),
        )
        .route(
            "/api/motorcycles/{id}/battery/firmware",
            put(handlers::battery::report_monitor_firmware),
        )
        .route(
            "/api/battery-monitors",
            get(handlers::battery::list_battery_monitors),
        )
        .route(
            "/api/battery-monitors/{id}",
            put(handlers::battery::update_battery_monitor)
                .delete(handlers::battery::delete_battery_monitor),
        )
        .route(
            "/api/battery-firmware",
            get(handlers::battery_firmware::list_battery_firmware)
                .post(handlers::battery_firmware::upload_battery_firmware)
                .layer(DefaultBodyLimit::max(
                    handlers::battery_firmware::MAX_FIRMWARE_BYTES,
                )),
        )
        .route(
            "/api/battery-firmware/{id}",
            put(handlers::battery_firmware::update_battery_firmware)
                .delete(handlers::battery_firmware::delete_battery_firmware),
        )
        .route(
            "/api/battery-firmware/installations",
            get(handlers::battery_firmware::list_firmware_installations),
        )
        .route(
            "/api/battery-firmware/uploads",
            post(handlers::battery_firmware::upload_with_permit).layer(DefaultBodyLimit::max(
                handlers::battery_firmware::MAX_FIRMWARE_BYTES,
            )),
        )
        .route(
            "/api/battery-firmware/{id}/download",
            get(handlers::battery_firmware::download_battery_firmware),
        )
        .route(
            "/api/settings/telemetry-tokens",
            get(handlers::battery::list_telemetry_tokens)
                .post(handlers::battery::create_telemetry_token),
        )
        .route(
            "/api/settings/telemetry-tokens/{id}",
            delete(handlers::battery::revoke_telemetry_token),
        )
        .route(
            "/api/motorcycles/{id}/torque-specs",
            get(handlers::torque_specs::list_torque_specs)
                .post(handlers::torque_specs::create_torque_spec),
        )
        .route(
            "/api/motorcycles/{id}/torque-specs/import",
            post(handlers::torque_specs::import_torque_specs),
        )
        .route(
            "/api/motorcycles/{id}/torque-specs/import-catalog",
            post(handlers::catalog_torque_specs::import_catalog_torque_specs),
        )
        .route(
            "/api/motorcycles/{id}/torque-specs/share-catalog",
            post(handlers::catalog_torque_specs::share_torque_specs_to_catalog),
        )
        .route(
            "/api/motorcycles/{id}/torque-specs/{tid}",
            put(handlers::torque_specs::update_torque_spec)
                .delete(handlers::torque_specs::delete_torque_spec),
        )
        .route(
            "/api/motorcycles/{id}/details",
            get(handlers::motorcycle_details::list_details)
                .post(handlers::motorcycle_details::create_detail),
        )
        .route(
            "/api/motorcycles/{id}/details/{did}",
            put(handlers::motorcycle_details::update_detail)
                .delete(handlers::motorcycle_details::delete_detail),
        )
        .route(
            "/api/motorcycles/{id}/tire-pressure",
            get(handlers::tire_pressure::get_tire_pressure)
                .put(handlers::tire_pressure::upsert_tire_pressure)
                .delete(handlers::tire_pressure::delete_tire_pressure),
        )
        .route(
            "/api/documents",
            get(handlers::documents::list_documents)
                .post(handlers::documents::create_document)
                .layer(DefaultBodyLimit::max(UPLOAD_BODY_LIMIT)),
        )
        .route(
            "/api/documents/{doc_id}",
            put(handlers::documents::update_document)
                .delete(handlers::documents::delete_document)
                .layer(DefaultBodyLimit::max(UPLOAD_BODY_LIMIT)),
        )
        .route(
            "/api/locations",
            get(handlers::locations::list_locations).post(handlers::locations::create_location),
        )
        .route(
            "/api/locations/merge",
            post(handlers::locations::merge_locations),
        )
        .route(
            "/api/locations/{lid}",
            put(handlers::locations::update_location).delete(handlers::locations::delete_location),
        )
        .route(
            "/api/expenses",
            get(handlers::expenses::list_expenses).post(handlers::expenses::create_expense),
        )
        .route(
            "/api/expenses/{id}",
            put(handlers::expenses::update_expense).delete(handlers::expenses::delete_expense),
        )
        .route(
            "/api/model-series",
            get(handlers::model_series::list_model_series)
                .post(handlers::model_series::create_model_series),
        )
        .route(
            "/api/model-series/{sid}",
            put(handlers::model_series::update_model_series)
                .delete(handlers::model_series::delete_model_series),
        )
        .route(
            "/api/model-series/{sid}/torque-specs",
            get(handlers::catalog_torque_specs::list_catalog_torque_specs)
                .delete(handlers::catalog_torque_specs::remove_catalog_contribution),
        )
        .route("/api/vin/decode", get(handlers::model_series::decode_vin))
        .route(
            "/api/storage-locations",
            get(handlers::storage_locations::list_storage_locations)
                .post(handlers::storage_locations::create_storage_location),
        )
        .route(
            "/api/storage-locations/{id}",
            put(handlers::storage_locations::update_storage_location)
                .delete(handlers::storage_locations::delete_storage_location),
        )
        .route(
            "/api/parts",
            get(handlers::parts::list_parts).post(handlers::parts::create_part),
        )
        .route("/api/parts/public", get(handlers::parts::list_public_parts))
        .route(
            "/api/parts/{id}",
            put(handlers::parts::update_part).delete(handlers::parts::delete_part),
        )
        .route(
            "/api/parts/{id}/issues",
            get(handlers::issue_parts::list_part_issues),
        )
        .route(
            "/api/issue-parts",
            get(handlers::issue_parts::list_issue_parts),
        )
        .route(
            "/api/issues/{issue_id}/parts/{part_id}",
            put(handlers::issue_parts::link_issue_part)
                .delete(handlers::issue_parts::unlink_issue_part),
        )
        .route(
            "/api/parts/{id}/image",
            post(handlers::parts::upload_part_image)
                .delete(handlers::parts::delete_part_image)
                .layer(DefaultBodyLimit::max(UPLOAD_BODY_LIMIT)),
        )
        .route(
            "/api/parts/{id}/image-from-url",
            post(handlers::parts::import_part_image_from_url),
        )
        .route(
            "/api/part-imports/parse",
            post(handlers::part_import::parse_invoice)
                .layer(DefaultBodyLimit::max(UPLOAD_BODY_LIMIT)),
        )
        .route(
            "/api/part-imports/bmwbike/{part_number}",
            get(handlers::bmwbike::lookup_part),
        )
        .route(
            "/api/part-imports/boxxerparts/{article_no}",
            get(handlers::boxxerparts::lookup_product),
        )
        .route(
            "/api/part-stocks",
            get(handlers::parts::list_part_stocks).post(handlers::parts::create_part_stock),
        )
        .route(
            "/api/part-stocks/{id}",
            put(handlers::parts::update_part_stock).delete(handlers::parts::delete_part_stock),
        )
        .route(
            "/api/part-consumptions",
            get(handlers::parts::list_part_consumptions)
                .post(handlers::parts::create_part_consumption),
        )
        .route(
            "/api/part-consumptions/{id}",
            put(handlers::parts::update_part_consumption)
                .delete(handlers::parts::delete_part_consumption),
        )
        .route(
            "/api/settings",
            get(handlers::settings::get_settings).put(handlers::settings::update_settings),
        )
        .route(
            "/api/settings/authenticators",
            get(handlers::settings::get_authenticators),
        )
        .route(
            "/api/settings/authenticators/{id}",
            delete(handlers::settings::delete_authenticator),
        )
        .route(
            "/api/settings/change-password",
            post(handlers::settings::change_password),
        )
        .route(
            "/api/settings/api-tokens",
            get(handlers::api_tokens::list_api_tokens).post(handlers::api_tokens::create_api_token),
        )
        .route(
            "/api/settings/api-tokens/{id}",
            delete(handlers::api_tokens::revoke_api_token),
        )
        .route(
            "/api/settings/mcp-audit",
            get(handlers::api_tokens::list_mcp_audit),
        )
        // Consent exchange for the OAuth flow: the webapp's consent page reads
        // the client here and posts the user's decision (see `oauth`).
        .route(
            "/api/oauth/consent",
            get(oauth::authorize::consent_info).post(oauth::authorize::consent_decide),
        )
        .route(
            "/api/admin/users",
            get(handlers::admin::list_users).post(handlers::admin::create_user),
        )
        .route(
            "/api/admin/users/{uid}",
            put(handlers::admin::update_user).delete(handlers::admin::delete_user),
        )
        .route(
            "/api/admin/currencies",
            get(handlers::admin::list_currencies).post(handlers::admin::create_currency),
        )
        .route(
            "/api/admin/currencies/refresh",
            post(handlers::admin::refresh_currencies),
        )
        .route(
            "/api/admin/currencies/{cid}",
            put(handlers::admin::update_currency).delete(handlers::admin::delete_currency),
        )
        .route(
            "/api/admin/users/{uid}/impersonate",
            post(handlers::admin::impersonate_user),
        )
        .route(
            "/api/admin/regenerate-previews",
            post(handlers::admin::regenerate_previews),
        )
        .route(
            "/api/admin/backups",
            get(handlers::backups::list_backups).post(handlers::backups::create_backup),
        )
        .route(
            "/api/admin/backups/{id}",
            delete(handlers::backups::delete_backup),
        )
        .route(
            "/api/admin/backups/{id}/download",
            get(handlers::backups::download_backup),
        )
        .route(
            "/api/admin/app-upgrade",
            get(handlers::admin::get_app_upgrade).put(handlers::admin::update_app_upgrade),
        )
        .route(
            "/api/currencies",
            get(handlers::admin::list_currencies_public),
        )
        .route(
            "/api/app-upgrade",
            get(handlers::admin::get_app_upgrade_public),
        )
        .route("/api/stats", get(handlers::stats::get_stats))
        .route(
            "/api/stats/fleet",
            get(handlers::fleet_stats::get_fleet_stats),
        )
        .route("/api/map", get(handlers::map::get_map))
        .route("/api/home", get(handlers::home::get_home_data))
        .route("/images/{filename}", get(handlers::files::serve_image))
        .route(
            "/documents/{filename}",
            get(handlers::files::serve_document),
        )
        .route("/previews/{filename}", get(handlers::files::serve_preview));

    // Rate-limit the credential-guessing endpoints (login, register, passkey
    // verification). Argon2id already slows each guess; this caps flood attempts
    // per client IP; see `rate_limit` for how the IP is found behind the proxy
    // without trusting a client-written `X-Forwarded-For` (needs `ConnectInfo`,
    // wired up in `main`).
    let governor_conf = Arc::new(
        GovernorConfigBuilder::default()
            .per_second(2)
            .burst_size(15)
            .key_extractor(rate_limit::ProxyAwareIpKeyExtractor)
            .finish()
            .expect("valid governor config"),
    );
    let auth_routes = Router::new()
        .route("/api/auth/login", post(handlers::auth::login))
        .route("/api/auth/register", post(handlers::auth::register))
        .route(
            "/api/auth/passkey/register-verify",
            post(handlers::passkey::register_verify),
        )
        .route(
            "/api/auth/passkey/login-verify",
            post(handlers::passkey::login_verify),
        )
        // Unauthenticated and writes a challenge row per call.
        .route(
            "/api/auth/passkey/login-options",
            get(handlers::passkey::login_options),
        )
        .merge(oauth::public_routes())
        .layer(GovernorLayer::new(governor_conf));

    // Battery telemetry from relays. A relay posts every few minutes and in
    // short bursts while the engine runs; the limit only stops a runaway one.
    let telemetry_governor = Arc::new(
        GovernorConfigBuilder::default()
            .per_second(1)
            .burst_size(120)
            .key_extractor(rate_limit::ProxyAwareIpKeyExtractor)
            .finish()
            .expect("valid governor config"),
    );
    let telemetry_routes = Router::new()
        .route(
            "/api/telemetry/battery",
            post(handlers::battery::ingest_battery_readings),
        )
        .layer(GovernorLayer::new(telemetry_governor));

    // MCP endpoint: the token middleware runs before the protocol handler, so
    // an unauthenticated request never reaches the MCP layer (see `mcp`).
    let mcp_routes = Router::new()
        .route_service("/mcp", mcp::service(&state))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            mcp::auth::require_api_token,
        ));

    router
        .merge(auth_routes)
        .merge(telemetry_routes)
        .merge(mcp_routes)
        .merge(oauth::metadata_routes())
        .with_state(state)
}

/// Paths that browser-based MCP clients and OAuth flows fetch from origins
/// other than the webapp (MCP Inspector, claude.ai's discovery). They carry
/// no cookies and are either public metadata or bearer-authenticated, so
/// any origin may call them.
fn is_cross_origin_path(path: &str) -> bool {
    path == "/mcp" || path.starts_with("/oauth/") || path.starts_with("/.well-known/")
}

pub fn build_cors(origin: &str) -> CorsLayer {
    tracing::info!("Building CORS layer with allowed origin: {}", origin);
    let allowed_origin = origin
        .parse::<HeaderValue>()
        .unwrap_or_else(|_| HeaderValue::from_static("*"));

    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |request_origin, parts| {
            request_origin == allowed_origin || is_cross_origin_path(parts.uri.path())
        }))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            axum::http::header::CONTENT_TYPE,
            axum::http::header::AUTHORIZATION,
            HeaderName::from_static("mcp-protocol-version"),
            HeaderName::from_static("mcp-session-id"),
            HeaderName::from_static("mcp-method"),
        ])
        .expose_headers([
            HeaderName::from_static("mcp-session-id"),
            HeaderName::from_static("www-authenticate"),
        ])
}

#[cfg(test)]
mod contract_tests {
    use super::openapi_document;

    #[test]
    fn openapi_contract_is_valid_and_tracks_the_crate_version() {
        let document = openapi_document();

        assert_eq!(document["openapi"], "3.1.0");
        assert_eq!(document["info"]["version"], env!("CARGO_PKG_VERSION"));
        for path in [
            "/api/health",
            "/api/auth/status",
            "/api/auth/login",
            "/api/auth/register",
            "/api/auth/me",
            "/api/motorcycles/{id}/previous-owners",
            "/api/motorcycles/{id}/previous-owners/order",
        ] {
            assert!(document["paths"].get(path).is_some(), "missing {path}");
        }

        let previous_owner = &document["components"]["schemas"]["PreviousOwner"];
        assert_eq!(previous_owner["properties"]["sortOrder"]["type"], "integer");
        assert_eq!(
            previous_owner["properties"]["purchaseDate"]["type"],
            serde_json::json!(["string", "null"])
        );

        let update_request = &document["components"]["schemas"]["UpdatePreviousOwnerRequest"];
        assert!(update_request.get("required").is_none());
    }
}
