//! Agent ↔ control plane client: sign-in, device registration, device auth, heartbeats.

use crate::state::Shared;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use chrono::Utc;
use nc_api::ApiError;
use nc_api::control::*;
use nc_api::local::{SignInRequest, SignInResponse};
use nc_core::job::PYTORCH_CUDA_IMAGE;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum ControlError {
    #[error("not signed in to a control plane")]
    NotSignedIn,
    #[error("control plane returned {status}: {}", error.message)]
    Api { status: u16, error: ApiError },
    #[error("network: {0}")]
    Http(#[from] reqwest::Error),
    #[error("{0}")]
    Other(String),
}

const K_URL: &str = "control.url";
const K_EMAIL: &str = "control.email";
const K_NAME: &str = "control.display_name";
const K_SESSION: &str = "control.session_token";
const K_DEVICE: &str = "control.device_id";
const K_PIN: &str = "control.pin";
/// Legacy password slot. Restore moves it to the credentials for its group host.
const K_AUTO_PASSWORD: &str = "control.auto_password";
/// The account last signed in on this device (kept after sign-out, to fill in the form).
const K_LAST_EMAIL: &str = "control.last_email";
/// Set when the owner disconnected this computer: no automatic sign-in until it joins again.
const K_DISCONNECTED: &str = "control.disconnected";
/// Prefix of a DPAPI-protected setting value (base64 ciphertext follows).
const PROTECTED: &str = "dpapi:";

/// Session tokens are bearer credentials (threat model T10): on Windows they are stored
/// DPAPI-protected for the current user, like the device key.
pub(crate) fn seal(secret: &str) -> anyhow::Result<String> {
    use base64::Engine as _;
    if !nc_identity::keystore::protects_at_rest() {
        return Ok(secret.to_string());
    }
    let c = nc_identity::keystore::protect(secret.as_bytes())?;
    Ok(format!(
        "{PROTECTED}{}",
        base64::engine::general_purpose::STANDARD.encode(c)
    ))
}

/// Returns the secret and whether it was stored in the clear (to be re-sealed).
pub(crate) fn unseal(stored: &str) -> anyhow::Result<(String, bool)> {
    use base64::Engine as _;
    let Some(b64) = stored.strip_prefix(PROTECTED) else {
        return Ok((
            stored.to_string(),
            nc_identity::keystore::protects_at_rest(),
        ));
    };
    let c = base64::engine::general_purpose::STANDARD.decode(b64)?;
    let plain = nc_identity::keystore::unprotect(&c)?;
    Ok((String::from_utf8(plain)?, false))
}

pub(crate) fn client(s: &Shared) -> reqwest::Client {
    let pin = s.control.read().pin.clone();
    client_with_pin(s, pin.as_deref())
}

/// A control-plane client for long-running loops: rebuilt whenever the pinned key changes
/// (the device signs in, or joins another control plane), so a loop never keeps a client
/// made before the pin existed.
pub(crate) struct LoopClient {
    pin: Option<Vec<u8>>,
    timeout: Duration,
    http: reqwest::Client,
}

impl LoopClient {
    pub fn new(s: &Shared, timeout: Duration) -> Self {
        let pin = s.control.read().pin.clone();
        Self {
            http: client_with(s, pin.as_deref(), timeout),
            pin,
            timeout,
        }
    }

    pub fn get(&mut self, s: &Shared) -> reqwest::Client {
        let pin = s.control.read().pin.clone();
        if pin != self.pin {
            self.http = client_with(s, pin.as_deref(), self.timeout);
            self.pin = pin;
        }
        self.http.clone()
    }
}

/// With a pin, the control plane must present exactly that key (ADR-0018); otherwise the
/// usual web PKI applies.
pub(crate) fn client_with_pin(s: &Shared, pin: Option<&[u8]>) -> reqwest::Client {
    let t = Duration::from_secs(u64::from(s.config.control.request_timeout_s));
    client_with(s, pin, t)
}

/// A pinned client with a longer timeout (large downloads such as app updates).
pub(crate) fn client_with_timeout(s: &Shared, timeout: Duration) -> reqwest::Client {
    let pin = s.control.read().pin.clone();
    client_with(s, pin.as_deref(), timeout)
}

fn client_with(_s: &Shared, pin: Option<&[u8]>, timeout: Duration) -> reqwest::Client {
    let mut b = reqwest::Client::builder()
        .timeout(timeout)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("nc-agent/", env!("CARGO_PKG_VERSION")));
    if let Some(pin) = pin {
        let tls = nc_transport::tls::pinned_https_client(pin).unwrap_or_else(|e| {
            tracing::error!(error = %e, "invalid saved control plane pin");
            nc_transport::tls::denying_https_client()
        });
        b = b.https_only(true).use_preconfigured_tls(tls);
    }
    b.build()
        .expect("valid control plane HTTP client configuration")
}

pub(crate) async fn decode<T: DeserializeOwned>(
    resp: reqwest::Response,
) -> Result<T, ControlError> {
    let status = resp.status();
    if status == reqwest::StatusCode::NO_CONTENT {
        return serde_json::from_value(serde_json::Value::Null)
            .map_err(|e| ControlError::Other(e.to_string()));
    }
    if status.is_success() {
        return Ok(resp.json().await?);
    }
    let error = resp
        .json::<ApiError>()
        .await
        .unwrap_or_else(|_| ApiError::new("HTTP", status.canonical_reason().unwrap_or("error")));
    Err(ControlError::Api {
        status: status.as_u16(),
        error,
    })
}

