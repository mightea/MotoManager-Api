//! Unit of a motorcycle's instrument (migration 070).
//!
//! Stored distances are always kilometres; `odometerUnit` tells the clients
//! which unit to show and accept. This module switches the unit and, for a
//! bike whose mile readings had been typed into the km-only forms, converts
//! those readings once.

use axum::{
    extract::{Path, State},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{Sqlite, SqlitePool, Transaction};

use crate::{
    auth::AuthUser,
    error::{AppError, AppResult},
    handlers::{
        maintenance::{recalculate_fuel_chain, sync_now},
        motorcycles::{
            format_image_url, load_owned_motorcycle, motorcycle_json, validate_odometer_unit,
        },
        odometer_changes::{load_changes, offset_at},
    },
    models::OdometerChange,
};

const KM_PER_MILE: f64 = 1.609_344;

/// Whole kilometres for whole miles. Lossless: rounding the result back to
/// miles always gives the original value.
fn miles_to_km(miles: i64) -> i64 {
    (miles as f64 * KM_PER_MILE).round() as i64
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetOdometerUnitRequest {
    pub unit: String,
    /// The stored numbers are really miles: convert them to kilometres.
    /// Only valid when switching from "km" to "mi".
    #[serde(default)]
    pub convert_readings: bool,
}

pub async fn set_odometer_unit(
    State(pool): State<SqlitePool>,
    AuthUser(user): AuthUser,
    Path(motorcycle_id): Path<i64>,
    Json(body): Json<SetOdometerUnitRequest>,
) -> AppResult<Json<Value>> {
    load_owned_motorcycle(&pool, motorcycle_id, user.id).await?;
    let unit = validate_odometer_unit(Some(&body.unit))?
        .ok_or_else(|| AppError::BadRequest("unit is required".to_string()))?;
    if body.convert_readings && unit != "mi" {
        return Err(AppError::BadRequest(
            "convertReadings requires unit \"mi\"".to_string(),
        ));
    }

    let mut converted = 0;
    if body.convert_readings {
        let changes = load_changes(&pool, motorcycle_id).await?;
        let mut tx = pool.begin().await?;
        // The guard makes a repeated request fail instead of converting twice.
        let switched = sqlx::query(
            "UPDATE motorcycles SET odometerUnit = 'mi' WHERE id = ? AND odometerUnit = 'km'",
        )
        .bind(motorcycle_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if switched == 0 {
            return Err(AppError::BadRequest(
                "The odometer already counts in miles".to_string(),
            ));
        }
        converted = convert_readings(&mut tx, motorcycle_id, changes).await?;
        tx.commit().await?;
        recalculate_fuel_chain(&pool, motorcycle_id).await?;
    } else {
        sqlx::query("UPDATE motorcycles SET odometerUnit = ? WHERE id = ?")
            .bind(&unit)
            .bind(motorcycle_id)
            .execute(&pool)
            .await?;
    }

    tracing::info!(
        "Odometer unit of motorcycle {} set to {} ({} records converted)",
        motorcycle_id,
        unit,
        converted
    );
    let mut motorcycle = load_owned_motorcycle(&pool, motorcycle_id, user.id).await?;
    motorcycle.image = format_image_url(motorcycle.image);
    Ok(Json(json!({
        "motorcycle": motorcycle_json(&pool, motorcycle).await?,
        "convertedRecords": converted,
    })))
}

/// Converts every odometer value of the bike from miles to kilometres and
/// returns how many maintenance records and issues changed.
///
/// A record's instrument reading is converted on its own and the converted
/// offset added back, so the reading still shows as exactly the same miles.
/// Sync-enabled rows get a fresh `updatedAt` for offline clients.
async fn convert_readings(
    tx: &mut Transaction<'_, Sqlite>,
    motorcycle_id: i64,
    old_changes: Vec<OdometerChange>,
) -> AppResult<u64> {
    let now = sync_now();
    let mut new_changes = old_changes.clone();
    for change in &mut new_changes {
        change.reading_before = miles_to_km(change.reading_before);
        change.reading_after = miles_to_km(change.reading_after);
        sqlx::query(
            "UPDATE odometerChanges SET readingBefore = ?, readingAfter = ?, updatedAt = ? \
             WHERE id = ?",
        )
        .bind(change.reading_before)
        .bind(change.reading_after)
        .bind(&now)
        .bind(change.id)
        .execute(&mut **tx)
        .await?;
    }
    let to_km = |total: i64, date: Option<&str>| {
        let (old, new) = match date {
            Some(date) => (offset_at(&old_changes, date), offset_at(&new_changes, date)),
            None => (0, 0),
        };
        (miles_to_km(total - old) + new).max(0)
    };

    let mut converted = 0;
    let records: Vec<(i64, i64, String)> =
        sqlx::query_as("SELECT id, odo, date FROM maintenanceRecords WHERE motorcycleId = ?")
            .bind(motorcycle_id)
            .fetch_all(&mut **tx)
            .await?;
    for (id, odo, date) in records {
        converted +=
            sqlx::query("UPDATE maintenanceRecords SET odo = ?, updatedAt = ? WHERE id = ?")
                .bind(to_km(odo, Some(&date)))
                .bind(&now)
                .bind(id)
                .execute(&mut **tx)
                .await?
                .rows_affected();
    }
    let issues: Vec<(i64, i64, Option<String>)> =
        sqlx::query_as("SELECT id, odo, date FROM issues WHERE motorcycleId = ?")
            .bind(motorcycle_id)
            .fetch_all(&mut **tx)
            .await?;
    for (id, odo, date) in issues {
        converted += sqlx::query("UPDATE issues SET odo = ?, updatedAt = ? WHERE id = ?")
            .bind(to_km(odo, date.as_deref()))
            .bind(&now)
            .bind(id)
            .execute(&mut **tx)
            .await?
            .rows_affected();
    }
    let locations: Vec<(i64, i64, String)> = sqlx::query_as(
        "SELECT id, odometer, date FROM locationRecords \
         WHERE motorcycleId = ? AND odometer IS NOT NULL",
    )
    .bind(motorcycle_id)
    .fetch_all(&mut **tx)
    .await?;
    for (id, odo, date) in locations {
        sqlx::query("UPDATE locationRecords SET odometer = ? WHERE id = ?")
            .bind(to_km(odo, Some(&date)))
            .bind(id)
            .execute(&mut **tx)
            .await?;
    }

    // Totals without an instrument reading of their own.
    let (initial, manual, sale): (i64, Option<i64>, Option<i64>) =
        sqlx::query_as("SELECT initialOdo, manualOdo, saleOdo FROM motorcycles WHERE id = ?")
            .bind(motorcycle_id)
            .fetch_one(&mut **tx)
            .await?;
    sqlx::query("UPDATE motorcycles SET initialOdo = ?, manualOdo = ?, saleOdo = ? WHERE id = ?")
        .bind(miles_to_km(initial))
        .bind(manual.map(miles_to_km))
        .bind(sale.map(miles_to_km))
        .bind(motorcycle_id)
        .execute(&mut **tx)
        .await?;
    Ok(converted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_miles_survive_the_trip_through_kilometres() {
        assert_eq!(miles_to_km(48_000), 77_249);
        for miles in 0..1_000_000 {
            let back = (miles_to_km(miles) as f64 / KM_PER_MILE).round() as i64;
            assert_eq!(back, miles);
        }
    }
}
