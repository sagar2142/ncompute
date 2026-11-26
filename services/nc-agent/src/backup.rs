//! Versioned, passphrase-protected backup of a desktop host's membership and identity.

use crate::{api::AppError, control, state::Shared};
use anyhow::{Context, ensure};
use axum::{Json, extract::State, http::StatusCode};
use base64::{Engine, engine::general_purpose::STANDARD};
use rand::RngCore;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use serde::{Deserialize, Serialize};

const MAGIC: &[u8] = b"NCGROUP1";
const HEADER: usize = 8 + 16 + 12;
const MAX_ARCHIVE: usize = 10 * 1024 * 1024;
pub const REQUEST_LIMIT: usize = 15 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
pub struct GroupArchive {
    pub email: String,
    pub password: String,
    pub tls_key: String,
    pub tls_cert: Vec<u8>,
    pub database: serde_json::Value,
}

#[derive(Deserialize)]
pub struct Export {
    passphrase: String,
}

#[derive(Deserialize)]
pub struct Restore {
    passphrase: String,
    archive: String,
}

fn validate_passphrase(passphrase: &str) -> Result<(), AppError> {
    if !(12..=256).contains(&passphrase.chars().count()) {
        return Err(AppError::invalid(
            "Use a backup passphrase of 12–256 characters.",
        ));
    }
    Ok(())
}

pub async fn export(
    State(s): State<Shared>,
    Json(input): Json<Export>,
) -> Result<Json<serde_json::Value>, AppError> {
    validate_passphrase(&input.passphrase)?;
    let archive = {
        let _setup = s.host.setup.lock().await;
        if !s.host.is_local(s.control.read().url.as_deref()) {
            return Err(AppError::invalid(
                "Create the backup on the computer hosting the group.",
            ));
        }
        s.host.export_group(&s.db).await?
    };
    let data = tokio::task::spawn_blocking(move || encrypt(archive, &input.passphrase))
        .await
        .map_err(anyhow::Error::from)??;
    Ok(Json(
        serde_json::json!({ "archive": STANDARD.encode(data) }),
    ))
}

pub async fn restore(
    State(s): State<Shared>,
    Json(input): Json<Restore>,
) -> Result<StatusCode, AppError> {
    validate_passphrase(&input.passphrase)?;
    let archive = tokio::task::spawn_blocking(move || decrypt(&input.archive, &input.passphrase))
        .await
        .map_err(anyhow::Error::from)?
        .map_err(|_| {
            AppError::invalid("Could not open this backup. Check the passphrase and file.")
        })?;
    let _setup = s.host.setup.lock().await;
    if s.control.read().url.is_some() {
        return Err(AppError::invalid(
            "Restore the backup on a new Ncompute installation.",
        ));
    }
    s.host.import_group(&s.db, archive).await?;
    let pin = s.host.start(&s.db).await?;
    control::sign_in_local_host(&s, pin, None).await?;
    s.heartbeat_now.notify_one();
    Ok(StatusCode::NO_CONTENT)
}

fn key(passphrase: &str, salt: &[u8]) -> anyhow::Result<LessSafeKey> {
    let mut bytes = [0; 32];
    argon2::Argon2::default()
        .hash_password_into(passphrase.as_bytes(), salt, &mut bytes)
        .map_err(|_| anyhow::anyhow!("Could not derive the backup key"))?;
    let key =
        UnboundKey::new(&AES_256_GCM, &bytes).map_err(|_| anyhow::anyhow!("Invalid backup key"))?;
    Ok(LessSafeKey::new(key))
}

fn encrypt(archive: GroupArchive, passphrase: &str) -> anyhow::Result<Vec<u8>> {
    let mut salt = [0; 16];
    let mut nonce = [0; 12];
    rand::thread_rng().fill_bytes(&mut salt);
    rand::thread_rng().fill_bytes(&mut nonce);
    let mut header = [MAGIC, &salt, &nonce].concat();
    let mut payload = serde_json::to_vec(&archive)?;
    ensure!(
        payload.len() <= MAX_ARCHIVE - HEADER - 16,
        "The group backup is too large."
    );
    key(passphrase, &salt)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(&header),
            &mut payload,
        )
        .map_err(|_| anyhow::anyhow!("Could not encrypt the group backup"))?;
    header.extend(payload);
    Ok(header)
}

fn decrypt(value: &str, passphrase: &str) -> anyhow::Result<GroupArchive> {
    ensure!(
        value.len() <= MAX_ARCHIVE.div_ceil(3) * 4,
        "The backup is too large."
    );
    let mut bytes = STANDARD.decode(value)?;
    ensure!(
        (HEADER + 16..=MAX_ARCHIVE).contains(&bytes.len()) && bytes.starts_with(MAGIC),
        "Invalid group backup"
    );
    let (header, data) = bytes.split_at_mut(HEADER);
    let nonce = Nonce::try_assume_unique_for_key(&header[24..])
        .map_err(|_| anyhow::anyhow!("Invalid backup nonce"))?;
    let payload = key(passphrase, &header[8..24])?
        .open_in_place(nonce, Aad::from(header), data)
        .map_err(|_| anyhow::anyhow!("Could not decrypt group backup"))?;
    serde_json::from_slice(payload).context("decoding the group backup")
}
