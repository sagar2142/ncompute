//! Backup host (ADR-0027), agent side.
//!
//! - **Copy**: the computer the host's owner chose keeps a current copy of the group
//!   (membership, generation, the control plane's TLS key), fetched every few minutes over the
//!   pinned connection and stored sealed for this Windows user (DPAPI).
//! - **Take over**: on request, that computer installs the copy with the next generation and
//!   starts hosting with the same key. Members keep their pin, so they trust it at once.
//! - **Follow**: a member whose host stopped answering looks on the local network for a host
//!   with its pin, asks it over the pinned connection which generation it runs, and moves to
//!   the newest one that is not older than the one it knew.
//! - **Stand down**: a host that finds the same key answering elsewhere with a newer
//!   generation stops hosting, keeps its data aside and joins the new host as a member.
//!
//! An announcement is never trusted on its own: only a server holding the pinned key passes
//! the TLS check, and the generation is read from that server, not from the announcement.

use crate::api::AppError;
use crate::control::{self, ControlError};
use crate::discovery::Nearby;
use crate::state::Shared;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use nc_api::control::{HostBackupArchive, HostStatus};
use nc_core::health::Severity;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const FILE: &str = "backup-host.bin";
/// Agent setting: the hosting generation of the group host this computer uses (or runs).
pub const KNOWN_GENERATION: &str = "control.host_generation";
/// How old the copy may get while the host answers.
const COPY_EVERY: chrono::Duration = chrono::Duration::minutes(5);
/// At most this many announcements are checked per look (each check may wait 4 s).
const CHECK_AT_MOST: usize = 4;
/// Hosts and members look for a newer or moved host at most this often.
const LOOK_EVERY: Duration = Duration::from_secs(45);
/// A host that just went silent may have moved: members look for it this often at first, so they
/// follow within seconds. A look listens to the local network for three seconds.
const LOOK_SOON: Duration = Duration::from_secs(10);
const SOON: Duration = Duration::from_secs(5 * 60);
/// A member looks for its host elsewhere after this long without a heartbeat.
const UNREACHABLE_AFTER: chrono::Duration = chrono::Duration::seconds(20);

#[derive(Serialize, Deserialize)]
struct Saved {
    copied_at: DateTime<Utc>,
    /// Hex of the control plane pin this copy belongs to.
    pin: String,
    copy: HostBackupArchive,
}

pub struct BackupHost {
    path: PathBuf,
    /// The control plane said this computer is the backup host.
    chosen: AtomicBool,
    /// A heartbeat answered since start, so `chosen` is the control plane's answer.
    heard: AtomicBool,
    copied_at: Mutex<Option<DateTime<Utc>>>,
    last_error: Mutex<Option<String>>,
    wake: tokio::sync::Notify,
}

