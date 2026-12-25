//! Battery telemetry from moto-monitor boards (migration 066).
//!
//! The board only broadcasts over Bluetooth. A relay that hears it (a Home
//! Assistant automation, the iOS app, an ESP32 gateway) posts decoded
//! readings to [`ingest_battery_readings`]; the clients read them back per
//! motorcycle. Relays decide how often to post: every few minutes while
//! parked, and at once when a flag or the crank minimum changes.

use std::collections::HashMap;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{Row, Sqlite, SqlitePool, Transaction};

use crate::{
    auth::{
        api_token::{hash_token, MAX_TOKEN_NAME_LEN},
        telemetry_token::{
            generate_telemetry_token, telemetry_display_prefix, TelemetrySender,
            MAX_ACTIVE_TELEMETRY_TOKENS_PER_USER,
        },
        AuthUser, NotImpersonated,
    },
    error::{AppError, AppResult},
    handlers::motorcycles::verify_motorcycle_ownership,
    models::{BatteryEvent, BatteryMonitor, BatteryReading, TelemetryToken},
};

const MAX_READINGS_PER_REQUEST: usize = 500;
const MAX_MONITORS_PER_USER: i64 = 50;
const MAX_IDENTIFIER_LEN: usize = 64;
const MAX_NAME_LEN: usize = 64;
/// A relay's clock may run ahead a little; anything further is set to now.
const MAX_CLOCK_SKEW_MINUTES: i64 = 10;
const SOURCES: [&str; 4] = ["homeAssistant", "ios", "gateway", "other"];
const BATTERY_TYPES: [&str; 3] = ["leadAcid", "agm", "lifepo4"];

const DEFAULT_HISTORY_DAYS: i64 = 30;
const MAX_HISTORY_DAYS: i64 = 730;
/// The history is averaged into about this many points, whatever the range.
const HISTORY_POINTS: i64 = 600;
const MAX_EVENTS: i64 = 200;
/// Several relays can hear the same broadcast and stamp it a few seconds
/// apart. A reading this close to a stored one that shows the same state is
/// the same measurement and is dropped; a change of state is always kept.
const DUPLICATE_WINDOW_SECONDS: i64 = 30;
/// After an engine start the board says "on a charger" until it recognises
/// the engine: from the rising voltage alone, up to two minutes long. A
/// charge that began this shortly before the engine ran was the alternator.
const ENGINE_START_WINDOW_SECONDS: i64 = 180;
const MAX_FIRMWARE_VERSION_LEN: usize = 32;
/// Identifier of the monitor made for a bike whose relay cannot name the
/// board (iOS hides Bluetooth addresses), followed by the motorcycle id.
const BIKE_IDENTIFIER_PREFIX: &str = "bike:";

fn timestamp(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Secs, true)
}

// MARK: Ingest

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IngestRequest {
    pub readings: Vec<IngestReading>,
}

/// One reading as a relay sends it. It names the board (`monitor`) or, if
/// the relay cannot, the bike it sits on (`motorcycleId`); `monitor` wins if
/// both are there. Everything else is optional so a relay can pass on
/// "unavailable" as `null`; a reading without a voltage is skipped. Numbers
/// are floats because Home Assistant templates give "85.0" for a percentage.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IngestReading {
    /// Stable id of the board: its Bluetooth address, or a name chosen in the relay.
    pub monitor: Option<String>,
    /// The bike the board is on, for relays that only know that.
    pub motorcycle_id: Option<i64>,
    pub name: Option<String>,
    pub firmware_version: Option<String>,
    /// RFC 3339; absent = now.
    pub recorded_at: Option<String>,
    pub voltage: Option<f64>,
    pub state_of_charge: Option<f64>,
    pub temperature: Option<f64>,
    pub crank_minimum: Option<f64>,
    pub is_running: Option<bool>,
    pub is_charging: Option<bool>,
    pub is_low: Option<bool>,
    pub is_cold: Option<bool>,
    pub is_overvoltage: Option<bool>,
    pub rssi: Option<f64>,
    pub source: Option<String>,
}

/// Which monitor a reading belongs to.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Target {
    Identifier(String),
    Motorcycle(i64),
}

/// A reading after validation.
struct Checked {
    target: Target,
    name: Option<String>,
    firmware_version: Option<String>,
    recorded_at: String,
    voltage: f64,
    state_of_charge: Option<i64>,
    temperature: Option<f64>,
    crank_minimum: Option<f64>,
    is_running: Option<bool>,
    is_charging: Option<bool>,
    is_low: Option<bool>,
    is_cold: Option<bool>,
    is_overvoltage: Option<bool>,
    rssi: Option<i64>,
    source: &'static str,
}

fn bad(index: usize, message: &str) -> AppError {
    AppError::BadRequest(format!("readings[{index}]: {message}"))
}

