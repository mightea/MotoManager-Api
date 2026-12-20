use axum::{
    extract::{Query, State},
    Json,
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::SqlitePool;
use std::sync::Arc;
use uuid::Uuid;
use webauthn_rs::prelude::*;

use crate::{
    auth::{session, AuthUser, NotImpersonated},
    error::{AppError, AppResult},
    models::{Authenticator, Challenge},
};

#[derive(Debug, Deserialize)]
pub struct PasskeyOptionsQuery {
    pub username: Option<String>,
}

pub async fn register_options(
    State(pool): State<SqlitePool>,
    State(webauthn): State<Arc<Webauthn>>,
    AuthUser(user): AuthUser,
    _guard: NotImpersonated,
) -> AppResult<Json<Value>> {
    tracing::info!(
        "Passkey register options requested for user: {} (ID: {})",
        user.username,
        user.id
    );

    let user_unique_id =
        Uuid::parse_str(&format!("{:032x}", user.id)).unwrap_or_else(|_| Uuid::new_v4());

    let auths = sqlx::query_as::<_, Authenticator>("SELECT * FROM authenticators WHERE userId = ?")
        .bind(user.id)
        .fetch_all(&pool)
        .await?;

    let exclude_credentials = auths
        .iter()
        .filter_map(|a| {
            let passkey: Result<Passkey, _> = serde_json::from_slice(&a.public_key);
            passkey.ok().map(|pk| pk.cred_id().clone())
        })
        .collect::<Vec<_>>();

    let (options, challenge) = webauthn
        .start_passkey_registration(
            user_unique_id,
            &user.username,
            &user.name,
            Some(exclude_credentials),
        )
        .map_err(|e| AppError::Internal(format!("WebAuthn error: {}", e)))?;

    let challenge_json =
        serde_json::to_string(&challenge).map_err(|e| AppError::Internal(e.to_string()))?;
    let expires_at = (Utc::now() + chrono::Duration::minutes(5)).to_rfc3339();
    let challenge_id = Uuid::new_v4().to_string();

    tracing::info!(
        "Passkey register options generated for user {}: challengeId={}",
        user.username,
        challenge_id
    );

    prune_expired_challenges(&pool).await?;
    sqlx::query!(
        "INSERT INTO challenges (id, userId, challenge, expiresAt) VALUES (?, ?, ?, ?)",
        challenge_id,
        user.id,
        challenge_json,
        expires_at
    )
    .execute(&pool)
    .await?;

    Ok(Json(json!({
        "options": options,
        "challengeId": challenge_id,
    })))
}

#[derive(Debug, Deserialize)]
pub struct RegisterVerifyRequest {
    #[serde(rename = "challengeId")]
    pub challenge_id: String,
    pub response: RegisterPublicKeyCredential,
}

pub async fn register_verify(
    State(pool): State<SqlitePool>,
    State(webauthn): State<Arc<Webauthn>>,
    AuthUser(user): AuthUser,
    _guard: NotImpersonated,
    Json(body): Json<RegisterVerifyRequest>,
) -> AppResult<Json<Value>> {
    tracing::info!(
        "Passkey register verify requested for user: {} (ID: {})",
        user.username,
        user.id
    );

    let challenge_row = take_challenge(&pool, &body.challenge_id, Some(user.id)).await?;

    let challenge: PasskeyRegistration = serde_json::from_str(&challenge_row.challenge)
        .map_err(|e| AppError::Internal(e.to_string()))?;

    let passkey = webauthn
        .finish_passkey_registration(&body.response, &challenge)
        .map_err(|e| {
            tracing::error!("Passkey registration verification failed: {}", e);
            AppError::BadRequest("Verification failed".to_string())
        })?;

    let cred_id = passkey.cred_id();
    let auth_id = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        cred_id.as_slice(),
    );
    let passkey_json =
        serde_json::to_vec(&passkey).map_err(|e| AppError::Internal(e.to_string()))?;

    sqlx::query!(
        "INSERT INTO authenticators (id, userId, publicKey, counter, deviceType, backedUp, transports) 
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        auth_id, user.id, passkey_json, 0i64, "passkey", true, None::<String>
    )
    .execute(&pool)
    .await?;

    tracing::info!(
        "Passkey registered successfully for user: {} (ID: {})",
        user.username,
        user.id
    );
    Ok(Json(json!({ "verified": true })))
}