impl BackupHost {
    pub fn new(data_dir: &std::path::Path) -> Self {
        let me = Self {
            path: data_dir.join(FILE),
            chosen: AtomicBool::new(false),
            heard: AtomicBool::new(false),
            copied_at: Mutex::new(None),
            last_error: Mutex::new(None),
            wake: tokio::sync::Notify::new(),
        };
        match me.load() {
            Ok(saved) => *me.copied_at.lock() = saved.map(|s| s.copied_at),
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "backup host copy unreadable; it will be fetched again");
                let _ = me.forget();
            }
        }
        me
    }

    /// The control plane's answer in a heartbeat.
    pub fn heard(&self, chosen: bool) {
        self.heard.store(true, Ordering::Relaxed);
        if self.chosen.swap(chosen, Ordering::Relaxed) != chosen {
            self.wake.notify_one();
        }
    }

    fn load(&self) -> anyhow::Result<Option<Saved>> {
        let sealed = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let plain = nc_identity::keystore::unprotect(&sealed)?;
        Ok(Some(serde_json::from_slice(&plain)?))
    }

    fn save(&self, saved: &Saved) -> anyhow::Result<()> {
        let sealed = nc_identity::keystore::protect(&serde_json::to_vec(saved)?)?;
        let tmp = self.path.with_extension("tmp");
        write_private(&tmp, &sealed)?;
        std::fs::rename(&tmp, &self.path)?;
        *self.copied_at.lock() = Some(saved.copied_at);
        Ok(())
    }

    fn forget(&self) -> anyhow::Result<()> {
        *self.copied_at.lock() = None;
        match std::fs::remove_file(&self.path) {
            Ok(()) => {
                tracing::info!("backup host copy removed");
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    fn has_copy(&self) -> bool {
        self.copied_at.lock().is_some()
    }
}

/// The copy holds the host's private key: readable by this user only, on every platform
/// (Windows additionally seals it with DPAPI).
fn write_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    std::io::Write::write_all(&mut o.open(path)?, data)
}

fn pin_hex(pin: &[u8]) -> String {
    hex::encode(&pin[..16.min(pin.len())])
}

/// Does this copy carry the key the member pins?
fn copy_matches(copy: &HostBackupArchive, pin: &[u8]) -> bool {
    nc_identity::spki_of_cert(&copy.tls_cert)
        .is_ok_and(|(_, fp)| !pin.is_empty() && fp.0.starts_with(pin))
}

async fn fetch(s: &Shared, http: &reqwest::Client) -> Result<HostBackupArchive, ControlError> {
    let (base, id, token) = control::device_ctx(s, http).await?;
    let r = http
        .get(format!("{base}/v1/devices/{id}/host-backup"))
        .bearer_auth(token)
        .send()
        .await?;
    control::decode(r).await
}

async fn refresh(s: &Shared, http: &reqwest::Client) -> anyhow::Result<()> {
    let Some(pin) = s.control.read().pin.clone() else {
        anyhow::bail!("the group host has no pinned key");
    };
    let copy = fetch(s, http).await?;
    anyhow::ensure!(
        copy_matches(&copy, &pin),
        "the group host sent a key that differs from the one this computer trusts"
    );
    let saved = Saved {
        copied_at: Utc::now(),
        pin: pin_hex(&pin),
        copy,
    };
    s.backup_host.save(&saved)?;
    tracing::info!("backup host copy updated");
    Ok(())
}

/// Keep the copy current while this computer is the backup host; remove it when it no longer is.
pub async fn sync_loop(s: Shared, cancel: tokio_util::sync::CancellationToken) {
    let mut lc = control::LoopClient::new(&s, Duration::from_secs(60));
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = s.backup_host.wake.notified() => {}
            _ = tokio::time::sleep(Duration::from_secs(60)) => {}
        }
        let b = &s.backup_host;
        if !b.heard.load(Ordering::Relaxed) {
            continue;
        }
        let hosting = s.host.is_local(s.control.read().url.as_deref());
        if !b.chosen.load(Ordering::Relaxed) || hosting || !s.host.can_host() {
            if b.has_copy()
                && let Err(e) = b.forget()
            {
                tracing::warn!(error = %e, "could not remove the backup host copy");
            }
            continue;
        }
        let due = b
            .copied_at
            .lock()
            .is_none_or(|t| Utc::now() - t >= COPY_EVERY);
        if !due {
            continue;
        }
        let http = lc.get(&s);
        let result = refresh(&s, &http).await;
        *b.last_error.lock() = result.as_ref().err().map(|e| format!("{e:#}"));
        if let Err(e) = result {
            tracing::warn!(error = %format!("{e:#}"), "could not copy the group for the backup host");
        }
    }
}

#[derive(Serialize)]
pub struct BackupHostStatus {
    /// The group host named this computer as its backup host.
    chosen: bool,
    /// When this computer last copied the group.
    copied_at: Option<DateTime<Utc>>,
    /// This installation can host a group.
    can_host: bool,
    /// The group host answers right now.
    host_reachable: bool,
    last_contact: Option<DateTime<Utc>>,
    /// Hosting can move to this computer now.
    can_take_over: bool,
    last_error: Option<String>,
}

pub async fn status(State(s): State<Shared>) -> Json<BackupHostStatus> {
    let c = s.control.read().clone();
    let hosting = s.host.is_local(c.url.as_deref());
    let b = &s.backup_host;
    let copied_at = *b.copied_at.lock();
    Json(BackupHostStatus {
        chosen: b.chosen.load(Ordering::Relaxed) && !hosting,
        copied_at: copied_at.filter(|_| !hosting),
        can_host: s.host.can_host(),
        host_reachable: c.connected,
        last_contact: c.last_heartbeat_at,
        can_take_over: !hosting && s.host.can_host() && copied_at.is_some() && c.pin.is_some(),
        last_error: b.last_error.lock().clone(),
    })
}