fn short_text(value: Option<String>, max: usize) -> Option<String> {
    value
        .map(|v| v.trim().chars().take(max).collect::<String>())
        .filter(|v| !v.is_empty())
}

/// Bluetooth addresses are compared upper-case; other ids are taken as given.
fn normalize_identifier(raw: &str) -> String {
    let trimmed = raw.trim();
    let is_mac = trimmed.len() == 17
        && trimmed.split(':').count() == 6
        && trimmed
            .split(':')
            .all(|part| part.len() == 2 && part.bytes().all(|b| b.is_ascii_hexdigit()));
    if is_mac {
        trimmed.to_ascii_uppercase()
    } else {
        trimmed.to_string()
    }
}

/// `Ok(None)` for a reading without a voltage (the board was unavailable).
fn check(index: usize, reading: IngestReading, now: DateTime<Utc>) -> AppResult<Option<Checked>> {
    let target = match (reading.monitor.as_deref(), reading.motorcycle_id) {
        (Some(monitor), _) => {
            let identifier = normalize_identifier(monitor);
            if identifier.is_empty() || identifier.chars().count() > MAX_IDENTIFIER_LEN {
                return Err(bad(
                    index,
                    &format!("monitor must be 1 to {MAX_IDENTIFIER_LEN} characters"),
                ));
            }
            Target::Identifier(identifier)
        }
        (None, Some(motorcycle_id)) => Target::Motorcycle(motorcycle_id),
        (None, None) => return Err(bad(index, "monitor or motorcycleId is required")),
    };
    let Some(voltage) = reading.voltage else {
        return Ok(None);
    };
    if !(0.0..=40.0).contains(&voltage) {
        return Err(bad(index, "voltage must be between 0 and 40"));
    }
    let state_of_charge = match reading.state_of_charge {
        None => None,
        Some(soc) if (0.0..=100.0).contains(&soc) => Some(soc.round() as i64),
        Some(_) => return Err(bad(index, "stateOfCharge must be between 0 and 100")),
    };
    if reading
        .temperature
        .is_some_and(|t| !(-60.0..=150.0).contains(&t))
    {
        return Err(bad(index, "temperature must be between -60 and 150"));
    }
    // The board sends 0 V until the first crank.
    let crank_minimum = match reading.crank_minimum {
        None => None,
        Some(v) if v <= 0.0 => None,
        Some(v) if v <= 40.0 => Some(v),
        Some(_) => return Err(bad(index, "crankMinimum must be between 0 and 40")),
    };
    let rssi = match reading.rssi {
        None => None,
        Some(v) if (-200.0..=50.0).contains(&v) => Some(v.round() as i64),
        Some(_) => return Err(bad(index, "rssi must be between -200 and 50")),
    };
    let source = match reading.source.as_deref() {
        None => "other",
        Some(s) => SOURCES
            .iter()
            .copied()
            .find(|known| *known == s)
            .ok_or_else(|| bad(index, "source must be homeAssistant, ios, gateway or other"))?,
    };
    let recorded_at = match reading.recorded_at.as_deref() {
        None => now,
        Some(text) => {
            let time = DateTime::parse_from_rfc3339(text)
                .map_err(|_| bad(index, "recordedAt must be an RFC 3339 timestamp"))?
                .with_timezone(&Utc);
            if time > now + Duration::minutes(MAX_CLOCK_SKEW_MINUTES) {
                now
            } else {
                time
            }
        }
    };

    Ok(Some(Checked {
        target,
        name: short_text(reading.name, MAX_NAME_LEN),
        firmware_version: short_text(reading.firmware_version, MAX_FIRMWARE_VERSION_LEN),
        recorded_at: timestamp(recorded_at),
        voltage,
        state_of_charge,
        temperature: reading.temperature,
        crank_minimum,
        is_running: reading.is_running,
        is_charging: reading.is_charging,
        is_low: reading.is_low,
        is_cold: reading.is_cold,
        is_overvoltage: reading.is_overvoltage,
        rssi,
        source,
    }))
}

/// On an external charger: charging while the engine is off. `None` if the
/// relay did not say.
fn on_charger(is_charging: Option<bool>, is_running: Option<bool>) -> Option<bool> {
    Some(is_charging? && !is_running.unwrap_or(false))
}

/// What changed from the previous reading to this one.
fn derive_events(previous: &BatteryReading, reading: &Checked) -> Vec<(&'static str, Option<f64>)> {
    let mut events = Vec::new();
    if let Some(minimum) = reading.crank_minimum {
        let changed = previous
            .crank_minimum
            .is_none_or(|before| (before - minimum).abs() > 0.0005);
        if changed {
            events.push(("crank", Some(minimum)));
        }
    }
    match (previous.is_running, reading.is_running) {
        (Some(false), Some(true)) => events.push(("rideStart", None)),
        (Some(true), Some(false)) => events.push(("rideEnd", None)),
        _ => {}
    }
    match (
        on_charger(previous.is_charging, previous.is_running),
        on_charger(reading.is_charging, reading.is_running),
    ) {
        (Some(false), Some(true)) => events.push(("chargeStart", None)),
        (Some(true), Some(false)) => events.push(("chargeEnd", None)),
        _ => {}
    }
    events
}