/// `https://` always; plain `http://` to localhost, or (with `allow_lan`) to a private IPv4
/// address such as a laptop on the same Wi-Fi.
fn control_url_allowed(base: &str, allow_lan: bool) -> bool {
    if base.chars().any(|c| c.is_control() || c == '\\') {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(base) else {
        return false;
    };
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    match (url.scheme(), url.host_str()) {
        ("https", Some(_)) => true,
        ("http", Some("127.0.0.1" | "localhost" | "[::1]")) => true,
        ("http", Some(host)) if allow_lan => host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_private()),
        _ => false,
    }
}

/// Restore persisted sign-in state at startup.
pub async fn restore(s: &Shared) -> anyhow::Result<()> {
    let url =
        s.db.get_setting(K_URL)
            .await?
            .filter(|url| control_url_allowed(url, s.config.allow_http_lan));
    let email = s.db.get_setting(K_EMAIL).await?;
    let name = s.db.get_setting(K_NAME).await?;
    let session = match s.db.get_setting(K_SESSION).await? {
        None => None,
        Some(stored) => match unseal(&stored) {
            Ok((token, legacy)) => {
                if legacy {
                    s.db.set_setting(K_SESSION, &seal(&token)?).await?;
                    tracing::info!("stored session token migrated to DPAPI protection");
                }
                Some(token)
            }
            Err(e) => {
                // Protected by another Windows account or machine (a copied data dir):
                // unusable here. The owner signs in again.
                tracing::warn!(error = %e, "stored session token cannot be decrypted; sign in again");
                s.db.delete_setting(K_SESSION).await?;
                None
            }
        },
    };
    let device =
        s.db.get_setting(K_DEVICE)
            .await?
            .and_then(|d| d.parse().ok());
    let pin = s.db.get_setting(K_PIN)
            .await?
            // Preserve the presence of a pin even when its saved value is malformed.
            .map(|h| hex::decode(h).unwrap_or_default());
    if let (Some(url), Some(email), Some(password)) = (
        url.as_deref(),
        s.db.get_setting(K_LAST_EMAIL).await?,
        s.db.get_setting(K_AUTO_PASSWORD).await?,
    ) {
        let key = credentials_key(url, pin.as_deref());
        if s.db.get_setting(&key).await?.is_none() {
            s.db.set_setting(&key, &serde_json::to_string(&(email, password))?)
                .await?;
        }
        s.db.delete_setting(K_AUTO_PASSWORD).await?;
    }
    let mut c = s.control.write();
    c.url = url;
    c.pin = pin;
    c.account_email = email;
    c.display_name = name;
    c.session_token = session;
    c.device_id = device;
    Ok(())
}

pub async fn sign_in(s: &Shared, req: SignInRequest) -> Result<SignInResponse, ControlError> {
    let base = req.control_plane_url.trim_end_matches('/').to_string();
    if !control_url_allowed(&base, s.config.allow_http_lan) {
        return Err(ControlError::Other(if s.config.allow_http_lan {
            "control plane URL must use https://, or plain http:// to localhost or a private LAN address".into()
        } else {
            "control plane URL must use https:// (plain http is allowed only for localhost development, or on a private LAN with --allow-http-lan)".into()
        }));
    }
    let pin = match req.control_plane_pin.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(h) => {
            let b = hex::decode(h).map_err(|_| ControlError::Other("invalid pin".into()))?;
            if !(16..=32).contains(&b.len()) {
                return Err(ControlError::Other("invalid pin".into()));
            }
            Some(b)
        }
    };
    if pin.is_some() && !base.starts_with("https://") {
        return Err(ControlError::Other(
            "a pinned control plane uses https://".into(),
        ));
    }
    let http = client_with_pin(s, pin.as_deref());
    if req.create_account {
        let body = RegisterAccountRequest {
            email: req.email.clone(),
            password: req.password.clone(),
            display_name: req
                .display_name
                .clone()
                .unwrap_or_else(|| req.email.clone()),
        };
        let r = http
            .post(format!("{base}/v1/accounts"))
            .json(&body)
            .send()
            .await?;
        let _: SessionResponse = decode(r).await?;
    }
    let r = http
        .post(format!("{base}/v1/auth/login"))
        .json(&LoginRequest {
            email: req.email.clone(),
            password: req.password,
        })
        .send()
        .await?;
    let session: SessionResponse = decode(r).await?;
    enter(s, &http, base, pin, session).await
}

/// With a session of an account on the host at `base`: register this computer to the account
/// and remember both.
async fn enter(
    s: &Shared,
    http: &reqwest::Client,
    base: String,
    pin: Option<Vec<u8>>,
    session: SessionResponse,
) -> Result<SignInResponse, ControlError> {
    let inventory = s.inventory.read().clone();
    let reg = RegisterDeviceRequest {
        name: s.config.device_name.clone(),
        cert_der_b64: B64.encode(s.identity.cert_der()),
        agent_version: env!("CARGO_PKG_VERSION").into(),
        inventory,
    };
    let r = http
        .post(format!("{base}/v1/devices"))
        .bearer_auth(&session.token)
        .json(&reg)
        .send()
        .await?;
    let device: RegisterDeviceResponse = decode(r).await?;
    if device.fingerprint != s.identity.fingerprint().to_hex() {
        return Err(ControlError::Other(
            "control plane recorded a different fingerprint".into(),
        ));
    }

    s.db.set_setting(K_URL, &base)
        .await
        .map_err(|e| ControlError::Other(e.to_string()))?;
    match &pin {
        Some(p) => s.db.set_setting(K_PIN, &hex::encode(p)).await,
        None => s.db.delete_setting(K_PIN).await,
    }
    .map_err(|e| ControlError::Other(e.to_string()))?;
    s.db.set_setting(K_EMAIL, &session.email)
        .await
        .map_err(|e| ControlError::Other(e.to_string()))?;
    s.db.set_setting(K_NAME, &session.display_name)
        .await
        .map_err(|e| ControlError::Other(e.to_string()))?;
    let sealed = seal(&session.token).map_err(|e| ControlError::Other(e.to_string()))?;
    s.db.set_setting(K_SESSION, &sealed)
        .await
        .map_err(|e| ControlError::Other(e.to_string()))?;
    s.db.set_setting(K_DEVICE, &device.device_id.to_string())
        .await
        .map_err(|e| ControlError::Other(e.to_string()))?;
    let _ = s.db.audit("account.sign_in", serde_json::json!({ "url": base, "email": session.email, "device_id": device.device_id })).await;
    let old_fabric = {
        let mut c = s.control.write();
        if c.device_id.is_some_and(|id| id != device.device_id) {
            *c = Default::default();
            s.fabric.write().take()
        } else {
            None
        }
    };
    if let Some(fabric) = old_fabric {
        fabric.shutdown().await;
        s.peer_names.write().clear();
        s.trust.lock().offered.clear();
        *s.reach.lock() = Default::default();
    }
    {
        let mut c = s.control.write();
        c.url = Some(base);
        c.pin = pin;
        c.account_email = Some(session.email.clone());
        c.display_name = Some(session.display_name.clone());
        c.session_token = Some(session.token);
        c.session_expired = false;
        c.device_id = Some(device.device_id);
        c.device_token = None;
        c.device_token_expires = None;
        c.last_error = None;
    }
    Ok(SignInResponse {
        device_id: device.device_id,
        account_email: session.email,
    })
}

