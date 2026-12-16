//! Accounts (ADR-0019): sign-up, sign-in, sign-out, password change, and claiming an
//! account that a join code created for a device.

use crate::AppState;
use crate::audit::{self, Event};
use crate::auth::{DeviceAuth, UserAuth, hash_password, issue_token, verify_password};
use crate::error::{ApiResult, AppError};
use crate::limits::ClientIp;
use crate::mirror::AccountEvent;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use nc_api::codes;
use nc_api::control::{
    ChangePasswordRequest, ClaimAccountRequest, DEVICE_ACCOUNT_DOMAIN, LoginRequest,
    RegisterAccountRequest, SessionResponse,
};
use nc_core::AccountId;
use sqlx::Row;
use std::sync::Arc;
use std::time::Duration;

fn validate_email(e: &str) -> Result<(), AppError> {
    let ok = e.len() <= 254
        && !e.chars().any(char::is_whitespace)
        && e.split_once('@').is_some_and(|(l, d)| {
            !l.is_empty() && d.contains('.') && !d.starts_with('.') && !d.ends_with('.')
        });
    if ok {
        Ok(())
    } else {
        Err(AppError::invalid("Enter a valid email address."))
    }
}

/// Passwords that pass the length rule but are guessed first.
const COMMON: &[&str] = &[
    "1234567890",
    "0123456789",
    "12345678910",
    "password12",
    "password123",
    "password1234",
    "qwertyuiop",
    "qwerty1234",
    "qwerty12345",
    "1q2w3e4r5t",
    "iloveyou12",
    "abcdefghij",
    "letmein123",
    "welcome123",
    "ncompute123",
];

pub(crate) fn validate_password(pw: &str, email: &str) -> Result<(), AppError> {
    let n = pw.chars().count();
    if n < 10 {
        return Err(AppError::invalid(
            "Use at least 10 characters for the password.",
        ));
    }
    if n > 128 {
        return Err(AppError::invalid(
            "Use at most 128 characters for the password.",
        ));
    }
    let lower = pw.to_lowercase();
    let first = lower.chars().next();
    if lower.chars().all(|c| Some(c) == first) || COMMON.contains(&lower.as_str()) {
        return Err(AppError::invalid(
            "This password is too easy to guess. Choose another.",
        ));
    }
    let email = email.trim().to_lowercase();
    let local = email.split('@').next().unwrap_or_default();
    if lower == email || (local.len() >= 4 && lower.contains(local)) {
        return Err(AppError::invalid(
            "The password must not contain your email address.",
        ));
    }
    Ok(())
}

fn validate_name(name: &str) -> Result<&str, AppError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 80 {
        return Err(AppError::invalid("Enter your name (up to 80 characters)."));
    }
    Ok(name)
}

fn rate_limited(wait: Duration) -> AppError {
    let min = wait.as_secs().div_ceil(60).max(1);
    AppError::new(
        StatusCode::TOO_MANY_REQUESTS,
        codes::RATE_LIMITED,
        format!(
            "Too many attempts. Try again in {min} minute{}.",
            if min == 1 { "" } else { "s" }
        ),
    )
}

async fn password_work<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, AppError> {
    static SLOTS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
        std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(4)));
    let permit = SLOTS.clone().try_acquire_owned().map_err(|_| {
        AppError::new(
            StatusCode::TOO_MANY_REQUESTS,
            codes::RATE_LIMITED,
            "The host is checking other passwords. Try again shortly.",
        )
    })?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(|e| anyhow::Error::from(e).into())
}

