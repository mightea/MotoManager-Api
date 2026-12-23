//! Firmware images for moto-monitor boards (migration 067).
//!
//! An admin uploads the signed MCUboot image the firmware build writes
//! (`zephyr.signed.bin`). The clients list the images for a board variant and
//! download one to load it into the board over Bluetooth. An image can stay a
//! draft until an admin publishes it (migration 068). With
//! `FIRMWARE_PUBLIC_KEY` set the server refuses images signed with another
//! key; the board checks the signature in any case.

use axum::{
    body::Bytes,
    extract::{FromRef, FromRequestParts, Path, Query, State},
    http::{header, request::Parts, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{Duration, SecondsFormat, Utc};
use rand::Rng;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, Row, SqliteConnection, SqlitePool};
use std::collections::HashMap;

use crate::{
    auth::{api_token::hash_token, extract_bearer_token, AdminUser, AuthUser},
    config::Config,
    error::{AppError, AppResult},
    firmware_signature::is_signed_by,
    models::BatteryFirmware,
};

/// The application slot of the boards is well below this.
pub const MAX_FIRMWARE_BYTES: usize = 2 * 1024 * 1024;
/// Longer notes are cut here; the MCP tools refuse them instead.
pub const MAX_NOTES_LEN: usize = 4000;
const MAX_FILE_NAME_LEN: usize = 120;
const MCUBOOT_MAGIC: [u8; 4] = [0x3D, 0xB8, 0xF3, 0x96];
const MCUBOOT_HEADER_LEN: usize = 32;

/// The version in an MCUboot image header, as text and as one number.
fn image_version(image: &[u8]) -> AppResult<(String, i64)> {
    if image.len() < MCUBOOT_HEADER_LEN || image[..4] != MCUBOOT_MAGIC {
        return Err(AppError::BadRequest(
            "Das ist kein signiertes MCUboot-Image (zephyr.signed.bin).".to_string(),
        ));
    }
    let header_size = u16::from_le_bytes([image[8], image[9]]) as usize;
    let image_size = u32::from_le_bytes([image[12], image[13], image[14], image[15]]) as usize;
    if header_size < MCUBOOT_HEADER_LEN || header_size.saturating_add(image_size) > image.len() {
        return Err(AppError::BadRequest(
            "Das Image ist unvollständig.".to_string(),
        ));
    }
    let (major, minor) = (image[20] as i64, image[21] as i64);
    let revision = u16::from_le_bytes([image[22], image[23]]) as i64;
    Ok((
        format!("{major}.{minor}.{revision}"),
        major << 24 | minor << 16 | revision,
    ))
}

fn trimmed(value: Option<String>, max: usize) -> Option<String> {
    let value = value?.trim().to_string();
    (!value.is_empty()).then(|| value.chars().take(max).collect())
}

const COLUMNS: &str = "id, hardware, version, fileName, size, sha256, notes, createdAt, \
                       publishedAt, signatureVerified";

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListQuery {
    pub hardware: Option<i64>,
    /// Admins only: list the drafts too.
    #[serde(default)]
    pub include_drafts: bool,
}

/// The images, newest version first; `?hardware=` keeps one board variant.
/// Drafts are left out even for admins unless asked for, because the apps
/// offer whatever is listed here as an update.
pub async fn list_battery_firmware(
    State(pool): State<SqlitePool>,
    AuthUser(user): AuthUser,
    Query(query): Query<ListQuery>,
) -> AppResult<Json<Vec<BatteryFirmware>>> {
    if query.include_drafts && user.role != "admin" {
        return Err(AppError::Forbidden);
    }
    let firmware = sqlx::query_as::<_, BatteryFirmware>(AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM batteryFirmware \
         WHERE (?1 IS NULL OR hardware = ?1) AND (?2 OR publishedAt IS NOT NULL) \
         ORDER BY versionCode DESC, id DESC"
    )))
    .bind(query.hardware)
    .bind(query.include_drafts)
    .fetch_all(&pool)
    .await?;
    Ok(Json(firmware))
}

async fn load(conn: &mut SqliteConnection, id: i64) -> AppResult<BatteryFirmware> {
    sqlx::query_as::<_, BatteryFirmware>(AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM batteryFirmware WHERE id = ?"
    )))
    .bind(id)
    .fetch_optional(conn)
    .await?
    .ok_or_else(|| AppError::NotFound("Firmware not found".to_string()))
}