async fn find_or_create_monitor(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    target: &Target,
    name: Option<&str>,
    now: &str,
) -> AppResult<i64> {
    let (identifier, motorcycle_id) = match target {
        Target::Identifier(identifier) => (identifier.clone(), None),
        Target::Motorcycle(motorcycle_id) => {
            let owned: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM motorcycles WHERE id = ? AND userId = ?")
                    .bind(motorcycle_id)
                    .bind(user_id)
                    .fetch_one(&mut **tx)
                    .await?;
            if owned == 0 {
                return Err(AppError::NotFound("Motorcycle not found".to_string()));
            }
            // A board another relay reported by its address comes first.
            let assigned: Option<i64> = sqlx::query_scalar(
                "SELECT id FROM batteryMonitors WHERE userId = ? AND motorcycleId = ? \
                 ORDER BY identifier LIKE 'bike:%' ASC, lastSeenAt DESC, id DESC LIMIT 1",
            )
            .bind(user_id)
            .bind(motorcycle_id)
            .fetch_optional(&mut **tx)
            .await?;
            if let Some(id) = assigned {
                return Ok(id);
            }
            (
                format!("{BIKE_IDENTIFIER_PREFIX}{motorcycle_id}"),
                Some(*motorcycle_id),
            )
        }
    };

    let existing: Option<i64> =
        sqlx::query_scalar("SELECT id FROM batteryMonitors WHERE userId = ? AND identifier = ?")
            .bind(user_id)
            .bind(&identifier)
            .fetch_optional(&mut **tx)
            .await?;
    if let Some(id) = existing {
        return Ok(id);
    }

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM batteryMonitors WHERE userId = ?")
        .bind(user_id)
        .fetch_one(&mut **tx)
        .await?;
    if count >= MAX_MONITORS_PER_USER {
        return Err(AppError::Conflict(format!(
            "At most {MAX_MONITORS_PER_USER} battery monitors are allowed; delete one first"
        )));
    }

    let id = sqlx::query(
        "INSERT INTO batteryMonitors (userId, motorcycleId, identifier, name, createdAt, updatedAt) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(user_id)
    .bind(motorcycle_id)
    .bind(&identifier)
    .bind(name)
    .bind(now)
    .bind(now)
    .execute(&mut **tx)
    .await?
    .last_insert_rowid();
    tracing::info!("Battery monitor {} created for user {}", id, user_id);
    Ok(id)
}

/// Whether the monitor already has this measurement from another relay: a
/// reading within the window that shows the same state.
async fn is_duplicate(
    tx: &mut Transaction<'_, Sqlite>,
    monitor_id: i64,
    reading: &Checked,
) -> AppResult<bool> {
    let Ok(time) = DateTime::parse_from_rfc3339(&reading.recorded_at) else {
        return Ok(false);
    };
    let time = time.with_timezone(&Utc);
    let window = Duration::seconds(DUPLICATE_WINDOW_SECONDS);
    // A flag one relay does not know matches anything. The crank minimum
    // must match, or the crank of a start would be lost.
    let found: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM batteryReadings WHERE monitorId = ?1 AND recordedAt BETWEEN ?2 AND ?3 \
         AND (isRunning IS NULL OR ?4 IS NULL OR isRunning = ?4) \
         AND (isCharging IS NULL OR ?5 IS NULL OR isCharging = ?5) \
         AND (isLow IS NULL OR ?6 IS NULL OR isLow = ?6) \
         AND (isCold IS NULL OR ?7 IS NULL OR isCold = ?7) \
         AND (isOvervoltage IS NULL OR ?8 IS NULL OR isOvervoltage = ?8) \
         AND ABS(COALESCE(crankMinimum, 0) - ?9) < 0.0005 LIMIT 1",
    )
    .bind(monitor_id)
    .bind(timestamp(time - window))
    .bind(timestamp(time + window))
    .bind(reading.is_running)
    .bind(reading.is_charging)
    .bind(reading.is_low)
    .bind(reading.is_cold)
    .bind(reading.is_overvoltage)
    .bind(reading.crank_minimum.unwrap_or(0.0))
    .fetch_optional(&mut **tx)
    .await?;
    Ok(found.is_some())
}

