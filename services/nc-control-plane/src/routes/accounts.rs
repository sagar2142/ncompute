use crate::AppState;
use crate::audit::{self, Event};
use crate::auth::{UserAuth, hash_password, issue_token, verify_password};
use crate::error::{ApiResult, AppError};
use axum::Json;
use axum::extract::State;
use nc_api::control::{LoginRequest, RegisterAccountRequest, SessionResponse};
use nc_core::AccountId;
use sqlx::Row;
use std::sync::Arc;

fn validate_email(e: &str) -> Result<(), AppError> {
    let ok = e.len() <= 254
        && e.split_once('@')
            .is_some_and(|(l, d)| !l.is_empty() && d.contains('.'));
    if ok {
        Ok(())
    } else {
        Err(AppError::invalid("invalid email"))
    }
}

pub async fn register(
    State(s): State<Arc<AppState>>,
    Json(req): Json<RegisterAccountRequest>,
) -> ApiResult<SessionResponse> {
    validate_email(&req.email)?;
    if req.password.chars().count() < 10 {
        return Err(AppError::invalid("password must be at least 10 characters"));
    }
    let name = req.display_name.trim();
    if name.is_empty() || name.len() > 80 {
        return Err(AppError::invalid("display name must be 1–80 characters"));
    }
    let id = AccountId::new();
    let hash = hash_password(&req.password)?;
    let mut tx = s.pool.begin().await?;
    sqlx::query("INSERT INTO accounts(id, email, display_name, password_hash) VALUES($1,$2,$3,$4)")
        .bind(id.0)
        .bind(req.email.trim())
        .bind(name)
        .bind(hash)
        .execute(&mut *tx)
        .await
        .map_err(|e| match AppError::from(e) {
            e if e.status == axum::http::StatusCode::CONFLICT => {
                AppError::conflict("email already registered")
            }
            e => e,
        })?;
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: Some(id),
            actor_device: None,
            action: "account.register",
            target: Some(format!("account:{id}")),
            detail: serde_json::json!({}),
        },
    )
    .await?;
    tx.commit().await?;
    let (token, expires_at) =
        issue_token(&s.pool, "session", id, None, s.config.session_ttl).await?;
    Ok(Json(SessionResponse {
        account_id: id,
        email: req.email.trim().to_string(),
        display_name: name.to_string(),
        token,
        expires_at,
    }))
}

pub async fn login(
    State(s): State<Arc<AppState>>,
    Json(req): Json<LoginRequest>,
) -> ApiResult<SessionResponse> {
    let row = sqlx::query("SELECT id, email, display_name, password_hash FROM accounts WHERE lower(email) = lower($1)")
        .bind(req.email.trim())
        .fetch_optional(&s.pool)
        .await?;
    // Same error, and a full Argon2 verification either way, for unknown email and bad
    // password (no account-enumeration timing signal).
    static DUMMY: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| hash_password("ncompute-timing-equalizer").unwrap_or_default());
    let phc: String = row
        .as_ref()
        .map(|r| r.get(3))
        .unwrap_or_else(|| DUMMY.clone());
    let ok = verify_password(&req.password, &phc);
    let Some(row) = row.filter(|_| ok) else {
        return Err(AppError::unauthorized("invalid email or password"));
    };
    let id = AccountId(row.get(0));
    let (token, expires_at) =
        issue_token(&s.pool, "session", id, None, s.config.session_ttl).await?;
    audit::append(
        &s.pool,
        Event {
            actor_account: Some(id),
            actor_device: None,
            action: "account.login",
            target: Some(format!("account:{id}")),
            detail: serde_json::json!({}),
        },
    )
    .await?;
    Ok(Json(SessionResponse {
        account_id: id,
        email: row.get(1),
        display_name: row.get(2),
        token,
        expires_at,
    }))
}

pub async fn me(State(s): State<Arc<AppState>>, user: UserAuth) -> ApiResult<serde_json::Value> {
    let row = sqlx::query("SELECT display_name, created_at FROM accounts WHERE id = $1")
        .bind(user.account_id.0)
        .fetch_one(&s.pool)
        .await?;
    Ok(Json(serde_json::json!({
        "account_id": user.account_id,
        "email": user.email,
        "display_name": row.get::<String, _>(0),
        "created_at": row.get::<chrono::DateTime<chrono::Utc>, _>(1),
    })))
}