/// Refuses an image the configured key did not sign. `false` means there is
/// no key to check against.
fn verify_signature(config: &Config, image: &[u8]) -> AppResult<bool> {
    let keys = &config.firmware_public_keys;
    if keys.is_empty() {
        return Ok(false);
    }
    if !is_signed_by(image, keys) {
        return Err(AppError::BadRequest(
            "Das Image ist nicht mit dem Firmware-Schlüssel dieses Servers signiert. \
             Die Monitore würden es ablehnen."
                .to_string(),
        ));
    }
    Ok(true)
}

struct NewFirmware<'a> {
    hardware: i64,
    file_name: Option<String>,
    notes: Option<String>,
    image: &'a [u8],
    publish: bool,
    uploaded_by: i64,
}

/// Checks and stores an image. The version comes from its header; one version
/// exists once per board variant.
async fn store(
    conn: &mut SqliteConnection,
    config: &Config,
    new: NewFirmware<'_>,
) -> AppResult<BatteryFirmware> {
    if new.image.len() > MAX_FIRMWARE_BYTES {
        return Err(AppError::BadRequest("Das Image ist zu gross.".to_string()));
    }
    let (version, version_code) = image_version(new.image)?;
    check_hardware(new.hardware)?;
    let signature_verified = verify_signature(config, new.image)?;

    let exists: Option<i64> =
        sqlx::query_scalar("SELECT id FROM batteryFirmware WHERE hardware = ? AND version = ?")
            .bind(new.hardware)
            .bind(&version)
            .fetch_optional(&mut *conn)
            .await?;
    if exists.is_some() {
        return Err(AppError::Conflict(format!(
            "Version {version} gibt es für diese Hardware schon."
        )));
    }

    let id = sqlx::query(
        "INSERT INTO batteryFirmware \
         (hardware, version, versionCode, fileName, size, sha256, notes, image, uploadedBy, \
          publishedAt, signatureVerified) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(new.hardware)
    .bind(&version)
    .bind(version_code)
    .bind(trimmed(new.file_name, MAX_FILE_NAME_LEN))
    .bind(new.image.len() as i64)
    .bind(hex::encode(Sha256::digest(new.image)))
    .bind(trimmed(new.notes, MAX_NOTES_LEN))
    .bind(new.image)
    .bind(new.uploaded_by)
    .bind(new.publish.then(now))
    .bind(signature_verified)
    .execute(&mut *conn)
    .await?
    .last_insert_rowid();
    tracing::info!(
        "Firmware {version} for hardware {} uploaded by user {} ({})",
        new.hardware,
        new.uploaded_by,
        if new.publish { "published" } else { "draft" }
    );
    load(conn, id).await
}

fn check_hardware(hardware: i64) -> AppResult<()> {
    if !(0..=255).contains(&hardware) {
        return Err(AppError::BadRequest(
            "Unbekannte Hardware-Variante.".to_string(),
        ));
    }
    Ok(())
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadQuery {
    pub hardware: Option<i64>,
    pub file_name: Option<String>,
    pub notes: Option<String>,
    /// Keep the image from the users until it is published.
    #[serde(default)]
    pub draft: bool,
}

/// Stores an image. The body is the file itself.
pub async fn upload_battery_firmware(
    State(pool): State<SqlitePool>,
    State(config): State<Config>,
    AdminUser(admin): AdminUser,
    Query(query): Query<UploadQuery>,
    body: Bytes,
) -> AppResult<(StatusCode, Json<BatteryFirmware>)> {
    let mut conn = pool.acquire().await?;
    let firmware = store(
        &mut conn,
        &config,
        NewFirmware {
            hardware: query.hardware.unwrap_or(0),
            file_name: query.file_name,
            notes: query.notes,
            image: &body,
            publish: !query.draft,
            uploaded_by: admin.id,
        },
    )
    .await?;
    Ok((StatusCode::CREATED, Json(firmware)))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateFirmwareRequest {
    /// `true` offers the image to the users, `false` takes it back.
    pub is_published: Option<bool>,
    /// An empty text removes the notes.
    pub notes: Option<String>,
}

/// Publishes, withdraws or describes an image; only the keys sent change.
pub async fn update_battery_firmware(
    State(pool): State<SqlitePool>,
    State(config): State<Config>,
    AdminUser(admin): AdminUser,
    Path(id): Path<i64>,
    Json(body): Json<UpdateFirmwareRequest>,
) -> AppResult<Json<BatteryFirmware>> {
    let mut tx = pool.begin().await?;
    let firmware = load(&mut tx, id).await?;

    if let Some(publish) = body.is_published {
        // Checked again here: the image may be older than the key.
        let verified = if publish {
            let image: Vec<u8> =
                sqlx::query_scalar("SELECT image FROM batteryFirmware WHERE id = ?")
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await?;
            verify_signature(&config, &image)?
        } else {
            firmware.signature_verified
        };
        // Publishing a published image keeps its date.
        let published_at = publish.then(|| firmware.published_at.clone().unwrap_or_else(now));
        sqlx::query(
            "UPDATE batteryFirmware SET publishedAt = ?, signatureVerified = ? WHERE id = ?",
        )
        .bind(published_at)
        .bind(verified)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    if body.notes.is_some() {
        sqlx::query("UPDATE batteryFirmware SET notes = ? WHERE id = ?")
            .bind(trimmed(body.notes, MAX_NOTES_LEN))
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    let updated = load(&mut tx, id).await?;
    tx.commit().await?;

    if let Some(publish) = body.is_published {
        tracing::info!(
            "Firmware {} for hardware {} {} by user {}",
            updated.version,
            updated.hardware,
            if publish { "published" } else { "withdrawn" },
            admin.id
        );
    }
    Ok(Json(updated))
}

/// The numbers of a version ("0.2.8", also with a build number behind) as the
/// one `image_version` stores; `None` if it does not start with three.
fn version_code(version: &str) -> Option<i64> {
    let mut parts = version
        .split(|c: char| !c.is_ascii_digit())
        .map(|part| part.parse::<i64>().ok());
    let (major, minor, revision) = (parts.next()??, parts.next()??, parts.next()??);
    (major <= 255 && minor <= 255 && revision <= 65535)
        .then_some(major << 24 | minor << 16 | revision)
}

/// `GET /api/battery-firmware/installations`: which firmware the boards of
/// all users run, for admins. Boards that never reported a version are listed
/// too, so the total is honest. No measurements and no Bluetooth address.
pub async fn list_firmware_installations(
    State(pool): State<SqlitePool>,
    AdminUser(_admin): AdminUser,
) -> AppResult<Json<Value>> {
    let newest: HashMap<i64, (String, i64)> = sqlx::query_as::<_, (i64, String, i64)>(
        "SELECT hardware, version, versionCode FROM batteryFirmware \
             WHERE publishedAt IS NOT NULL ORDER BY versionCode ASC, id ASC",
    )
    .fetch_all(&pool)
    .await?
    .into_iter()
    .map(|(hardware, version, code)| (hardware, (version, code)))
    .collect();
    let rows = sqlx::query(
        "SELECT m.id, m.userId, u.username, u.name AS userName, m.name AS monitorName, \
                b.make, b.model, m.firmwareVersion, m.hardware, m.firmwareReportedAt, m.lastSeenAt \
         FROM batteryMonitors m JOIN users u ON u.id = m.userId \
         LEFT JOIN motorcycles b ON b.id = m.motorcycleId \
         ORDER BY u.username COLLATE NOCASE, m.id",
    )
    .fetch_all(&pool)
    .await?;
    let installations: Vec<Value> = rows
        .iter()
        .map(|row| {
            let version: Option<String> = row.get("firmwareVersion");
            let hardware: Option<i64> = row.get("hardware");
            let latest = hardware.and_then(|h| newest.get(&h));
            // Unknown unless the version, the variant and a release are known.
            let update_available = version
                .as_deref()
                .and_then(version_code)
                .zip(latest)
                .map(|(running, (_, code))| running < *code);
            let bike = row
                .get::<Option<String>, _>("make")
                .zip(row.get::<Option<String>, _>("model"))
                .map(|(make, model)| format!("{make} {model}"));
            json!({
                "monitorId": row.get::<i64, _>("id"),
                "monitorName": row.get::<Option<String>, _>("monitorName"),
                "userId": row.get::<i64, _>("userId"),
                "username": row.get::<String, _>("username"),
                "userName": row.get::<Option<String>, _>("userName"),
                "motorcycle": bike,
                "firmwareVersion": version,
                "hardware": hardware,
                "firmwareReportedAt": row.get::<Option<String>, _>("firmwareReportedAt"),
                "lastSeenAt": row.get::<Option<String>, _>("lastSeenAt"),
                "latestVersion": latest.map(|(version, _)| version),
                "updateAvailable": update_available,
            })
        })
        .collect();
    Ok(Json(json!({ "installations": installations })))
}

// ---- Upload permits (MCP) ---------------------------------------------------

const PERMIT_PREFIX: &str = "mmu_";
pub const PERMIT_TTL_MINUTES: i64 = 15;

/// Creates a single-use permit for one image, for an MCP token. Returns the
/// secret; only its hash is stored.
pub async fn create_upload_permit(
    pool: &SqlitePool,
    user_id: i64,
    api_token_id: i64,
    hardware: i64,
    notes: Option<String>,
) -> AppResult<String> {
    check_hardware(hardware)?;
    let mut bytes = [0u8; 24];
    rand::rng().fill_bytes(&mut bytes);
    let secret = format!("{PERMIT_PREFIX}{}", hex::encode(bytes));
    let created = Utc::now();

    sqlx::query("DELETE FROM batteryFirmwareUploads WHERE expiresAt < ?")
        .bind(created.to_rfc3339())
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO batteryFirmwareUploads \
         (secretHash, userId, apiTokenId, hardware, notes, expiresAt) VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(hash_token(&secret))
    .bind(user_id)
    .bind(api_token_id)
    .bind(hardware)
    .bind(trimmed(notes, MAX_NOTES_LEN))
    .bind((created + Duration::minutes(PERMIT_TTL_MINUTES)).to_rfc3339())
    .execute(pool)
    .await?;
    Ok(secret)
}

/// A valid upload permit from the `Authorization` header. An extractor, so a
/// request without one is refused before its body is read.
#[derive(Debug, sqlx::FromRow)]
#[sqlx(rename_all = "camelCase")]
pub struct UploadPermit {
    id: i64,
    user_id: i64,
    hardware: i64,
    notes: Option<String>,
}

impl<S> FromRequestParts<S> for UploadPermit
where
    S: Send + Sync,
    SqlitePool: FromRef<S>,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let secret = extract_bearer_token(&parts.headers)
            .filter(|secret| secret.starts_with(PERMIT_PREFIX))
            .ok_or(AppError::Unauthorized)?;
        // The token behind the permit must still be good, and its user an admin.
        sqlx::query_as::<_, UploadPermit>(
            "SELECT p.id, p.userId, p.hardware, p.notes FROM batteryFirmwareUploads p \
             JOIN apiTokens t ON t.id = p.apiTokenId \
             JOIN users u ON u.id = p.userId \
             WHERE p.secretHash = ? AND p.usedAt IS NULL AND p.expiresAt > ? \
               AND t.revokedAt IS NULL AND t.firmwareAccess = 1 AND u.role = 'admin'",
        )
        .bind(hash_token(&secret))
        .bind(Utc::now().to_rfc3339())
        .fetch_optional(&SqlitePool::from_ref(state))
        .await?
        .ok_or(AppError::Unauthorized)
    }
}

/// Stores the image an MCP client sends with its permit, always as a draft.
/// A refused image leaves the permit usable, so the client can send another.
pub async fn upload_with_permit(
    State(pool): State<SqlitePool>,
    State(config): State<Config>,
    permit: UploadPermit,
    body: Bytes,
) -> AppResult<(StatusCode, Json<BatteryFirmware>)> {
    let mut tx = pool.begin().await?;
    let claimed =
        sqlx::query("UPDATE batteryFirmwareUploads SET usedAt = ? WHERE id = ? AND usedAt IS NULL")
            .bind(now())
            .bind(permit.id)
            .execute(&mut *tx)
            .await?;
    if claimed.rows_affected() == 0 {
        return Err(AppError::Unauthorized);
    }
    let firmware = store(
        &mut tx,
        &config,
        NewFirmware {
            hardware: permit.hardware,
            file_name: None,
            notes: permit.notes,
            image: &body,
            publish: false,
            uploaded_by: permit.user_id,
        },
    )
    .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(firmware)))
}

/// The image file, as it was uploaded. A draft exists for admins only.
pub async fn download_battery_firmware(
    State(pool): State<SqlitePool>,
    AuthUser(user): AuthUser,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let row: Option<(Vec<u8>, String)> =
        sqlx::query_as("SELECT image, version FROM batteryFirmware WHERE id = ? AND (? OR publishedAt IS NOT NULL)")
            .bind(id)
            .bind(user.role == "admin")
            .fetch_optional(&pool)
            .await?;
    let (image, version) =
        row.ok_or_else(|| AppError::NotFound("Firmware not found".to_string()))?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"moto-monitor-{version}.bin\""),
            ),
        ],
        image,
    )
        .into_response())
}

pub async fn delete_battery_firmware(
    State(pool): State<SqlitePool>,
    AdminUser(_admin): AdminUser,
    Path(id): Path<i64>,
) -> AppResult<Json<serde_json::Value>> {
    let deleted = sqlx::query("DELETE FROM batteryFirmware WHERE id = ?")
        .bind(id)
        .execute(&pool)
        .await?
        .rows_affected();
    if deleted == 0 {
        return Err(AppError::NotFound("Firmware not found".to_string()));
    }
    Ok(Json(serde_json::json!({ "message": "Firmware deleted" })))
}