/// Claims a challenge for verification: deletes it and returns it in one
/// statement, so each challenge can be used at most once, even by concurrent
/// requests, and a failed attempt burns it too. Registration challenges are
/// bound to their user (`user_id`); login challenges have no user. Expired
/// challenges are rejected.
pub async fn take_challenge(
    pool: &SqlitePool,
    challenge_id: &str,
    user_id: Option<i64>,
) -> AppResult<Challenge> {
    let not_found = || AppError::BadRequest("Challenge not found".to_string());
    let row = sqlx::query_as::<_, Challenge>(
        "DELETE FROM challenges WHERE id = ? AND userId IS ? RETURNING *",
    )
    .bind(challenge_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(not_found)?;

    let expires_at = chrono::DateTime::parse_from_rfc3339(&row.expires_at)
        .map_err(|e| AppError::Internal(format!("Invalid challenge expiry: {e}")))?;
    if expires_at <= Utc::now() {
        tracing::warn!("Rejected expired passkey challenge {}", challenge_id);
        return Err(AppError::BadRequest("Challenge expired".to_string()));
    }
    Ok(row)
}

/// Challenges are deleted when consumed; ones never answered would otherwise
/// pile up forever (login-options is public).
async fn prune_expired_challenges(pool: &SqlitePool) -> AppResult<()> {
    sqlx::query("DELETE FROM challenges WHERE expiresAt < ?")
        .bind(Utc::now().to_rfc3339())
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn login_options(
    State(pool): State<SqlitePool>,
    State(webauthn): State<Arc<Webauthn>>,
    Query(query): Query<PasskeyOptionsQuery>,
) -> AppResult<Json<Value>> {
    tracing::info!(
        "Passkey login options requested for username: {:?}",
        query.username
    );

    let mut allow_credentials = Vec::new();

    let auths = if let Some(username) = query.username {
        sqlx::query_as::<_, Authenticator>(
            "SELECT a.* FROM authenticators a JOIN users u ON u.id = a.userId WHERE u.username = ?",
        )
        .bind(username)
        .fetch_all(&pool)
        .await?
    } else {
        // If no username, we allow all credentials we know about for this RP
        sqlx::query_as::<_, Authenticator>("SELECT * FROM authenticators")
            .fetch_all(&pool)
            .await?
    };

    for a in auths {
        if let Ok(passkey) = serde_json::from_slice::<Passkey>(&a.public_key) {
            allow_credentials.push(passkey);
        }
    }

    let (options, challenge) = webauthn
        .start_passkey_authentication(&allow_credentials)
        .map_err(|e| AppError::Internal(format!("WebAuthn error: {}", e)))?;

    let challenge_json =
        serde_json::to_string(&challenge).map_err(|e| AppError::Internal(e.to_string()))?;
    let expires_at = (Utc::now() + chrono::Duration::minutes(5)).to_rfc3339();
    let challenge_id = Uuid::new_v4().to_string();

    prune_expired_challenges(&pool).await?;
    sqlx::query!(
        "INSERT INTO challenges (id, challenge, expiresAt) VALUES (?, ?, ?)",
        challenge_id,
        challenge_json,
        expires_at
    )
    .execute(&pool)
    .await?;

    Ok(Json(json!({
        "options": options,
        "challengeId": challenge_id,
    })))
}

#[derive(Debug, Deserialize)]
pub struct LoginVerifyRequest {
    #[serde(rename = "challengeId")]
    pub challenge_id: String,
    pub response: PublicKeyCredential,
}

/// The `authenticators.id` key (standard base64) of the credential whose
/// signature was verified. Rejects a response whose `id` does not name that same
/// credential, so the unverified `id` string can never select another account.
pub fn verified_authenticator_id(
    response: &PublicKeyCredential,
    verified_cred_id: &[u8],
) -> AppResult<String> {
    use base64::Engine as _;
    let claimed = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(response.id.trim_end_matches('='))
        .map_err(|_| AppError::BadRequest("Invalid credential ID encoding".to_string()))?;
    if claimed != verified_cred_id || response.raw_id.as_slice() != verified_cred_id {
        tracing::warn!("Passkey login rejected: credential id does not match rawId");
        return Err(AppError::Unauthorized);
    }
    Ok(base64::engine::general_purpose::STANDARD.encode(verified_cred_id))
}

pub async fn login_verify(
    State(pool): State<SqlitePool>,
    State(webauthn): State<Arc<Webauthn>>,
    Json(body): Json<LoginVerifyRequest>,
) -> AppResult<Json<Value>> {
    tracing::info!("Passkey login verify requested");

    let challenge_row = take_challenge(&pool, &body.challenge_id, None).await?;

    let challenge: PasskeyAuthentication = serde_json::from_str(&challenge_row.challenge)
        .map_err(|e| AppError::Internal(format!("Failed to parse challenge JSON: {}", e)))?;

    // Verify first, then pick the account by the credential the library
    // actually checked the signature against (`rawId`). The separate,
    // client-supplied `id` string must never choose the user: an attacker could
    // sign with their own passkey and name a victim's credential there.
    let auth_result = webauthn
        .finish_passkey_authentication(&body.response, &challenge)
        .map_err(|e| {
            tracing::error!("Passkey login verification failed: {}", e);
            AppError::BadRequest("Verification failed".to_string())
        })?;
    let auth_id = verified_authenticator_id(&body.response, auth_result.cred_id().as_slice())?;

    let auth_row = sqlx::query_as::<_, Authenticator>("SELECT * FROM authenticators WHERE id = ?")
        .bind(&auth_id)
        .fetch_optional(&pool)
        .await?
        .ok_or_else(|| {
            tracing::error!("No authenticator found for ID: {}", auth_id);
            AppError::Unauthorized
        })?;

    let mut passkey: Passkey = serde_json::from_slice(&auth_row.public_key)
        .map_err(|e| AppError::Internal(format!("Failed to parse passkey: {}", e)))?;
    passkey.update_credential(&auth_result);

    let passkey_json =
        serde_json::to_vec(&passkey).map_err(|e| AppError::Internal(e.to_string()))?;

    let new_counter = auth_result.counter();
    sqlx::query!(
        "UPDATE authenticators SET counter = ?, publicKey = ? WHERE id = ?",
        new_counter,
        passkey_json,
        auth_id
    )
    .execute(&pool)
    .await?;

    let user_id = auth_row.user_id;
    let token = session::create_session(&pool, user_id).await?;

    tracing::info!("Passkey login successful for user ID: {}", user_id);
    Ok(Json(json!({
        "verified": true,
        "token": token,
    })))
}