/// The Ncompute account server built into this release (ADR-0022).
/// Off (None) unless the release was built with
/// `NC_ACCOUNT_SERVER` (`scripts\release.ps1 -AccountServer https://...`). It must use
/// https with a certificate from a public authority (or plain http to localhost for tests).
pub fn account_server() -> Option<&'static str> {
    option_env!("NC_ACCOUNT_SERVER")
        .map(|u| u.trim_end_matches('/'))
        .filter(|u| control_url_allowed(u, false))
}

/// Where a join code points: the control plane's URL and its pinned key (hex).
pub fn code_target(code: &crate::joincode::JoinCode) -> (String, Option<String>) {
    (code.url(), code.pin.map(hex::encode))
}

/// Sign in, or create the account and sign in (ADR-0019), on the control plane of
/// `code`, or on the one this device used last. Registers this device with the account.
pub async fn authenticate(
    s: &Shared,
    code: Option<&crate::joincode::JoinCode>,
    req: &nc_api::local::AccountAuthRequest,
) -> Result<SignInResponse, ControlError> {
    let (url, pin) = match code {
        Some(c) => code_target(c),
        None => {
            let c = s.control.read();
            match (&c.url, account_server()) {
                (Some(u), _) => (u.clone(), c.pin.as_ref().map(hex::encode)),
                // No join code and never connected: the release's account server, verified
                // with ordinary web certificates (no pin).
                (None, Some(server)) => (server.to_string(), None),
                (None, None) => {
                    return Err(ControlError::Other(
                        "Paste the join code from your group's host: this computer has not connected to a group yet.".into(),
                    ));
                }
            }
        }
    };
    let register = req.mode == nc_api::local::AuthMode::Register;
    let r = sign_in(
        s,
        SignInRequest {
            control_plane_url: url,
            email: req.email.trim().to_string(),
            password: req.password.clone(),
            create_account: register,
            display_name: req.display_name.as_ref().map(|n| n.trim().to_string()),
            control_plane_pin: pin,
        },
    )
    .await?;
    // A real account now: an earlier device account's stored password is not needed.
    let _ = forget_device_credentials(s).await;
    let _ = s.db.set_setting(K_LAST_EMAIL, &r.account_email).await;
    Ok(r)
}

/// Join the room of a join code's invite with the signed-in account (same control plane).
pub async fn join_with_code(
    s: &Shared,
    code: &crate::joincode::JoinCode,
    display_name: Option<&str>,
) -> Result<serde_json::Value, ControlError> {
    let (url, pin_hex) = code_target(code);
    let signed_in_here = {
        let c = s.control.read();
        c.session_token.is_some()
            && c.url.as_deref() == Some(url.as_str())
            && c.pin.as_ref().map(hex::encode) == pin_hex
    };
    if !signed_in_here {
        ensure_device_account(s, &url, pin_hex, display_name).await?;
    }
    let _ = s.db.delete_setting(K_DISCONNECTED).await;
    user_post(
        s,
        "/v1/rooms/join",
        &nc_api::control::JoinRoomRequest {
            code: code.invite.clone(),
        },
    )
    .await
}

/// Give a device account (made by a join code in an earlier version) a real email, name
/// and password.
pub async fn claim_account(
    s: &Shared,
    req: &nc_api::control::ClaimAccountRequest,
) -> Result<serde_json::Value, ControlError> {
    let v = user_post(s, "/v1/me/claim", req).await?;
    let email = v["email"]
        .as_str()
        .unwrap_or(req.email.as_str())
        .to_string();
    let name = v["display_name"]
        .as_str()
        .unwrap_or(req.display_name.as_str())
        .to_string();
    let store = |e: anyhow::Error| ControlError::Other(e.to_string());
    s.db.set_setting(K_EMAIL, &email).await.map_err(store)?;
    s.db.set_setting(K_NAME, &name).await.map_err(store)?;
    s.db.set_setting(K_LAST_EMAIL, &email)
        .await
        .map_err(store)?;
    forget_device_credentials(s).await.map_err(store)?;
    {
        let mut c = s.control.write();
        c.account_email = Some(email);
        c.display_name = Some(name);
    }
    let _ = s.db.audit("account.claim", serde_json::json!({})).await;
    Ok(v)
}

