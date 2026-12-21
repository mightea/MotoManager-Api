//! Telemetry tokens for battery-monitor relays (`POST /api/telemetry/battery`).
//!
//! A third kind of credential next to sessions and API tokens, and the
//! weakest: it can post readings for its user and nothing else. It is never
//! accepted by `AuthUser` or on `/mcp`, so a token left in a Home Assistant
//! config or on a gateway in the garage cannot read or change fleet data.

use axum::{
    extract::{FromRef, FromRequestParts},
    http::request::Parts,
};
use chrono::{DateTime, Duration, Utc};
use rand::Rng;
use sqlx::{Row, SqlitePool};

use crate::{
    auth::{api_token::hash_token, extract_bearer_token, session},
    error::{AppError, AppResult},
};

/// Secrets look like `mmt_<48 hex chars>`.
pub const TELEMETRY_TOKEN_PREFIX: &str = "mmt_";
const TOKEN_RANDOM_BYTES: usize = 24;
const TOKEN_LEN: usize = TELEMETRY_TOKEN_PREFIX.len() + TOKEN_RANDOM_BYTES * 2;
const DISPLAY_PREFIX_LEN: usize = TELEMETRY_TOKEN_PREFIX.len() + 8;
/// A relay posts every few minutes; do not turn each post into a write.
const LAST_USED_REFRESH_MINUTES: i64 = 5;

pub const MAX_ACTIVE_TELEMETRY_TOKENS_PER_USER: i64 = 20;

pub fn generate_telemetry_token() -> String {
    let mut bytes = [0u8; TOKEN_RANDOM_BYTES];
    rand::rng().fill_bytes(&mut bytes);
    format!("{TELEMETRY_TOKEN_PREFIX}{}", hex::encode(bytes))
}

pub fn telemetry_display_prefix(token: &str) -> String {
    token.chars().take(DISPLAY_PREFIX_LEN).collect()
}

pub fn looks_like_telemetry_token(token: &str) -> bool {
    token.len() == TOKEN_LEN
        && token.starts_with(TELEMETRY_TOKEN_PREFIX)
        && token[TELEMETRY_TOKEN_PREFIX.len()..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
}

/// Who is posting readings: a relay with a telemetry token, or a logged-in
/// client (the iOS app relays with its session).
#[derive(Debug, Clone, Copy)]
pub struct TelemetrySender {
    pub user_id: i64,
}

async fn authenticate_telemetry_token(pool: &SqlitePool, token: &str) -> AppResult<i64> {
    let row = sqlx::query(
        "SELECT t.id, t.userId, t.lastUsedAt FROM telemetryTokens t \
         JOIN users u ON u.id = t.userId \
         WHERE t.tokenHash = ? AND t.revokedAt IS NULL",
    )
    .bind(hash_token(token))
    .fetch_optional(pool)
    .await?
    .ok_or(AppError::Unauthorized)?;

    let id: i64 = row.get("id");
    let user_id: i64 = row.get("userId");
    let last_used: Option<String> = row.get("lastUsedAt");

    let now = Utc::now();
    let stale = last_used
        .as_deref()
        .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
        .map(|t| now - t.with_timezone(&Utc) > Duration::minutes(LAST_USED_REFRESH_MINUTES))
        .unwrap_or(true);
    if stale {
        if let Err(e) = sqlx::query("UPDATE telemetryTokens SET lastUsedAt = ? WHERE id = ?")
            .bind(now.to_rfc3339())
            .bind(id)
            .execute(pool)
            .await
        {
            tracing::warn!("Failed to record use of telemetry token {}: {}", id, e);
        }
    }
    Ok(user_id)
}

impl<S> FromRequestParts<S> for TelemetrySender
where
    S: Send + Sync,
    SqlitePool: FromRef<S>,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let pool = SqlitePool::from_ref(state);
        let token = extract_bearer_token(&parts.headers).ok_or(AppError::Unauthorized)?;

        let user_id = if looks_like_telemetry_token(&token) {
            authenticate_telemetry_token(&pool, &token).await?
        } else {
            session::get_user_from_token(&pool, &token).await?.id
        };
        Ok(TelemetrySender { user_id })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::api_token::{generate_token, looks_like_api_token};

    #[test]
    fn telemetry_and_api_tokens_are_not_interchangeable() {
        let telemetry = generate_telemetry_token();
        assert!(looks_like_telemetry_token(&telemetry));
        assert!(!looks_like_api_token(&telemetry));
        assert!(!looks_like_telemetry_token(&generate_token()));
        assert_eq!(
            telemetry_display_prefix(&telemetry).len(),
            DISPLAY_PREFIX_LEN
        );
    }
}