/// The first free second from the reading's own on. Readings that reach this
/// point carry news, but a relay that posts on every change can send two in
/// one second, and there is one reading per second and monitor.
async fn free_timestamp(
    tx: &mut Transaction<'_, Sqlite>,
    monitor_id: i64,
    recorded_at: &str,
) -> AppResult<String> {
    let Ok(time) = DateTime::parse_from_rfc3339(recorded_at) else {
        return Ok(recorded_at.to_string());
    };
    let time = time.with_timezone(&Utc);
    for offset in 0..DUPLICATE_WINDOW_SECONDS {
        let candidate = timestamp(time + Duration::seconds(offset));
        let taken: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM batteryReadings WHERE monitorId = ? AND recordedAt = ?",
        )
        .bind(monitor_id)
        .bind(&candidate)
        .fetch_one(&mut **tx)
        .await?;
        if taken == 0 {
            return Ok(candidate);
        }
    }
    Ok(recorded_at.to_string())
}

/// Removes the charge that an engine start at `recorded_at` looked like.
/// Returns whether there was one.
async fn retract_engine_start_charge(
    tx: &mut Transaction<'_, Sqlite>,
    monitor_id: i64,
    recorded_at: &str,
) -> AppResult<bool> {
    let Ok(time) = DateTime::parse_from_rfc3339(recorded_at) else {
        return Ok(false);
    };
    let since =
        timestamp(time.with_timezone(&Utc) - Duration::seconds(ENGINE_START_WINDOW_SECONDS));
    let start: Option<String> = sqlx::query_scalar(
        "SELECT MIN(occurredAt) FROM batteryEvents \
         WHERE monitorId = ? AND kind = 'chargeStart' AND occurredAt BETWEEN ? AND ?",
    )
    .bind(monitor_id)
    .bind(&since)
    .bind(recorded_at)
    .fetch_one(&mut **tx)
    .await?;
    let Some(start) = start else {
        return Ok(false);
    };
    sqlx::query(
        "DELETE FROM batteryEvents WHERE monitorId = ? \
         AND kind IN ('chargeStart', 'chargeEnd') AND occurredAt BETWEEN ? AND ?",
    )
    .bind(monitor_id)
    .bind(&start)
    .bind(recorded_at)
    .execute(&mut **tx)
    .await?;
    Ok(true)
}