pub async fn change_password(
    s: &Shared,
    req: &nc_api::control::ChangePasswordRequest,
) -> Result<(), ControlError> {
    user_post(s, "/v1/me/password", req).await?;
    let _ =
        s.db.audit("account.password_changed", serde_json::json!({}))
            .await;
    Ok(())
}

/// Sessions from before names were stored: fetch the account's name once at startup.
pub async fn refresh_profile(s: Shared) {
    let missing = {
        let c = s.control.read();
        c.session_token.is_some() && c.display_name.is_none()
    };
    if !missing {
        return;
    }
    match user_get(&s, "/v1/me").await {
        Ok(v) => {
            if let Some(name) = v["display_name"].as_str() {
                let _ = s.db.set_setting(K_NAME, name).await;
                s.control.write().display_name = Some(name.to_string());
            }
        }
        Err(e) => tracing::debug!(error = %e, "account name not refreshed"),
    }
}

/// The account this device signed in with last (to fill in the sign-in form).
pub async fn last_email(s: &Shared) -> Option<String> {
    s.db.get_setting(K_LAST_EMAIL).await.ok().flatten()
}

/// The join code for a room: this control plane's address and pin plus a new invite.
pub async fn room_join_code(
    s: &Shared,
    room_id: uuid::Uuid,
) -> Result<serde_json::Value, ControlError> {
    let (url, pin) = {
        let c = s.control.read();
        (c.url.clone(), c.pin.clone())
    };
    let url = url.ok_or(ControlError::NotSignedIn)?;
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| {
            ControlError::Other(
                "join codes need an https:// control plane (start it with --tls-dir)".into(),
            )
        })?
        .trim_end_matches('/');
    let (host, port) = match rest.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().unwrap_or(443)),
        None => (rest, 443),
    };
    let host = if s.host.is_local(Some(&url)) {
        crate::joincode::Host::V4(crate::host::lan_address().ok_or_else(|| {
            ControlError::Other(
                "Connect this computer to your local network to create a join code.".into(),
            )
        })?)
    } else {
        match host.parse::<std::net::Ipv4Addr>() {
            Ok(ip) => crate::joincode::Host::V4(ip),
            Err(_) => crate::joincode::Host::Name(host.to_string()),
        }
    };
    let pin = match (&host, pin) {
        (crate::joincode::Host::V4(_), Some(p)) if p.len() >= 16 => {
            let mut a = [0u8; 16];
            a.copy_from_slice(&p[..16]);
            Some(a)
        }
        (crate::joincode::Host::V4(_), _) => {
            return Err(ControlError::Other(
                "this control plane is reached by IP address without a pinned key".into(),
            ));
        }
        _ => None,
    };
    let invite = user_post(
        s,
        &format!("/v1/rooms/{room_id}/invites"),
        &serde_json::json!({}),
    )
    .await?;
    let code = invite["code"]
        .as_str()
        .ok_or_else(|| ControlError::Other("no invite code".into()))?
        .to_string();
    let join = crate::joincode::JoinCode {
        host,
        port,
        pin,
        invite: code.clone(),
    }
    .encode()
    .map_err(|e| ControlError::Other(e.to_string()))?;
    Ok(serde_json::json!({
        "join_code": join,
        "invite_code": code,
        "expires_at": invite["expires_at"],
    }))
}

pub async fn sign_out(s: &Shared) -> anyhow::Result<()> {
    // End the session on the control plane too (best effort: offline, the token simply
    // expires there).
    if let Ok((base, token)) = user_ctx(s) {
        let pin = s.control.read().pin.clone();
        let http = client_with(s, pin.as_deref(), Duration::from_secs(5));
        if let Err(e) = http
            .post(format!("{base}/v1/auth/logout"))
            .bearer_auth(token)
            .send()
            .await
        {
            tracing::info!(error = %e, "control plane not reached at sign-out; the session expires there");
        }
    }
    clear_session(s).await?;
    s.db.set_setting(K_DISCONNECTED, "1").await?;
    s.db.audit("account.sign_out", serde_json::json!({}))
        .await?;
    Ok(())
}

/// Forget the user session here (the device stays registered and keeps its own key).
async fn clear_session(s: &Shared) -> anyhow::Result<()> {
    // The device account's password stays: joining again (or an ended session) signs in
    // to the same account, which this computer is registered to.
    for k in [K_SESSION, K_EMAIL, K_NAME] {
        s.db.delete_setting(k).await?;
    }
    let mut c = s.control.write();
    c.session_token = None;
    c.account_email = None;
    c.display_name = None;
    Ok(())
}

/// The control plane no longer accepts the session (expired, ended elsewhere, password
/// changed): forget it so the app asks the owner to sign in again.
async fn session_rejected(s: &Shared, token: &str) {
    let Ok(_setup) = s.host.setup.try_lock() else {
        return;
    };
    if s.control.read().session_token.as_deref() != Some(token) {
        return; // already replaced by a new sign-in
    }
    tracing::info!("the control plane ended this session; signing in again");
    if let Err(e) = clear_session(s).await {
        tracing::warn!(error = %e, "clearing the ended session");
    }
    if !relogin(s).await {
        s.control.write().session_expired = true;
    }
}

/// User calls: a 401 means the session is over.
async fn user_call(
    s: &Shared,
    token: &str,
    r: Result<reqwest::Response, reqwest::Error>,
) -> Result<serde_json::Value, ControlError> {
    let out = decode(r?).await;
    // Only the host's session check answers 401 ("invalid or expired session", "missing
    // bearer token"); other refusals (a wrong current password) use other codes.
    if let Err(ControlError::Api { status: 401, error }) = &out
        && (error.message.contains("session") || error.message.contains("bearer"))
    {
        session_rejected(s, token).await;
    }
    out
}