pub async fn register(
    State(s): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    Json(req): Json<RegisterAccountRequest>,
) -> ApiResult<SessionResponse> {
    s.limits.check_signup(ip).map_err(rate_limited)?;
    let email = req.email.trim();
    validate_email(email)?;
    validate_password(&req.password, email)?;
    let name = validate_name(&req.display_name)?;
    let id = AccountId::new();
    let hash = password_work(move || hash_password(&req.password)).await??;
    let mut tx = s.pool.begin().await?;
    sqlx::query("INSERT INTO accounts(id, email, display_name, password_hash) VALUES($1,$2,$3,$4)")
        .bind(id.0)
        .bind(email)
        .bind(name)
        .bind(hash)
        .execute(&mut *tx)
        .await
        .map_err(|e| match AppError::from(e) {
            e if e.status == StatusCode::CONFLICT => {
                AppError::conflict("An account with this email already exists. Sign in instead.")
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
    s.limits.signed_up(ip);
    if let Some(m) = s.mirror.get() {
        m.record(AccountEvent::new("register", id.0, email, Some(name)));
    }
    let (token, expires_at) =
        issue_token(&s.pool, "session", id, None, s.config.session_ttl).await?;
    Ok(Json(SessionResponse {
        account_id: id,
        email: email.to_string(),
        display_name: name.to_string(),
        token,
        expires_at,
    }))
}

pub async fn login(
    State(s): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    Json(req): Json<LoginRequest>,
) -> ApiResult<SessionResponse> {
    if req.email.len() > 254 || req.password.chars().take(129).count() > 128 {
        return Err(AppError::unauthorized("Wrong email or password."));
    }
    let key = req.email.trim().to_lowercase();
    // A locked account or address is refused before any password check.
    s.limits.check_login(&key, ip).map_err(rate_limited)?;
    let row = sqlx::query("SELECT id, email, display_name, password_hash FROM accounts WHERE lower(email) = lower($1)")
        .bind(req.email.trim())
        .fetch_optional(&s.pool)
        .await?;
    // Same error, and a full Argon2 verification either way, for unknown email and bad
    // password (no account-enumeration timing signal).
    static DUMMY: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| hash_password("ncompute-timing-equalizer").unwrap_or_default());
    let saved_phc: Option<String> = row.as_ref().map(|r| r.get(3));
    let candidate_phc = saved_phc.clone();
    let ok = password_work(move || {
        verify_password(&req.password, candidate_phc.as_deref().unwrap_or(&DUMMY))
    })
    .await?;
    let Some(row) = row.filter(|_| ok) else {
        s.limits.login_failed(&key, ip);
        return Err(AppError::unauthorized("Wrong email or password."));
    };
    let id = AccountId(row.get(0));
    let mut tx = s.pool.begin().await?;
    let current =
        sqlx::query("SELECT 1 FROM accounts WHERE id = $1 AND password_hash = $2 FOR UPDATE")
            .bind(id.0)
            .bind(saved_phc)
            .fetch_optional(&mut *tx)
            .await?
            .is_some();
    if !current {
        return Err(AppError::unauthorized("Wrong email or password."));
    }
    let (token, expires_at) =
        issue_token(&mut *tx, "session", id, None, s.config.session_ttl).await?;
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: Some(id),
            actor_device: None,
            action: "account.login",
            target: Some(format!("account:{id}")),
            detail: serde_json::json!({}),
        },
    )
    .await?;
    tx.commit().await?;
    s.limits.login_ok(&key);
    if let Some(m) = s.mirror.get() {
        let email: String = row.get(1);
        let name: String = row.get(2);
        m.record(AccountEvent::new("login", id.0, &email, Some(&name)));
    }
    Ok(Json(SessionResponse {
        account_id: id,
        email: row.get(1),
        display_name: row.get(2),
        token,
        expires_at,
    }))
}

/// A session for a computer's own account (made by a join code, ADR-0023), by the computer's
/// key: its password may be lost there. Accounts with an email and a password of their own
/// belong to a person and are never opened this way.
pub async fn device_session(
    State(s): State<Arc<AppState>>,
    dev: DeviceAuth,
) -> ApiResult<SessionResponse> {
    let mut tx = s.pool.begin().await?;
    let (email, name): (String, String) =
        sqlx::query_as("SELECT email, display_name FROM accounts WHERE id = $1 FOR UPDATE")
            .bind(dev.owner_id.0)
            .fetch_one(&mut *tx)
            .await?;
    if !email.to_lowercase().ends_with(DEVICE_ACCOUNT_DOMAIN) {
        return Err(AppError::forbidden(
            "This computer belongs to an account with a password: sign in with it.",
        ));
    }
    let (token, expires_at) = issue_token(
        &mut *tx,
        "session",
        dev.owner_id,
        None,
        s.config.session_ttl,
    )
    .await?;
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: Some(dev.owner_id),
            actor_device: Some(dev.device_id),
            action: "account.login",
            target: Some(format!("account:{}", dev.owner_id)),
            detail: serde_json::json!({ "by": "device key" }),
        },
    )
    .await?;
    tx.commit().await?;
    if let Some(m) = s.mirror.get() {
        m.record(AccountEvent::new(
            "login",
            dev.owner_id.0,
            &email,
            Some(&name),
        ));
    }
    Ok(Json(SessionResponse {
        account_id: dev.owner_id,
        email,
        display_name: name,
        token,
        expires_at,
    }))
}