/// `POST /api/telemetry/battery`: stores a batch of readings. Accepts a
/// telemetry token or a session. A monitor that is not known yet is created
/// without a motorcycle. Sending a reading again is harmless, and so is a
/// second relay that reports the same measurement.
pub async fn ingest_battery_readings(
    State(pool): State<SqlitePool>,
    sender: TelemetrySender,
    Json(body): Json<IngestRequest>,
) -> AppResult<Json<Value>> {
    if body.readings.len() > MAX_READINGS_PER_REQUEST {
        return Err(AppError::BadRequest(format!(
            "At most {MAX_READINGS_PER_REQUEST} readings per request"
        )));
    }
    let now = Utc::now();
    let now_text = timestamp(now);

    let mut skipped = 0;
    let mut readings = Vec::with_capacity(body.readings.len());
    for (index, reading) in body.readings.into_iter().enumerate() {
        match check(index, reading, now)? {
            Some(checked) => readings.push(checked),
            None => skipped += 1,
        }
    }
    // Oldest first, so each reading is compared with the one before it.
    readings.sort_by(|a, b| a.recorded_at.cmp(&b.recorded_at));

    let mut tx = pool.begin().await?;
    let mut monitor_ids: HashMap<Target, i64> = HashMap::new();
    let mut accepted = 0;
    let mut duplicates = 0;

    for reading in &mut readings {
        let monitor_id = match monitor_ids.get(&reading.target) {
            Some(id) => *id,
            None => {
                let id = find_or_create_monitor(
                    &mut tx,
                    sender.user_id,
                    &reading.target,
                    reading.name.as_deref(),
                    &now_text,
                )
                .await?;
                monitor_ids.insert(reading.target.clone(), id);
                id
            }
        };

        if is_duplicate(&mut tx, monitor_id, reading).await? {
            duplicates += 1;
            continue;
        }
        reading.recorded_at = free_timestamp(&mut tx, monitor_id, &reading.recorded_at).await?;

        let newest = sqlx::query_as::<_, BatteryReading>(
            "SELECT * FROM batteryReadings WHERE monitorId = ? ORDER BY recordedAt DESC LIMIT 1",
        )
        .bind(monitor_id)
        .fetch_optional(&mut *tx)
        .await?;

        let inserted = sqlx::query(
            "INSERT OR IGNORE INTO batteryReadings (monitorId, recordedAt, voltage, stateOfCharge, \
             temperature, crankMinimum, isRunning, isCharging, isLow, isCold, isOvervoltage, rssi, \
             source) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(monitor_id)
        .bind(&reading.recorded_at)
        .bind(reading.voltage)
        .bind(reading.state_of_charge)
        .bind(reading.temperature)
        .bind(reading.crank_minimum)
        .bind(reading.is_running)
        .bind(reading.is_charging)
        .bind(reading.is_low)
        .bind(reading.is_cold)
        .bind(reading.is_overvoltage)
        .bind(reading.rssi)
        .bind(reading.source)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if inserted == 0 {
            duplicates += 1;
            continue;
        }
        accepted += 1;

        // Events only for readings that move the timeline forward: a late
        // reading from a second relay must not invent a ride.
        if let Some(previous) = newest.filter(|p| p.recorded_at < reading.recorded_at) {
            let mut events = derive_events(&previous, reading);
            if events.iter().any(|(kind, _)| *kind == "rideStart")
                && retract_engine_start_charge(&mut tx, monitor_id, &reading.recorded_at).await?
            {
                events.retain(|(kind, _)| *kind != "chargeEnd");
            }
            for (kind, voltage) in events {
                sqlx::query(
                    "INSERT OR IGNORE INTO batteryEvents (monitorId, kind, occurredAt, voltage) \
                     VALUES (?, ?, ?, ?)",
                )
                .bind(monitor_id)
                .bind(kind)
                .bind(&reading.recorded_at)
                .bind(voltage)
                .execute(&mut *tx)
                .await?;
            }
        }

        sqlx::query(
            "UPDATE batteryMonitors SET \
                lastSeenAt = MAX(COALESCE(lastSeenAt, ''), ?), \
                name = COALESCE(name, ?) \
             WHERE id = ?",
        )
        .bind(&reading.recorded_at)
        .bind(&reading.name)
        .bind(monitor_id)
        .execute(&mut *tx)
        .await?;
        if let Some(version) = &reading.firmware_version {
            store_firmware_version(&mut tx, monitor_id, version, None, &reading.recorded_at)
                .await?;
        }
    }
    tx.commit().await?;

    Ok(Json(json!({
        "accepted": accepted,
        "duplicates": duplicates,
        "skipped": skipped,
    })))
}

/// Keeps the version a board reported, unless a newer report is stored: a
/// relay may deliver old readings late.
async fn store_firmware_version(
    tx: &mut Transaction<'_, Sqlite>,
    monitor_id: i64,
    version: &str,
    hardware: Option<i64>,
    reported_at: &str,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE batteryMonitors SET firmwareVersion = ?1, hardware = COALESCE(?2, hardware), \
         firmwareReportedAt = ?3 \
         WHERE id = ?4 AND (firmwareReportedAt IS NULL OR firmwareReportedAt <= ?3)",
    )
    .bind(version)
    .bind(hardware)
    .bind(reported_at)
    .bind(monitor_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirmwareReport {
    pub firmware_version: String,
    /// The board variant from the device info.
    pub hardware: Option<i64>,
    /// The board's Bluetooth name, for a monitor that has none yet.
    pub name: Option<String>,
}

/// `PUT /api/motorcycles/{id}/battery/firmware`: what the board on this bike
/// is running, from an app that read it over Bluetooth. Creates the bike's
/// monitor if there is none, as a reading would.
pub async fn report_monitor_firmware(
    State(pool): State<SqlitePool>,
    AuthUser(user): AuthUser,
    Path(motorcycle_id): Path<i64>,
    Json(body): Json<FirmwareReport>,
) -> AppResult<Json<Value>> {
    let version = short_text(Some(body.firmware_version), MAX_FIRMWARE_VERSION_LEN)
        .ok_or_else(|| AppError::BadRequest("firmwareVersion is required".to_string()))?;
    if body.hardware.is_some_and(|h| !(0..=255).contains(&h)) {
        return Err(AppError::BadRequest(
            "hardware must be between 0 and 255".to_string(),
        ));
    }
    let name = short_text(body.name, MAX_NAME_LEN);
    let now = timestamp(Utc::now());

    let mut tx = pool.begin().await?;
    let target = Target::Motorcycle(motorcycle_id);
    let id = find_or_create_monitor(&mut tx, user.id, &target, name.as_deref(), &now).await?;
    store_firmware_version(&mut tx, id, &version, body.hardware, &now).await?;
    tx.commit().await?;

    let monitor = load_monitor(&pool, id, user.id).await?;
    Ok(Json(json!({ "batteryMonitor": monitor })))
}

// MARK: Monitors

async fn latest_reading(pool: &SqlitePool, monitor_id: i64) -> AppResult<Option<BatteryReading>> {
    Ok(sqlx::query_as::<_, BatteryReading>(
        "SELECT * FROM batteryReadings WHERE monitorId = ? ORDER BY recordedAt DESC LIMIT 1",
    )
    .bind(monitor_id)
    .fetch_optional(pool)
    .await?)
}

async fn load_monitor(pool: &SqlitePool, id: i64, user_id: i64) -> AppResult<BatteryMonitor> {
    sqlx::query_as::<_, BatteryMonitor>("SELECT * FROM batteryMonitors WHERE id = ? AND userId = ?")
        .bind(id)
        .bind(user_id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| AppError::NotFound("Battery monitor not found".to_string()))
}

/// `GET /api/battery-monitors`: every monitor of the user with its latest
/// reading, assigned or not.
pub async fn list_battery_monitors(
    State(pool): State<SqlitePool>,
    AuthUser(user): AuthUser,
) -> AppResult<Json<Value>> {
    let monitors = sqlx::query_as::<_, BatteryMonitor>(
        "SELECT * FROM batteryMonitors WHERE userId = ? ORDER BY createdAt ASC, id ASC",
    )
    .bind(user.id)
    .fetch_all(&pool)
    .await?;

    let mut result = Vec::with_capacity(monitors.len());
    for monitor in monitors {
        let latest = latest_reading(&pool, monitor.id).await?;
        let mut value = serde_json::to_value(&monitor)
            .map_err(|e| AppError::Internal(format!("Failed to encode monitor: {e}")))?;
        value["latest"] = json!(latest);
        result.push(value);
    }
    Ok(Json(json!({ "batteryMonitors": result })))
}

/// `PUT /api/battery-monitors/{id}`: changes only the keys that are present.
/// `motorcycleId: null` takes the monitor off its bike.
pub async fn update_battery_monitor(
    State(pool): State<SqlitePool>,
    AuthUser(user): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<Value>,
) -> AppResult<Json<Value>> {
    let mut monitor = load_monitor(&pool, id, user.id).await?;
    let fields = body
        .as_object()
        .ok_or_else(|| AppError::BadRequest("Expected a JSON object".to_string()))?;

    if let Some(value) = fields.get("motorcycleId") {
        monitor.motorcycle_id = match value {
            Value::Null => None,
            other => {
                let motorcycle_id = other.as_i64().ok_or_else(|| {
                    AppError::BadRequest("motorcycleId must be a number or null".to_string())
                })?;
                verify_motorcycle_ownership(&pool, motorcycle_id, user.id).await?;
                Some(motorcycle_id)
            }
        };
    }
    if let Some(value) = fields.get("name") {
        monitor.name = match value {
            Value::Null => None,
            Value::String(name) => short_text(Some(name.clone()), MAX_NAME_LEN),
            _ => {
                return Err(AppError::BadRequest(
                    "name must be text or null".to_string(),
                ))
            }
        };
    }
    if let Some(value) = fields.get("batteryType") {
        monitor.battery_type = match value {
            Value::Null => None,
            Value::String(kind) if BATTERY_TYPES.contains(&kind.as_str()) => Some(kind.clone()),
            _ => {
                return Err(AppError::BadRequest(
                    "batteryType must be leadAcid, agm, lifepo4 or null".to_string(),
                ))
            }
        };
    }

    sqlx::query(
        "UPDATE batteryMonitors SET motorcycleId = ?, name = ?, batteryType = ?, updatedAt = ? \
         WHERE id = ?",
    )
    .bind(monitor.motorcycle_id)
    .bind(&monitor.name)
    .bind(&monitor.battery_type)
    .bind(timestamp(Utc::now()))
    .bind(id)
    .execute(&pool)
    .await?;

    if let Some(motorcycle_id) = monitor.motorcycle_id {
        absorb_bike_monitor(&pool, &monitor, motorcycle_id).await?;
    }

    let monitor = load_monitor(&pool, id, user.id).await?;
    Ok(Json(json!({ "batteryMonitor": monitor })))
}

/// A board was assigned to a bike that so far only had the monitor made for
/// readings sent by motorcycle: its history moves to the board and it goes.
///
/// The user can move such a stand-in to another bike, and it keeps the
/// identifier of the first one. So the bike it is assigned to decides; the
/// identifier only counts for one without a bike.
async fn absorb_bike_monitor(
    pool: &SqlitePool,
    monitor: &BatteryMonitor,
    motorcycle_id: i64,
) -> AppResult<()> {
    let identifier = format!("{BIKE_IDENTIFIER_PREFIX}{motorcycle_id}");
    if monitor.identifier == identifier {
        return Ok(());
    }
    let placeholders: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM batteryMonitors WHERE userId = ?1 AND id != ?2 \
         AND ((motorcycleId = ?3 AND identifier GLOB 'bike:[0-9]*') \
              OR (motorcycleId IS NULL AND identifier = ?4)) \
         ORDER BY id",
    )
    .bind(monitor.user_id)
    .bind(monitor.id)
    .bind(motorcycle_id)
    .bind(&identifier)
    .fetch_all(pool)
    .await?;
    if placeholders.is_empty() {
        return Ok(());
    }

    let mut tx = pool.begin().await?;
    for placeholder in placeholders {
        // The app reports a bike's firmware to its stand-in: keep the newer report.
        sqlx::query(
            "UPDATE batteryMonitors SET firmwareVersion = p.firmwareVersion, \
         hardware = COALESCE(p.hardware, batteryMonitors.hardware), \
         firmwareReportedAt = p.firmwareReportedAt \
         FROM (SELECT firmwareVersion, hardware, firmwareReportedAt FROM batteryMonitors \
               WHERE id = ?2) AS p \
         WHERE batteryMonitors.id = ?1 \
           AND p.firmwareReportedAt > COALESCE(batteryMonitors.firmwareReportedAt, '')",
        )
        .bind(monitor.id)
        .bind(placeholder)
        .execute(&mut *tx)
        .await?;
        // What the board already has for the same moment stays; the rest moves.
        sqlx::query("UPDATE OR IGNORE batteryReadings SET monitorId = ? WHERE monitorId = ?")
            .bind(monitor.id)
            .bind(placeholder)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE OR IGNORE batteryEvents SET monitorId = ? WHERE monitorId = ?")
            .bind(monitor.id)
            .bind(placeholder)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM batteryEvents WHERE monitorId = ?")
            .bind(placeholder)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM batteryReadings WHERE monitorId = ?")
            .bind(placeholder)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM batteryMonitors WHERE id = ?")
            .bind(placeholder)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query(
        "UPDATE batteryMonitors SET lastSeenAt = \
         (SELECT MAX(recordedAt) FROM batteryReadings WHERE monitorId = ?1) WHERE id = ?1",
    )
    .bind(monitor.id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// `DELETE /api/battery-monitors/{id}`: removes the monitor with its history.
/// A relay that still reports it creates it again, unassigned.
pub async fn delete_battery_monitor(
    State(pool): State<SqlitePool>,
    AuthUser(user): AuthUser,
    Path(id): Path<i64>,
) -> AppResult<Json<Value>> {
    load_monitor(&pool, id, user.id).await?;
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM batteryEvents WHERE monitorId = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM batteryReadings WHERE monitorId = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM batteryMonitors WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(json!({ "message": "Battery monitor deleted" })))
}

// MARK: Per motorcycle

#[derive(Debug, Deserialize)]
pub struct HistoryQuery {
    pub days: Option<i64>,
}

/// `GET /api/motorcycles/{id}/battery?days=30`: the bike's monitor, its
/// latest reading, the history averaged into buckets, and the events in that
/// range (newest first). `monitor` is `null` for a bike without one. With
/// several monitors on one bike, the one heard from last counts.
pub async fn get_motorcycle_battery(
    State(pool): State<SqlitePool>,
    AuthUser(user): AuthUser,
    Path(motorcycle_id): Path<i64>,
    Query(query): Query<HistoryQuery>,
) -> AppResult<Json<Value>> {
    verify_motorcycle_ownership(&pool, motorcycle_id, user.id).await?;
    let days = query
        .days
        .unwrap_or(DEFAULT_HISTORY_DAYS)
        .clamp(1, MAX_HISTORY_DAYS);

    let monitor = sqlx::query_as::<_, BatteryMonitor>(
        "SELECT * FROM batteryMonitors WHERE motorcycleId = ? AND userId = ? \
         ORDER BY lastSeenAt IS NULL, lastSeenAt DESC, id DESC LIMIT 1",
    )
    .bind(motorcycle_id)
    .bind(user.id)
    .fetch_optional(&pool)
    .await?;
    let Some(monitor) = monitor else {
        return Ok(Json(json!({
            "monitor": null, "latest": null, "days": days, "readings": [], "events": [],
        })));
    };

    let since = timestamp(Utc::now() - Duration::days(days));
    let bucket_seconds = (days * 86_400 / HISTORY_POINTS).max(1);
    let rows = sqlx::query(
        "SELECT MIN(recordedAt) AS recordedAt, AVG(voltage) AS voltage, \
                MIN(voltage) AS voltageMin, MAX(voltage) AS voltageMax, \
                AVG(stateOfCharge) AS stateOfCharge, AVG(temperature) AS temperature, \
                MAX(isRunning) AS isRunning, MAX(isCharging) AS isCharging \
         FROM batteryReadings WHERE monitorId = ? AND recordedAt >= ? \
         GROUP BY CAST(strftime('%s', recordedAt) AS INTEGER) / ? \
         ORDER BY recordedAt ASC",
    )
    .bind(monitor.id)
    .bind(&since)
    .bind(bucket_seconds)
    .fetch_all(&pool)
    .await?;
    let readings: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "recordedAt": row.get::<String, _>("recordedAt"),
                "voltage": row.get::<f64, _>("voltage"),
                "voltageMin": row.get::<f64, _>("voltageMin"),
                "voltageMax": row.get::<f64, _>("voltageMax"),
                "stateOfCharge": row.get::<Option<f64>, _>("stateOfCharge"),
                "temperature": row.get::<Option<f64>, _>("temperature"),
                "isRunning": row.get::<Option<bool>, _>("isRunning"),
                "isCharging": row.get::<Option<bool>, _>("isCharging"),
            })
        })
        .collect();

    let events = sqlx::query_as::<_, BatteryEvent>(
        "SELECT * FROM batteryEvents WHERE monitorId = ? AND occurredAt >= ? \
         ORDER BY occurredAt DESC, id DESC LIMIT ?",
    )
    .bind(monitor.id)
    .bind(&since)
    .bind(MAX_EVENTS)
    .fetch_all(&pool)
    .await?;

    let latest = latest_reading(&pool, monitor.id).await?;
    Ok(Json(json!({
        "monitor": monitor,
        "latest": latest,
        "days": days,
        "readings": readings,
        "events": events,
    })))
}