/// The account this computer uses in its group (ADR-0023): made by the join code, with a
/// random password that stays DPAPI-protected on this computer. Nobody types an email or a
/// password. Joining the same host again signs in to the same account (the computer is
/// registered to it); a new host gets a new one.
async fn ensure_device_account(
    s: &Shared,
    url: &str,
    pin_hex: Option<String>,
    display_name: Option<&str>,
) -> Result<(), ControlError> {
    if relogin_at(s, url.to_owned(), pin_hex.clone()).await {
        return Ok(());
    }
    let name = display_name
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| ControlError::Other("Enter your name.".into()))?;
    let (email, password) = device_credentials(name);
    sign_in(
        s,
        SignInRequest {
            control_plane_url: url.to_string(),
            email: email.clone(),
            password: password.clone(),
            create_account: true,
            display_name: Some(name.to_string()),
            control_plane_pin: pin_hex,
        },
    )
    .await?;
    save_device_credentials(s, &email, &password).await?;
    Ok(())
}

fn device_credentials(name: &str) -> (String, String) {
    use rand::RngCore;
    let mut raw = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut raw);
    let password = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
    let mut tag = [0u8; 4];
    rand::thread_rng().fill_bytes(&mut tag);
    let slug: String = name
        .chars()
        .filter_map(|c| {
            if c.is_ascii_alphanumeric() {
                Some(c.to_ascii_lowercase())
            } else if matches!(c, ' ' | '-' | '_' | '.') {
                Some('-')
            } else {
                None
            }
        })
        .take(24)
        .collect();
    let slug = match slug.trim_matches('-') {
        "" => "device".to_string(),
        t => t.to_string(),
    };
    let email = format!(
        "{slug}.{}{}",
        hex::encode(tag),
        nc_api::control::DEVICE_ACCOUNT_DOMAIN
    );
    (email, password)
}

async fn save_device_credentials(
    s: &Shared,
    email: &str,
    password: &str,
) -> Result<(), ControlError> {
    let store = |e: anyhow::Error| ControlError::Other(e.to_string());
    let key = current_credentials_key(s).ok_or(ControlError::NotSignedIn)?;
    let sealed = seal(password).map_err(store)?;
    let credentials = serde_json::to_string(&(email, sealed)).map_err(|e| store(e.into()))?;
    s.db.set_setting(&key, &credentials).await.map_err(store)?;
    s.db.set_setting(K_LAST_EMAIL, email).await.map_err(store)?;
    Ok(())
}

/// A pinned host keeps its account when its LAN address changes. Unpinned hosts use their URL.
fn credentials_key(url: &str, pin: Option<&[u8]>) -> String {
    match pin.and_then(|p| p.get(..16)) {
        Some(pin) => format!("control.credentials.pin.{}", hex::encode(pin)),
        None => format!("control.credentials.url.{}", blake3::hash(url.as_bytes())),
    }
}

fn current_credentials_key(s: &Shared) -> Option<String> {
    let c = s.control.read();
    c.url
        .as_deref()
        .map(|url| credentials_key(url, c.pin.as_deref()))
}

/// This computer's own account in its group, as stored: JSON `(email, sealed password)`.
pub(crate) async fn own_credentials(s: &Shared) -> anyhow::Result<Option<String>> {
    match current_credentials_key(s) {
        Some(key) => s.db.get_setting(&key).await,
        None => Ok(None),
    }
}

/// The group host now answers at `url` with the same pinned key (its address changed, or its
/// backup host took over; ADR-0025, ADR-0027). The pin, account and device stay.
pub(crate) async fn follow_host(s: &Shared, url: String) -> anyhow::Result<()> {
    anyhow::ensure!(
        control_url_allowed(&url, false) && s.control.read().pin.is_some(),
        "only a pinned group host can move"
    );
    s.db.set_setting(K_URL, &url).await?;
    {
        let mut c = s.control.write();
        c.url = Some(url.clone());
        c.device_token = None;
        c.device_token_expires = None;
        c.last_error = None;
    }
    let _ =
        s.db.audit("control.host_moved", serde_json::json!({ "url": url }))
            .await;
    s.heartbeat_now.notify_one();
    Ok(())
}

async fn forget_device_credentials(s: &Shared) -> anyhow::Result<()> {
    if let Some(key) = current_credentials_key(s) {
        s.db.delete_setting(&key).await?;
    }
    Ok(())
}

/// A local host's owner account uses the same device credentials as a guest. Persist
/// them before creating the account so an interrupted setup can safely be retried.
pub async fn sign_in_local_host(
    s: &Shared,
    pin: String,
    name: Option<&str>,
) -> Result<(), ControlError> {
    let store = |e: anyhow::Error| ControlError::Other(e.to_string());
    let key = crate::host::OWNER;
    let url = crate::host::URL;
    let saved = s.db.get_setting(key).await.map_err(store)?;
    let (email, password, create) = match saved {
        Some(saved) => {
            let (email, sealed): (String, String) =
                serde_json::from_str(&saved).map_err(|e| store(e.into()))?;
            (email, unseal(&sealed).map_err(store)?.0, false)
        }
        None => {
            let name = name.ok_or_else(|| ControlError::Other("Enter your name.".into()))?;
            let (email, password) = new_host_owner(s, name).await?;
            (email, password, true)
        }
    };
    let mut req = SignInRequest {
        control_plane_url: url.into(),
        control_plane_pin: Some(pin),
        email: email.clone(),
        password: password.clone(),
        display_name: name.map(str::to_owned),
        create_account: create,
    };
    match sign_in(s, req.clone()).await {
        // Setup may have saved credentials and stopped before registering the account.
        Err(ControlError::Api { status: 401, .. }) if !create && name.is_some() => {
            req.create_account = true;
            sign_in(s, req).await?;
        }
        result => {
            result?;
        }
    }
    save_device_credentials(s, &email, &password).await?;
    s.db.delete_setting(K_DISCONNECTED).await.map_err(store)?;
    Ok(())
}