/// Host the group from this computer with its copy (ADR-0027). While the old host still
/// answers, a fresh copy is taken first and the old host stands down when it sees this one.
pub async fn take_over(State(s): State<Shared>) -> Result<StatusCode, AppError> {
    let _setup = s.host.setup.lock().await;
    let (url, pin, connected) = {
        let c = s.control.read();
        (c.url.clone(), c.pin.clone(), c.connected)
    };
    let (Some(_), Some(pin)) = (url.as_deref(), pin) else {
        return Err(AppError::invalid("This computer is not in a group."));
    };
    if s.host.is_local(url.as_deref()) {
        return Err(AppError::invalid("This computer already hosts the group."));
    }
    if !s.host.can_host() {
        return Err(AppError::invalid(
            "This installation can't host a group. Install the desktop app on this computer.",
        ));
    }
    let b = &s.backup_host;
    let mut saved = b
        .load()?
        .ok_or_else(|| AppError::invalid("This computer has no copy of the group yet."))?;
    if saved.pin != pin_hex(&pin) || !copy_matches(&saved.copy, &pin) {
        return Err(AppError::invalid(
            "This computer's copy is for another group.",
        ));
    }
    if connected {
        match fetch(&s, &control::client(&s)).await {
            Ok(copy) if copy_matches(&copy, &pin) => saved.copy = copy,
            Ok(_) => {
                return Err(AppError::invalid(
                    "The group host sent a key that differs from the one this computer trusts.",
                ));
            }
            Err(ControlError::Api { status: 404, .. }) => {
                let _ = b.forget();
                return Err(AppError::invalid(
                    "This computer is no longer the group's backup host.",
                ));
            }
            Err(e) => tracing::warn!(error = %e, "using the last copy of the group"),
        }
    }
    let owner = control::own_credentials(&s).await?.ok_or_else(|| {
        AppError::invalid("This computer's group account is missing. Join the group again.")
    })?;
    let generation = saved.copy.generation + 1;
    s.host.take_over(&s.db, &saved.copy, owner).await?;
    let new_pin = s.host.start(&s.db).await?;
    if !new_pin.starts_with(&pin_hex(&pin)) {
        return Err(anyhow::anyhow!("the group host started with an unexpected key").into());
    }
    control::sign_in_local_host(&s, new_pin, None).await?;
    s.db.set_setting(KNOWN_GENERATION, &generation.to_string())
        .await?;
    let _ = b.forget();
    b.chosen.store(false, Ordering::Relaxed);
    s.discovery_changed.notify_one();
    s.heartbeat_now.notify_one();
    let _ =
        s.db.audit(
            "host.take_over",
            serde_json::json!({ "generation": generation, "copied_at": saved.copied_at }),
        )
        .await;
    s.notify(
        Severity::Info,
        "This computer now hosts the group. Computers on this network move to it within a minute.",
    );
    Ok(StatusCode::NO_CONTENT)
}

async fn known_generation(s: &Shared) -> i64 {
    s.db.get_setting(KNOWN_GENERATION)
        .await
        .ok()
        .flatten()
        .and_then(|g| g.parse().ok())
        .unwrap_or(0)
}

/// The hosting generation of the control plane at `url`, if it answers with `pin`. Hosts from
/// before backup hosts answer only `/healthz`: generation 0.
async fn host_generation(s: &Shared, url: &str, pin: &[u8]) -> Option<i64> {
    let http = control::client_with_pin(s, Some(pin));
    let t = Duration::from_secs(4);
    let r = http
        .get(format!("{url}/v1/host/status"))
        .timeout(t)
        .send()
        .await
        .ok()?;
    if r.status() == reqwest::StatusCode::NOT_FOUND {
        let ok = http
            .get(format!("{url}/healthz"))
            .timeout(t)
            .send()
            .await
            .ok()?
            .status()
            .is_success();
        return ok.then_some(0);
    }
    if !r.status().is_success() {
        return None;
    }
    r.json::<HostStatus>().await.ok().map(|h| h.generation)
}

/// `https://<private IPv4>:<port>` of a pinned LAN host.
fn lan_target(url: &str) -> Option<(Ipv4Addr, u16)> {
    let u = reqwest::Url::parse(url).ok()?;
    if u.scheme() != "https" {
        return None;
    }
    let ip: Ipv4Addr = u.host_str()?.parse().ok()?;
    (ip.is_private()).then_some((ip, u.port().unwrap_or(443)))
}

/// Announcements of the same pinned key elsewhere than `current`, newest generation first.
pub(crate) fn same_key_elsewhere(
    nearby: &[Nearby],
    pin_hex: &str,
    current: Option<(Ipv4Addr, u16)>,
) -> Vec<Nearby> {
    let mut v: Vec<Nearby> = nearby
        .iter()
        .filter(|n| n.pin == pin_hex && Some((n.address, n.port)) != current)
        .cloned()
        .collect();
    v.sort_by_key(|n| std::cmp::Reverse(n.generation));
    v
}

async fn browse(s: &Shared, wait: Duration) -> Vec<Nearby> {
    let d = s.clone();
    tokio::task::spawn_blocking(move || d.discovery.browse(wait))
        .await
        .unwrap_or_default()
}