// MARK: Telemetry tokens

pub async fn list_telemetry_tokens(
    State(pool): State<SqlitePool>,
    AuthUser(user): AuthUser,
) -> AppResult<Json<Value>> {
    let tokens = sqlx::query_as::<_, TelemetryToken>(
        "SELECT * FROM telemetryTokens WHERE userId = ? AND revokedAt IS NULL \
         ORDER BY createdAt DESC, id DESC",
    )
    .bind(user.id)
    .fetch_all(&pool)
    .await?;
    Ok(Json(json!({ "telemetryTokens": tokens })))
}

#[derive(Debug, Deserialize)]
pub struct CreateTelemetryTokenRequest {
    pub name: String,
}

/// Mints a relay token. The secret is in this response only. Not available
/// while impersonating: the credential would outlive the support session.
pub async fn create_telemetry_token(
    State(pool): State<SqlitePool>,
    AuthUser(user): AuthUser,
    _guard: NotImpersonated,
    Json(body): Json<CreateTelemetryTokenRequest>,
) -> AppResult<(StatusCode, Json<Value>)> {
    let name = body.name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::BadRequest("name is required".to_string()));
    }
    if name.chars().count() > MAX_TOKEN_NAME_LEN {
        return Err(AppError::BadRequest(format!(
            "name must be at most {MAX_TOKEN_NAME_LEN} characters"
        )));
    }
    let active: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM telemetryTokens WHERE userId = ? AND revokedAt IS NULL",
    )
    .bind(user.id)
    .fetch_one(&pool)
    .await?;
    if active >= MAX_ACTIVE_TELEMETRY_TOKENS_PER_USER {
        return Err(AppError::Conflict(format!(
            "At most {MAX_ACTIVE_TELEMETRY_TOKENS_PER_USER} active telemetry tokens are allowed; revoke one first"
        )));
    }

    let secret = generate_telemetry_token();
    let prefix = telemetry_display_prefix(&secret);
    let id = sqlx::query(
        "INSERT INTO telemetryTokens (userId, name, tokenHash, tokenPrefix, createdAt) \
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(user.id)
    .bind(&name)
    .bind(hash_token(&secret))
    .bind(&prefix)
    .bind(timestamp(Utc::now()))
    .execute(&pool)
    .await?
    .last_insert_rowid();

    let token = sqlx::query_as::<_, TelemetryToken>("SELECT * FROM telemetryTokens WHERE id = ?")
        .bind(id)
        .fetch_one(&pool)
        .await?;
    tracing::info!(
        "Telemetry token {} ({}) created for user {}",
        id,
        prefix,
        user.id
    );
    Ok((
        StatusCode::CREATED,
        Json(json!({ "telemetryToken": token, "token": secret })),
    ))
}