async fn new_host_owner(s: &Shared, name: &str) -> Result<(String, String), ControlError> {
    let store = |e: anyhow::Error| ControlError::Other(e.to_string());
    let (email, password) = device_credentials(name);
    let saved = serde_json::to_string(&(&email, seal(&password).map_err(store)?))
        .map_err(|e| store(e.into()))?;
    s.db.set_setting(crate::host::OWNER, &saved)
        .await
        .map_err(store)?;
    s.host.mark_configured();
    Ok((email, password))
}

/// Before a new group host starts for the first time: choose its owner account, so the host
/// starts knowing who may name a backup host (ADR-0027). The account is created at sign-in.
pub async fn prepare_host_owner(s: &Shared, name: &str) -> Result<(), ControlError> {
    let existing =
        s.db.get_setting(crate::host::OWNER)
            .await
            .map_err(|e| ControlError::Other(e.to_string()))?;
    if existing.is_none() {
        new_host_owner(s, name).await?;
    }
    Ok(())
}

/// Sign in again with this computer's device account: with its remembered password, else with
/// the computer's key. False when there is no such account or the host refuses.
pub async fn relogin(s: &Shared) -> bool {
    let (url, pin) = {
        let c = s.control.read();
        (c.url.clone(), c.pin.as_ref().map(hex::encode))
    };
    let Some(url) = url else { return false };
    relogin_at(s, url, pin).await
}

async fn relogin_at(s: &Shared, url: String, pin: Option<String>) -> bool {
    if relogin_with_password(s, url.clone(), pin.clone()).await {
        return true;
    }
    match relogin_with_key(s, url, pin).await {
        Ok(()) => {
            tracing::info!("signed in again with this computer's key");
            true
        }
        Err(e) => {
            tracing::info!(error = %e, "no sign-in with this computer's key");
            false
        }
    }
}

/// The host knows this computer by its key, also when the password of its account is not here:
/// it joined with an early version that did not keep one. A new account would be refused
/// then, as the computer is registered to the first.
async fn relogin_with_key(
    s: &Shared,
    url: String,
    pin: Option<String>,
) -> Result<(), ControlError> {
    let base = url.trim_end_matches('/').to_string();
    let pin = pin
        .map(hex::decode)
        .transpose()
        .map_err(|_| ControlError::Other("invalid pin".into()))?;
    // The id is this computer's on one host only.
    let same_host = current_credentials_key(s) == Some(credentials_key(&base, pin.as_deref()));
    let device_id = s.control.read().device_id.filter(|_| same_host);
    let device_id = device_id.ok_or(ControlError::NotSignedIn)?;
    let http = client_with_pin(s, pin.as_deref());
    let token = new_device_token(s, &http, &base, device_id).await?.token;
    let r = http
        .post(format!("{base}/v1/devices/auth/session"))
        .bearer_auth(token)
        .send()
        .await?;
    let session: SessionResponse = decode(r).await?;
    let email = session.email.clone();
    enter(s, &http, base, pin, session).await?;
    let _ = s.db.set_setting(K_LAST_EMAIL, &email).await;
    Ok(())
}

async fn relogin_with_password(s: &Shared, url: String, pin: Option<String>) -> bool {
    let decoded_pin = pin.as_ref().and_then(|p| hex::decode(p).ok());
    let key = credentials_key(&url, decoded_pin.as_deref());
    let Ok(Some(stored)) = s.db.get_setting(&key).await else {
        return false;
    };
    let Ok((email, sealed)) = serde_json::from_str::<(String, String)>(&stored) else {
        return false;
    };
    let Ok((password, _)) = unseal(&sealed) else {
        return false;
    };
    match sign_in(
        s,
        SignInRequest {
            control_plane_url: url,
            email: email.clone(),
            password,
            create_account: false,
            display_name: None,
            control_plane_pin: pin,
        },
    )
    .await
    {
        Ok(_) => {
            let _ = s.db.set_setting(K_LAST_EMAIL, &email).await;
            tracing::info!("signed in again with this computer's account");
            true
        }
        Err(e) => {
            tracing::warn!(error = %e, "automatic sign-in failed");
            false
        }
    }
}

/// At start: a computer that has a group but no session (it ended while the app was
/// closed) signs in again by itself, unless its owner disconnected it.
pub async fn resume_session(s: Shared) {
    let _setup = s.host.setup.lock().await;
    let need = {
        let c = s.control.read();
        c.url.is_some() && c.session_token.is_none()
    };
    let disconnected =
        s.db.get_setting(K_DISCONNECTED)
            .await
            .ok()
            .flatten()
            .is_some();
    if need && !disconnected {
        relogin(&s).await;
    }
}

pub(crate) fn user_ctx(s: &Shared) -> Result<(String, String), ControlError> {
    let c = s.control.read();
    match (&c.url, &c.session_token) {
        (Some(u), Some(t)) => Ok((u.clone(), t.clone())),
        _ => Err(ControlError::NotSignedIn),
    }
}