/// Members follow a moved or newer host; hosts stand down for a newer one.
pub async fn follow_loop(s: Shared, cancel: tokio_util::sync::CancellationToken) {
    let mut last_look: Option<Instant> = None;
    let mut silent_since: Option<Instant> = None;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_secs(5)) => {}
        }
        if last_look.is_some_and(|t| t.elapsed() < look_every(silent_since.map(|t| t.elapsed()))) {
            continue;
        }
        if let Some(own) = s.host.running_pin().await {
            last_look = Some(Instant::now());
            if let Ok(pin) = hex::decode(&own) {
                stand_down_if_superseded(&s, &pin).await;
            }
            continue;
        }
        let target = {
            let c = s.control.read();
            let quiet = c
                .last_heartbeat_at
                .is_none_or(|t| Utc::now() - t > UNREACHABLE_AFTER);
            match (&c.url, &c.pin, c.device_id) {
                (Some(url), Some(pin), Some(_))
                    if !c.connected && quiet && !s.host.is_local(Some(url)) =>
                {
                    lan_target(url).map(|t| (t, pin.clone()))
                }
                _ => None,
            }
        };
        if let Some((current, pin)) = target {
            silent_since.get_or_insert_with(Instant::now);
            follow(&s, current, &pin).await;
            last_look = Some(Instant::now());
        } else {
            silent_since = None;
        }
    }
}

/// The wait between two looks for a moved host, by how long the known one has been silent.
fn look_every(silent_for: Option<Duration>) -> Duration {
    match silent_for {
        Some(t) if t < SOON => LOOK_SOON,
        _ => LOOK_EVERY,
    }
}

async fn follow(s: &Shared, current: (Ipv4Addr, u16), pin: &[u8]) {
    let nearby = browse(s, Duration::from_secs(3)).await;
    let known = known_generation(s).await;
    for n in same_key_elsewhere(&nearby, &pin_hex(pin), Some(current))
        .into_iter()
        .take(CHECK_AT_MOST)
    {
        let url = format!("https://{}:{}", n.address, n.port);
        let Some(generation) = host_generation(s, &url, pin).await else {
            continue;
        };
        if generation < known {
            tracing::info!(%url, generation, known, "ignoring an older group host");
            continue;
        }
        let _setup = s.host.setup.lock().await;
        if s.control.read().connected {
            return; // the host answered again meanwhile
        }
        if let Err(e) = control::follow_host(s, url.clone()).await {
            tracing::warn!(error = %e, "could not move to the group host's new address");
            return;
        }
        tracing::info!(%url, generation, "group host found at a new address on the local network");
        if generation > known {
            let _ =
                s.db.set_setting(KNOWN_GENERATION, &generation.to_string())
                    .await;
            // Sessions stay with the old host: sign in to the new one with this computer's account.
            control::relogin(s).await;
        }
        return;
    }
}

/// Run before starting this computer's group host, and while it runs.
async fn superseded_by(s: &Shared, pin: &[u8], own: i64) -> Option<(String, i64)> {
    let nearby = browse(s, Duration::from_millis(2500)).await;
    for n in same_key_elsewhere(&nearby, &pin_hex(pin), None)
        .into_iter()
        .take(CHECK_AT_MOST)
    {
        if n.generation <= own {
            break; // sorted: nothing newer follows
        }
        let url = format!("https://{}:{}", n.address, n.port);
        if let Some(generation) = host_generation(s, &url, pin).await
            && generation > own
        {
            return Some((url, generation));
        }
    }
    None
}

async fn stand_down_if_superseded(s: &Shared, pin: &[u8]) {
    let own = known_generation(s).await;
    if let Some((url, generation)) = superseded_by(s, pin, own).await {
        stand_down(s, url, generation).await;
    }
}

/// At start: a host whose group moved to its backup host while this computer was away joins
/// the new host instead of starting a second one with the same key. True when it stood down.
pub async fn stood_down_at_start(s: &Shared) -> bool {
    let Some(pin) = s.control.read().pin.clone() else {
        return false;
    };
    let own = known_generation(s).await;
    match superseded_by(s, &pin, own).await {
        Some((url, generation)) => {
            stand_down(s, url, generation).await;
            true
        }
        None => false,
    }
}