pub async fn revoke_telemetry_token(
    State(pool): State<SqlitePool>,
    AuthUser(user): AuthUser,
    _guard: NotImpersonated,
    Path(id): Path<i64>,
) -> AppResult<Json<Value>> {
    let result = sqlx::query(
        "UPDATE telemetryTokens SET revokedAt = ? \
         WHERE id = ? AND userId = ? AND revokedAt IS NULL",
    )
    .bind(timestamp(Utc::now()))
    .bind(id)
    .bind(user.id)
    .execute(&pool)
    .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound("Telemetry token not found".to_string()));
    }
    tracing::info!("Telemetry token {} revoked by user {}", id, user.id);
    Ok(Json(json!({ "message": "Telemetry token revoked" })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bluetooth_addresses_are_upper_cased_and_names_kept() {
        assert_eq!(
            normalize_identifier(" ff:71:49:2f:a9:41 "),
            "FF:71:49:2F:A9:41"
        );
        assert_eq!(normalize_identifier("r80gs-garage"), "r80gs-garage");
    }

    #[test]
    fn charging_while_running_is_not_a_charger() {
        assert_eq!(on_charger(Some(true), Some(true)), Some(false));
        assert_eq!(on_charger(Some(true), Some(false)), Some(true));
        assert_eq!(on_charger(Some(true), None), Some(true));
        assert_eq!(on_charger(None, Some(false)), None);
    }
}
