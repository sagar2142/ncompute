//! Optional Ncompute account session. Local group credentials live in control.rs.

use crate::{api::AppError, control, state::Shared};
use axum::{Json, extract::State, http::StatusCode};
use nc_api::{
    control::{DEVICE_ACCOUNT_DOMAIN, LoginRequest, SessionResponse},
    local::ConnectedAccount,
};
use serde::{Deserialize, Serialize};

const SESSION: &str = "account.connection";

#[derive(Deserialize, Serialize)]
struct AccountSession {
    server: String,
    token: String,
}

fn server() -> Result<&'static str, AppError> {
    control::account_server().ok_or_else(|| {
        AppError::unavailable("Ncompute account connection is disabled in this release.")
    })
}

async fn saved_token(s: &Shared, server: &str) -> anyhow::Result<Option<String>> {
    let Some(stored) = s.db.get_setting(SESSION).await? else {
        return Ok(None);
    };
    let session = control::unseal(&stored)
        .ok()
        .and_then(|(json, _)| serde_json::from_str::<AccountSession>(&json).ok());
    Ok(session.filter(|s| s.server == server).map(|s| s.token))
}

pub async fn profile(State(s): State<Shared>) -> Result<Json<Option<ConnectedAccount>>, AppError> {
    let server = server()?;
    let _connection = s.account_connection.lock().await;
    let Some(token) = saved_token(&s, server).await? else {
        return Ok(Json(None));
    };
    let response = control::client_with_pin(&s, None)
        .get(format!("{server}/v1/me"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(control::ControlError::from)?;
    if response.status() == StatusCode::UNAUTHORIZED {
        s.db.delete_setting(SESSION).await?;
        return Ok(Json(None));
    }
    let profile: ConnectedAccount = control::decode(response).await?;
    Ok(Json(Some(profile)))
}

pub async fn connect(
    State(s): State<Shared>,
    Json(mut request): Json<LoginRequest>,
) -> Result<StatusCode, AppError> {
    let server = server()?;
    request.email = request.email.trim().to_owned();
    if request.email.is_empty() || request.password.is_empty() {
        return Err(AppError::invalid("Enter your email address and password."));
    }
    if request
        .email
        .to_ascii_lowercase()
        .ends_with(DEVICE_ACCOUNT_DOMAIN)
    {
        return Err(AppError::invalid(
            "Use your Ncompute account email address.",
        ));
    }
    let _connection = s.account_connection.lock().await;
    let response = control::client_with_pin(&s, None)
        .post(format!("{server}/v1/auth/login"))
        .json(&request)
        .send()
        .await
        .map_err(control::ControlError::from)?;
    let session: SessionResponse = control::decode(response).await?;
    let signed_in = AccountSession {
        server: server.into(),
        token: session.token,
    };
    let stored = control::seal(&serde_json::to_string(&signed_in).map_err(anyhow::Error::from)?)?;
    s.db.set_setting(SESSION, &stored).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn disconnect(State(s): State<Shared>) -> Result<StatusCode, AppError> {
    let server = server()?;
    let _connection = s.account_connection.lock().await;
    let token = saved_token(&s, server).await?;
    s.db.delete_setting(SESSION).await?;
    if let Some(token) = token {
        // Signing out here also revokes the session when the server is reachable.
        let result = control::client_with_pin(&s, None)
            .post(format!("{server}/v1/auth/logout"))
            .bearer_auth(token)
            .send()
            .await;
        if !result.is_ok_and(|response| response.status().is_success()) {
            tracing::warn!("could not end the Ncompute account session on the server");
        }
    }
    Ok(StatusCode::NO_CONTENT)
}