/// One user call: a GET, POST or DELETE with a JSON body.
async fn user_request(
    s: &Shared,
    method: reqwest::Method,
    path: &str,
    body: Option<&serde_json::Value>,
) -> Result<serde_json::Value, ControlError> {
    let mut retried = false;
    loop {
        let (base, token) = user_ctx(s)?;
        let mut req = client(s)
            .request(method.clone(), format!("{base}{path}"))
            .bearer_auth(&token);
        if let Some(b) = body {
            req = req.json(b);
        }
        let r = req.send().await;
        let out = user_call(s, &token, r).await;
        // The session had ended and the agent signed in again (device account): repeat the
        // call once with the new session, so the app never sees the gap.
        if let Err(ControlError::Api { status: 401, .. }) = &out
            && !retried
            && s.control
                .read()
                .session_token
                .as_deref()
                .is_some_and(|t| t != token)
        {
            retried = true;
            continue;
        }
        return out;
    }
}

/// Proxy a GET to the control plane with the signed-in user's session.
pub async fn user_get(s: &Shared, path: &str) -> Result<serde_json::Value, ControlError> {
    user_request(s, reqwest::Method::GET, path, None).await
}

pub async fn user_post<B: Serialize>(
    s: &Shared,
    path: &str,
    body: &B,
) -> Result<serde_json::Value, ControlError> {
    let v = serde_json::to_value(body).map_err(|e| ControlError::Other(e.to_string()))?;
    user_request(s, reqwest::Method::POST, path, Some(&v)).await
}

pub async fn user_put<B: Serialize>(
    s: &Shared,
    path: &str,
    body: &B,
) -> Result<serde_json::Value, ControlError> {
    let v = serde_json::to_value(body).map_err(|e| ControlError::Other(e.to_string()))?;
    user_request(s, reqwest::Method::PUT, path, Some(&v)).await
}

pub async fn user_delete(s: &Shared, path: &str) -> Result<serde_json::Value, ControlError> {
    user_request(s, reqwest::Method::DELETE, path, None).await
}

/// Challenge–response to obtain a short-lived device token.
async fn device_token(
    s: &Shared,
    http: &reqwest::Client,
    base: &str,
    device_id: nc_core::DeviceId,
) -> Result<String, ControlError> {
    {
        let c = s.control.read();
        if c.url.as_deref() != Some(base) || c.device_id != Some(device_id) {
            return Err(ControlError::NotSignedIn);
        }
        if let (Some(t), Some(exp)) = (&c.device_token, c.device_token_expires)
            && exp > Utc::now() + chrono::Duration::seconds(60)
        {
            return Ok(t.clone());
        }
    }
    let tok = new_device_token(s, http, base, device_id).await?;
    let mut c = s.control.write();
    if c.url.as_deref() != Some(base) || c.device_id != Some(device_id) {
        return Err(ControlError::NotSignedIn);
    }
    c.device_token = Some(tok.token.clone());
    c.device_token_expires = Some(tok.expires_at);
    Ok(tok.token)
}

async fn new_device_token(
    s: &Shared,
    http: &reqwest::Client,
    base: &str,
    device_id: nc_core::DeviceId,
) -> Result<DeviceTokenResponse, ControlError> {
    let r = http
        .post(format!("{base}/v1/devices/auth/challenge"))
        .json(&DeviceChallengeRequest { device_id })
        .send()
        .await?;
    let ch: DeviceChallengeResponse = decode(r).await?;
    let nonce = B64
        .decode(&ch.nonce_b64)
        .map_err(|e| ControlError::Other(e.to_string()))?;
    let msg = nc_identity::challenge_message(&device_id.to_string(), &nonce);
    let sig = s
        .identity
        .sign(&msg)
        .map_err(|e| ControlError::Other(e.to_string()))?;
    let r = http
        .post(format!("{base}/v1/devices/auth/token"))
        .json(&DeviceAuthRequest {
            device_id,
            challenge_id: ch.challenge_id,
            signature_b64: B64.encode(sig),
        })
        .send()
        .await?;
    decode(r).await
}

/// Why the owner's own use of this computer holds back shared work right now, if it does
/// (game mode, share-only-while-away). Sampled on demand: two cheap system calls.
pub fn owner_busy(s: &Shared) -> Option<&'static str> {
    s.policy
        .read()
        .availability
        .in_use_reason(&nc_telemetry::activity::sample())
}

fn summarize(s: &Shared) -> Option<DeviceHeartbeat> {
    let live = s.live.read();
    let l = live.as_ref()?;
    let sm = &l.sample;
    let mut cached_images = s.executor.cached_images();
    if s.engine.is_some() && !s.images.is_ready(PYTORCH_CUDA_IMAGE) {
        cached_images.retain(|image| image != PYTORCH_CUDA_IMAGE);
    }
    Some(DeviceHeartbeat {
        at: Utc::now(),
        agent_version: env!("CARGO_PKG_VERSION").into(),
        health: l.health.overall,
        health_confidence: l.health.overall_confidence,
        capacity: l.capacity.clone(),
        policy: s.policy.read().clone(),
        summary: TelemetrySummary {
            cpu_utilization_pct: sm.cpu.utilization_pct,
            cpu_temperature_c: sm.cpu.temperature_c,
            memory_used_bytes: sm
                .memory
                .total_bytes
                .saturating_sub(sm.memory.available_bytes),
            memory_total_bytes: sm.memory.total_bytes,
            gpus: sm
                .gpus
                .iter()
                .map(|g| GpuSummary {
                    index: g.index,
                    uuid: g.uuid.clone(),
                    utilization_pct: g.utilization_pct,
                    temperature_c: g.temperature_c,
                    vram_used_bytes: g.vram_used_bytes,
                    vram_total_bytes: g.vram_total_bytes,
                    power_w: g.power_w,
                    clock_mhz: g.graphics_clock_mhz,
                    pstate: g.pstate,
                    clock_events: g.throttle_reasons.clone(),
                })
                .collect(),
            on_ac: sm.power.on_ac,
            battery_pct: sm.power.battery_pct,
            simulated: !sm.simulated_fields.is_empty(),
            sandbox_available: s.executor.available()
                && (!s.cpu_worker || s.images.is_ready(crate::worker_cli::CPU_IMAGE)),
            job_workspaces: true,
            dataset_streaming: true,
            utc_offset_minutes: chrono::Local::now().offset().local_minus_utc() / 60,
            cached_images,
            subsystems: l.health.subsystems.iter().map(Into::into).collect(),
            cpu_perf_factor: cpu_perf_factor(sm),
            links: crate::peers::link_reports(s),
            // Privacy: the group learns only that the owner is using the computer, never
            // whether it is a game, a presentation or typing. Detail stays in local status.
            owner_busy: owner_busy(s).map(|_| nc_core::policy::OWNER_ACTIVE.into()),
            can_host: s.host.can_host(),
            admission: Some(l.health.admission.clone()),
        },
        candidates: crate::peers::candidates(s),
        dropped_checkpoints: s.store.lock().dropped.iter().cloned().collect(),
    })
}

