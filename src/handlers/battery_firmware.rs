//! Firmware images for moto-monitor boards (migration 067).
//!
//! An admin uploads the signed MCUboot image the firmware build writes
//! (`zephyr.signed.bin`). The clients list the images for a board variant and
//! download one to load it into the board over Bluetooth. The server only
//! stores and hands out: the board itself checks the signature.

use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use crate::{
    auth::{AdminUser, AuthUser},
    error::{AppError, AppResult},
    models::BatteryFirmware,
};

/// The application slot of the boards is well below this.
pub const MAX_FIRMWARE_BYTES: usize = 2 * 1024 * 1024;
const MAX_NOTES_LEN: usize = 1000;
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

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub hardware: Option<i64>,
}

/// The images, newest version first; `?hardware=` keeps one board variant.
pub async fn list_battery_firmware(
    State(pool): State<SqlitePool>,
    AuthUser(_user): AuthUser,
    Query(query): Query<ListQuery>,
) -> AppResult<Json<Vec<BatteryFirmware>>> {
    let firmware = sqlx::query_as::<_, BatteryFirmware>(
        "SELECT id, hardware, version, fileName, size, sha256, notes, createdAt \
         FROM batteryFirmware WHERE (?1 IS NULL OR hardware = ?1) \
         ORDER BY versionCode DESC, id DESC",
    )
    .bind(query.hardware)
    .fetch_all(&pool)
    .await?;
    Ok(Json(firmware))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadQuery {
    pub hardware: Option<i64>,
    pub file_name: Option<String>,
    pub notes: Option<String>,
}

/// Stores an image. The body is the file itself; the version comes from its
/// header. One version exists once per board variant.
pub async fn upload_battery_firmware(
    State(pool): State<SqlitePool>,
    AdminUser(admin): AdminUser,
    Query(query): Query<UploadQuery>,
    body: Bytes,
) -> AppResult<(StatusCode, Json<BatteryFirmware>)> {
    if body.len() > MAX_FIRMWARE_BYTES {
        return Err(AppError::BadRequest("Das Image ist zu gross.".to_string()));
    }
    let (version, version_code) = image_version(&body)?;
    let hardware = query.hardware.unwrap_or(0);
    if !(0..=255).contains(&hardware) {
        return Err(AppError::BadRequest(
            "Unbekannte Hardware-Variante.".to_string(),
        ));
    }

    let exists: Option<i64> =
        sqlx::query_scalar("SELECT id FROM batteryFirmware WHERE hardware = ? AND version = ?")
            .bind(hardware)
            .bind(&version)
            .fetch_optional(&pool)
            .await?;
    if exists.is_some() {
        return Err(AppError::Conflict(format!(
            "Version {version} gibt es für diese Hardware schon."
        )));
    }

    let id = sqlx::query(
        "INSERT INTO batteryFirmware \
         (hardware, version, versionCode, fileName, size, sha256, notes, image, uploadedBy) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(hardware)
    .bind(&version)
    .bind(version_code)
    .bind(trimmed(query.file_name, MAX_FILE_NAME_LEN))
    .bind(body.len() as i64)
    .bind(hex::encode(Sha256::digest(&body)))
    .bind(trimmed(query.notes, MAX_NOTES_LEN))
    .bind(body.as_ref())
    .bind(admin.id)
    .execute(&pool)
    .await?
    .last_insert_rowid();

    let firmware = sqlx::query_as::<_, BatteryFirmware>(
        "SELECT id, hardware, version, fileName, size, sha256, notes, createdAt \
         FROM batteryFirmware WHERE id = ?",
    )
    .bind(id)
    .fetch_one(&pool)
    .await?;
    Ok((StatusCode::CREATED, Json(firmware)))
}

/// The image file, as it was uploaded.
pub async fn download_battery_firmware(
    State(pool): State<SqlitePool>,
    AuthUser(_user): AuthUser,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let row: Option<(Vec<u8>, String)> =
        sqlx::query_as("SELECT image, version FROM batteryFirmware WHERE id = ?")
            .bind(id)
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
