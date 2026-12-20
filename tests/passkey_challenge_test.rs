//! Passkey challenges are single-use, expire, and are bound to their purpose.

use chrono::{Duration, Utc};
use moto_manager_api::{error::AppError, handlers::passkey::take_challenge};
use sqlx::sqlite::SqlitePoolOptions;
use sqlx::SqlitePool;

async fn setup() -> (SqlitePool, i64) {
    let pool = SqlitePoolOptions::new()
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    let user_id = sqlx::query(
        "INSERT INTO users (email, username, name, passwordHash, role) VALUES ('a@x.ch', 'a', 'A', 'x', 'user')",
    )
    .execute(&pool)
    .await
    .unwrap()
    .last_insert_rowid();
    (pool, user_id)
}

async fn insert(pool: &SqlitePool, id: &str, user_id: Option<i64>, expires_in: Duration) {
    sqlx::query("INSERT INTO challenges (id, userId, challenge, expiresAt) VALUES (?, ?, '{}', ?)")
        .bind(id)
        .bind(user_id)
        .bind((Utc::now() + expires_in).to_rfc3339())
        .execute(pool)
        .await
        .unwrap();
}

fn message(err: AppError) -> String {
    match err {
        AppError::BadRequest(msg) => msg,
        other => panic!("expected BadRequest, got {other:?}"),
    }
}

#[tokio::test]
async fn login_challenge_can_be_used_only_once() {
    let (pool, _) = setup().await;
    insert(&pool, "c1", None, Duration::minutes(5)).await;

    assert_eq!(take_challenge(&pool, "c1", None).await.unwrap().id, "c1");
    let again = take_challenge(&pool, "c1", None).await.unwrap_err();
    assert_eq!(message(again), "Challenge not found");
}

#[tokio::test]
async fn expired_challenge_is_rejected_and_removed() {
    let (pool, _) = setup().await;
    insert(&pool, "old", None, Duration::minutes(-1)).await;

    let err = take_challenge(&pool, "old", None).await.unwrap_err();
    assert_eq!(message(err), "Challenge expired");
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM challenges")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn challenges_are_bound_to_their_user() {
    let (pool, user_id) = setup().await;
    insert(&pool, "reg", Some(user_id), Duration::minutes(5)).await;
    insert(&pool, "login", None, Duration::minutes(5)).await;

    // A login cannot claim a registration challenge, nor another user's.
    assert!(take_challenge(&pool, "reg", None).await.is_err());
    assert!(take_challenge(&pool, "reg", Some(user_id + 1))
        .await
        .is_err());
    // A registration cannot claim a login challenge.
    assert!(take_challenge(&pool, "login", Some(user_id)).await.is_err());
    // The rightful owners still can.
    assert!(take_challenge(&pool, "reg", Some(user_id)).await.is_ok());
    assert!(take_challenge(&pool, "login", None).await.is_ok());
}

// Regression: login_verify used to choose the account from the client-supplied
// `id` string while the signature was checked against `rawId`, so an attacker
// could sign with their own passkey and log in as any other user.
mod credential_binding {
    use moto_manager_api::{error::AppError, handlers::passkey::verified_authenticator_id};
    use webauthn_rs::prelude::PublicKeyCredential;

    fn credential(id: &str, raw_id: &str) -> PublicKeyCredential {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "rawId": raw_id,
            "response": {
                "authenticatorData": "AA",
                "clientDataJSON": "AA",
                "signature": "AA",
                "userHandle": null
            },
            "type": "public-key"
        }))
        .unwrap()
    }

    const ATTACKER: &[u8] = b"attacker-credential";
    const VICTIM: &[u8] = b"victim-credential";

    fn b64url(bytes: &[u8]) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    }

    #[test]
    fn id_naming_another_credential_is_rejected() {
        let forged = credential(&b64url(VICTIM), &b64url(ATTACKER));
        let err = verified_authenticator_id(&forged, ATTACKER).unwrap_err();
        assert!(matches!(err, AppError::Unauthorized), "got {err:?}");
    }

    #[test]
    fn matching_credential_maps_to_its_standard_base64_key() {
        use base64::Engine as _;
        let honest = credential(&b64url(ATTACKER), &b64url(ATTACKER));
        assert_eq!(
            verified_authenticator_id(&honest, ATTACKER).unwrap(),
            base64::engine::general_purpose::STANDARD.encode(ATTACKER)
        );
        // A verified credential that differs from rawId is refused too.
        assert!(verified_authenticator_id(&honest, VICTIM).is_err());
    }
}
