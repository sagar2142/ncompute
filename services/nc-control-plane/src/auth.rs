//! Passwords (Argon2id), opaque bearer tokens (stored as BLAKE3 hashes), request extractors.

use crate::AppState;
use crate::error::AppError;
use argon2::Argon2;
use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::extract::FromRequestParts;
use axum::http::header;
use axum::http::request::Parts;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use nc_core::{AccountId, DeviceId};
use rand::RngCore;
use sqlx::Row;
use std::sync::Arc;

pub fn hash_password(pw: &str) -> anyhow::Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(pw.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| anyhow::anyhow!("argon2: {e}"))
}

pub fn verify_password(pw: &str, phc: &str) -> bool {
    PasswordHash::new(phc)
        .is_ok_and(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok())
}

pub fn new_token() -> String {
    let mut b = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

pub fn token_hash(t: &str) -> Vec<u8> {
    blake3::hash(t.as_bytes()).as_bytes().to_vec()
}

pub async fn issue_token<'e>(
    db: impl sqlx::Executor<'e, Database = sqlx::Postgres>,
    kind: &str,
    account: AccountId,
    device: Option<DeviceId>,
    ttl: chrono::Duration,
) -> Result<(String, DateTime<Utc>), AppError> {
    let token = new_token();
    let expires = Utc::now() + ttl;
    sqlx::query("INSERT INTO tokens(token_hash, kind, account_id, device_id, expires_at) VALUES($1,$2,$3,$4,$5)")
        .bind(token_hash(&token))
        .bind(kind)
        .bind(account.0)
        .bind(device.map(|d| d.0))
        .bind(expires)
        .execute(db)
        .await?;
    Ok((token, expires))
}

pub(crate) async fn maintain(pool: sqlx::PgPool) {
    let mut ticks = tokio::time::interval(std::time::Duration::from_secs(60));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        for sql in [
            "DELETE FROM device_challenges WHERE id IN (SELECT id FROM device_challenges WHERE expires_at <= now() ORDER BY expires_at LIMIT 5000 FOR UPDATE SKIP LOCKED)",
            "DELETE FROM tokens WHERE token_hash IN (SELECT token_hash FROM tokens WHERE expires_at <= now() ORDER BY expires_at LIMIT 5000 FOR UPDATE SKIP LOCKED)",
        ] {
            if let Err(error) = sqlx::query(sql).execute(&pool).await {
                tracing::warn!(%error, "could not remove expired credentials");
            }
        }
    }
}

fn bearer(parts: &Parts) -> Option<&str> {
    parts
        .headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

/// An authenticated user session.
#[derive(Debug, Clone)]
pub struct UserAuth {
    pub account_id: AccountId,
    pub email: String,
    /// Hash of the session token used for this request (sign-out ends exactly this one).
    pub token_hash: Vec<u8>,
}

impl FromRequestParts<Arc<AppState>> for UserAuth {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        s: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let t = bearer(parts).ok_or_else(|| AppError::unauthorized("missing bearer token"))?;
        let row = sqlx::query(
            "SELECT a.id, a.email FROM tokens t JOIN accounts a ON a.id = t.account_id
             WHERE t.token_hash = $1 AND t.kind = 'session' AND t.expires_at > now()",
        )
        .bind(token_hash(t))
        .fetch_optional(&s.pool)
        .await?
        .ok_or_else(|| AppError::unauthorized("invalid or expired session"))?;
        Ok(Self {
            account_id: AccountId(row.get(0)),
            email: row.get(1),
            token_hash: token_hash(t),
        })
    }
}

/// An authenticated, non-revoked device.
#[derive(Debug, Clone)]
pub struct DeviceAuth {
    pub device_id: DeviceId,
    pub owner_id: AccountId,
}

impl FromRequestParts<Arc<AppState>> for DeviceAuth {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        s: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let t = bearer(parts).ok_or_else(|| AppError::unauthorized("missing bearer token"))?;
        let row = sqlx::query(
            "SELECT d.id, d.owner_id FROM tokens t JOIN devices d ON d.id = t.device_id
             WHERE t.token_hash = $1 AND t.kind = 'device' AND t.expires_at > now() AND d.revoked_at IS NULL",
        )
        .bind(token_hash(t))
        .fetch_optional(&s.pool)
        .await?
        .ok_or_else(|| AppError::unauthorized("invalid, expired or revoked device token"))?;
        Ok(Self {
            device_id: DeviceId(row.get(0)),
            owner_id: AccountId(row.get(1)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_roundtrip() {
        let h = hash_password("correct horse battery staple").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(verify_password("correct horse battery staple", &h));
        assert!(!verify_password("wrong", &h));
    }

    #[test]
    fn tokens_are_unique_and_hashed() {
        let a = new_token();
        let b = new_token();
        assert_ne!(a, b);
        assert_eq!(token_hash(&a).len(), 32);
        assert_ne!(token_hash(&a), a.as_bytes());
    }
}