/// CPU speed factor in (0, 1]: the stricter of the OS performance limit and any firmware
/// passive-cooling limit. `None` when the platform exposes neither.
fn cpu_perf_factor(sm: &nc_core::hardware::TelemetrySample) -> Option<f32> {
    let passive = sm.thermal_zones.iter().filter_map(|z| z.passive_limit_pct);
    sm.cpu
        .performance_limit_pct
        .into_iter()
        .chain(passive)
        .reduce(f32::min)
        .map(|p| (p / 100.0).clamp(0.01, 1.0))
}

/// Heartbeat loop: device token auth, summary upload, connectivity status.
pub async fn heartbeat_loop(s: Shared, cancel: tokio_util::sync::CancellationToken) {
    let mut lc = LoopClient::new(
        &s,
        Duration::from_secs(u64::from(s.config.control.request_timeout_s)),
    );
    let period = Duration::from_secs(u64::from(s.config.control.heartbeat_interval_s.max(1)));
    let mut tick = tokio::time::interval(period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tick.tick() => {}
            _ = s.heartbeat_now.notified() => {}
        }
        let (base, device_id) = {
            let c = s.control.read();
            match (&c.url, c.device_id) {
                (Some(u), Some(d)) => (u.clone(), d),
                _ => continue,
            }
        };
        let Some(hb) = summarize(&s) else { continue };
        let http = lc.get(&s);
        let result = async {
            let token = device_token(&s, &http, &base, device_id).await?;
            let r = http
                .post(format!("{base}/v1/devices/{device_id}/heartbeat"))
                .bearer_auth(token)
                .json(&hb)
                .send()
                .await?;
            decode::<HeartbeatResponse>(r).await
        }
        .await;
        if s.control.read().device_id != Some(device_id) {
            continue;
        }
        match result {
            Ok(resp) => {
                {
                    let mut c = s.control.write();
                    c.connected = true;
                    c.last_heartbeat_at = Some(Utc::now());
                    c.last_error = None;
                }
                {
                    // Delivered: the control plane released these replicas.
                    let mut st = s.store.lock();
                    for h in &hb.dropped_checkpoints {
                        st.dropped.remove(h);
                    }
                }
                crate::storage::set_retain(&s, resp.retain.as_deref());
                s.backup_host.heard(resp.host_backup);
                crate::peers::apply(&s, device_id, &resp.peers, &resp.stun);
            }
            Err(e) => {
                let mut c = s.control.write();
                if let ControlError::Api { status: 401, .. } = &e {
                    c.device_token = None; // force re-auth next tick
                }
                c.connected = false;
                c.last_error = Some(e.to_string());
                tracing::debug!(error = %e, "heartbeat failed");
            }
        }
    }
}

/// Base URL + device id + a valid device token, for device-authenticated calls.
pub(crate) async fn device_ctx(
    s: &Shared,
    http: &reqwest::Client,
) -> Result<(String, nc_core::DeviceId, String), ControlError> {
    let (base, id) = {
        let c = s.control.read();
        (
            c.url.clone().ok_or(ControlError::NotSignedIn)?,
            c.device_id.ok_or(ControlError::NotSignedIn)?,
        )
    };
    let token = device_token(s, http, &base, id).await?;
    Ok((base, id, token))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_plane_urls() {
        for ok in [
            "https://cp.example.net",
            "http://127.0.0.1:47700",
            "http://localhost:47700/",
        ] {
            assert!(control_url_allowed(ok, false), "{ok}");
        }
        for lan in [
            "http://192.168.1.20:47700",
            "http://10.0.0.5:47700",
            "http://172.16.3.4",
        ] {
            assert!(!control_url_allowed(lan, false), "{lan} without the flag");
            assert!(control_url_allowed(lan, true), "{lan} with the flag");
        }
        for bad in [
            "http://8.8.8.8:47700",
            "http://cp.example.net",
            "http://192.168.1.20.evil.com",
            "ftp://127.0.0.1",
            "https://",
            "https://user@cp.example.net",
            "https://cp.example.net/?query=1",
            "https://cp.example.net/#fragment",
        ] {
            assert!(!control_url_allowed(bad, true), "{bad}");
        }
    }

    #[test]
    fn session_tokens_are_sealed_at_rest() {
        let stored = seal("tok-abc").unwrap();
        if nc_identity::keystore::protects_at_rest() {
            assert!(stored.starts_with(PROTECTED) && !stored.contains("tok-abc"));
        }
        assert_eq!(unseal(&stored).unwrap(), ("tok-abc".to_string(), false));
        // A value written by an older build is read and flagged for re-sealing.
        let (t, legacy) = unseal("tok-old").unwrap();
        assert_eq!(t, "tok-old");
        assert_eq!(legacy, nc_identity::keystore::protects_at_rest());
    }
}