/// End this session (the token stops working at once).
pub async fn logout(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
) -> Result<StatusCode, AppError> {
    sqlx::query("DELETE FROM tokens WHERE token_hash = $1 AND kind = 'session'")
        .bind(&user.token_hash)
        .execute(&s.pool)
        .await?;
    audit::append(
        &s.pool,
        Event {
            actor_account: Some(user.account_id),
            actor_device: None,
            action: "account.logout",
            target: Some(format!("account:{}", user.account_id)),
            detail: serde_json::json!({}),
        },
    )
    .await?;
    if let Some(m) = s.mirror.get() {
        m.record(AccountEvent::new(
            "logout",
            user.account_id.0,
            &user.email,
            None,
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Change the password; every other session of the account ends (devices keep working:
/// they authenticate with their own keys).
pub async fn change_password(
    State(s): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    user: UserAuth,
    Json(req): Json<ChangePasswordRequest>,
) -> Result<StatusCode, AppError> {
    let key = user.email.to_lowercase();
    s.limits.check_login(&key, ip).map_err(rate_limited)?;
    let phc: String = sqlx::query("SELECT password_hash FROM accounts WHERE id = $1")
        .bind(user.account_id.0)
        .fetch_one(&s.pool)
        .await?
        .get(0);
    let current = req.current_password.clone();
    let expected = phc.clone();
    if !password_work(move || verify_password(&current, &expected)).await? {
        s.limits.login_failed(&key, ip);
        // 403, not 401: the session is valid (401 means "sign in again" to clients).
        return Err(AppError::forbidden("The current password is wrong."));
    }
    validate_password(&req.new_password, &user.email)?;
    if req.new_password == req.current_password {
        return Err(AppError::invalid(
            "Choose a password different from the current one.",
        ));
    }
    let hash = password_work(move || hash_password(&req.new_password)).await??;
    let mut tx = s.pool.begin().await?;
    let updated =
        sqlx::query("UPDATE accounts SET password_hash = $2 WHERE id = $1 AND password_hash = $3")
            .bind(user.account_id.0)
            .bind(hash)
            .bind(phc)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    if updated == 0 {
        return Err(AppError::conflict("The account changed. Try again."));
    }
    sqlx::query(
        "DELETE FROM tokens WHERE account_id = $1 AND kind = 'session' AND token_hash <> $2",
    )
    .bind(user.account_id.0)
    .bind(&user.token_hash)
    .execute(&mut *tx)
    .await?;
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: Some(user.account_id),
            actor_device: None,
            action: "account.password_changed",
            target: Some(format!("account:{}", user.account_id)),
            detail: serde_json::json!({}),
        },
    )
    .await?;
    tx.commit().await?;
    s.limits.login_ok(&key);
    if let Some(m) = s.mirror.get() {
        m.record(AccountEvent::new(
            "password_changed",
            user.account_id.0,
            &user.email,
            None,
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Give a device account (made by a join code) a real email, name and password. Its
/// devices, rooms and jobs stay as they are.
pub async fn claim(
    State(s): State<Arc<AppState>>,
    user: UserAuth,
    Json(req): Json<ClaimAccountRequest>,
) -> ApiResult<serde_json::Value> {
    if !user.email.to_lowercase().ends_with(DEVICE_ACCOUNT_DOMAIN) {
        return Err(AppError::conflict(
            "This account already has an email address.",
        ));
    }
    let email = req.email.trim();
    validate_email(email)?;
    if email.to_lowercase().ends_with(DEVICE_ACCOUNT_DOMAIN) {
        return Err(AppError::invalid("Enter a valid email address."));
    }
    validate_password(&req.password, email)?;
    let name = validate_name(&req.display_name)?;
    let hash = password_work(move || hash_password(&req.password)).await??;
    let mut tx = s.pool.begin().await?;
    sqlx::query(
        "UPDATE accounts SET email = $2, display_name = $3, password_hash = $4 WHERE id = $1",
    )
    .bind(user.account_id.0)
    .bind(email)
    .bind(name)
    .bind(hash)
    .execute(&mut *tx)
    .await
    .map_err(|e| match AppError::from(e) {
        e if e.status == StatusCode::CONFLICT => {
            AppError::conflict("An account with this email already exists.")
        }
        e => e,
    })?;
    audit::append_tx(
        &mut tx,
        Event {
            actor_account: Some(user.account_id),
            actor_device: None,
            action: "account.claim",
            target: Some(format!("account:{}", user.account_id)),
            detail: serde_json::json!({}),
        },
    )
    .await?;
    tx.commit().await?;
    if let Some(m) = s.mirror.get() {
        m.record(AccountEvent::new(
            "claim",
            user.account_id.0,
            email,
            Some(name),
        ));
    }
    Ok(Json(serde_json::json!({
        "account_id": user.account_id,
        "email": email,
        "display_name": name,
    })))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_rules() {
        let email = "maria.lopez@example.org";
        assert!(validate_password("short", email).is_err());
        assert!(validate_password("aaaaaaaaaaaa", email).is_err());
        assert!(validate_password("Password123", email).is_err());
        assert!(validate_password("maria.lopez-2026", email).is_err());
        assert!(validate_password(&"x".repeat(129), email).is_err());
        assert!(validate_password("violet-harbour-71", email).is_ok());
    }

    #[test]
    fn email_rules() {
        assert!(validate_email("a@b.co").is_ok());
        for bad in ["", "a", "a@b", "@b.co", "a b@c.de", "a@.de", "a@de."] {
            assert!(validate_email(bad).is_err(), "{bad}");
        }
    }
}