async fn stand_down(s: &Shared, url: String, generation: i64) {
    let _setup = s.host.setup.lock().await;
    tracing::warn!(%url, generation, "another computer now hosts this group; standing down");
    if let Err(e) = s.host.retire(&s.db).await {
        tracing::error!(error = %format!("{e:#}"), "could not stop this computer's group host");
        return;
    }
    s.discovery_changed.notify_one();
    if let Err(e) = control::follow_host(s, url).await {
        tracing::warn!(error = %e, "could not move to the new group host");
    }
    let _ =
        s.db.set_setting(KNOWN_GENERATION, &generation.to_string())
            .await;
    if !control::relogin(s).await {
        tracing::warn!("could not sign in to the new group host yet");
    }
    let _ =
        s.db.audit(
            "host.stood_down",
            serde_json::json!({ "generation": generation }),
        )
        .await;
    s.notify(
        Severity::Warning,
        "Your group's backup host now hosts the group, so this computer joined it as a member. \
         Jobs and history from before the move stay on this computer only.",
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_host_is_looked_for_often_at_first() {
        let after = |s| look_every(Some(Duration::from_secs(s)));
        assert_eq!(after(0), LOOK_SOON);
        assert_eq!(after(299), LOOK_SOON);
        assert_eq!(after(300), LOOK_EVERY);
        // The host answers, or this computer is the host.
        assert_eq!(look_every(None), LOOK_EVERY);
    }

    fn n(addr: [u8; 4], port: u16, pin: &str, generation: i64) -> Nearby {
        Nearby {
            name: "pc".into(),
            address: Ipv4Addr::from(addr),
            port,
            pin: pin.into(),
            generation,
        }
    }

    #[test]
    fn only_the_same_key_elsewhere_newest_first() {
        let pin = "ab".repeat(16);
        let other = "cd".repeat(16);
        let here = (Ipv4Addr::new(192, 168, 1, 10), 47700);
        let found = same_key_elsewhere(
            &[
                n([192, 168, 1, 10], 47700, &pin, 9),
                n([192, 168, 1, 20], 47700, &pin, 1),
                n([192, 168, 1, 30], 47700, &other, 5),
                n([192, 168, 1, 40], 47700, &pin, 3),
            ],
            &pin,
            Some(here),
        );
        let addrs: Vec<_> = found.iter().map(|n| n.address.octets()[3]).collect();
        assert_eq!(
            addrs,
            [40, 20],
            "the current address and other keys are skipped"
        );
        // A host checking for a successor considers its own address too (another port).
        assert_eq!(same_key_elsewhere(&found, &pin, None).len(), 2);
    }

    #[test]
    fn lan_targets_are_pinned_private_ipv4() {
        assert_eq!(
            lan_target("https://192.168.1.4:47700"),
            Some((Ipv4Addr::new(192, 168, 1, 4), 47700))
        );
        assert_eq!(lan_target("https://8.8.8.8:47700"), None);
        assert_eq!(lan_target("http://192.168.1.4:47700"), None);
        assert_eq!(lan_target("https://cp.example.net"), None);
    }

    #[test]
    fn copies_must_carry_the_pinned_key() {
        let dir = tempfile::tempdir().unwrap();
        let id = nc_identity::DeviceIdentity::load_or_create(&dir.path().join("k"), "cp").unwrap();
        let copy = HostBackupArchive {
            generation: 0,
            tls_key: String::new(),
            tls_cert: id.cert_der().to_vec(),
            database: serde_json::json!({}),
        };
        let fp = id.fingerprint().0;
        assert!(copy_matches(&copy, &fp[..16]));
        assert!(copy_matches(&copy, &fp));
        assert!(!copy_matches(&copy, &[0u8; 16]));
        assert!(!copy_matches(&copy, &[]));
    }

    #[test]
    fn copies_round_trip_sealed() {
        let dir = tempfile::tempdir().unwrap();
        let b = BackupHost::new(dir.path());
        assert!(!b.has_copy());
        let saved = Saved {
            copied_at: Utc::now(),
            pin: "ab".repeat(16),
            copy: HostBackupArchive {
                generation: 4,
                tls_key: "-----BEGIN PRIVATE KEY-----".into(),
                tls_cert: vec![1, 2, 3],
                database: serde_json::json!({ "accounts": [] }),
            },
        };
        b.save(&saved).unwrap();
        assert!(b.has_copy());
        let raw = std::fs::read(dir.path().join(FILE)).unwrap();
        if nc_identity::keystore::protects_at_rest() {
            assert!(!String::from_utf8_lossy(&raw).contains("PRIVATE KEY"));
        }
        assert_eq!(
            BackupHost::new(dir.path())
                .load()
                .unwrap()
                .unwrap()
                .copy
                .generation,
            4
        );
        b.forget().unwrap();
        assert!(!b.has_copy() && !dir.path().join(FILE).exists());
    }
}
