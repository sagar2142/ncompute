//! Local SQLite persistence (WAL).

use anyhow::Context;
use chrono::Utc;
use nc_core::policy::SharingPolicy;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Row, SqlitePool};
use std::path::Path;

#[derive(Clone, Debug)]
pub struct Db {
    pool: SqlitePool,
    rt: tokio::runtime::Handle,
}

impl Db {
    pub async fn open(data_dir: &Path) -> anyhow::Result<Self> {
        let path = data_dir.join("agent.db");
        #[cfg(unix)]
        protect_database_files(data_dir)?;
        let opts = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await
            .with_context(|| format!("opening {}", path.display()))?;
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .context("agent migrations")?;
        Ok(Self {
            pool,
            rt: tokio::runtime::Handle::current(),
        })
    }

    pub async fn get_setting(&self, key: &str) -> anyhow::Result<Option<String>> {
        let row = sqlx::query("SELECT value FROM settings WHERE key = ?")
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|r| r.get::<String, _>(0)))
    }

    pub async fn set_setting(&self, key: &str, value: &str) -> anyhow::Result<()> {
        sqlx::query("INSERT INTO settings(key, value) VALUES(?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value")
            .bind(key)
            .bind(value)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn delete_setting(&self, key: &str) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM settings WHERE key = ?")
            .bind(key)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn restore_host(&self, owner: &str, password: &str) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO settings(key,value) VALUES('host.owner',?),('host.database_password',?)
                     ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        )
        .bind(owner)
        .bind(password)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn load_policy(&self) -> anyhow::Result<Option<SharingPolicy>> {
        let row = sqlx::query("SELECT policy_json FROM sharing_policy WHERE id = 1")
            .fetch_optional(&self.pool)
            .await?;
        row.map(|r| serde_json::from_str(&r.get::<String, _>(0)).context("decoding stored policy"))
            .transpose()
    }

    pub async fn save_policy(&self, p: &SharingPolicy) -> anyhow::Result<()> {
        let json = serde_json::to_string(p)?;
        sqlx::query(
            "INSERT INTO sharing_policy(id, version, policy_json, updated_at) VALUES(1, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET version = excluded.version,
               policy_json = excluded.policy_json, updated_at = excluded.updated_at",
        )
        .bind(p.version as i64)
        .bind(json)
        .bind(Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn load_known_peers(
        &self,
    ) -> anyhow::Result<std::collections::HashMap<nc_core::DeviceId, crate::trust::KnownPeer>> {
        let rows = sqlx::query(
            "SELECT device_id, fingerprint, name, first_seen, verified_at FROM known_peers",
        )
        .fetch_all(&self.pool)
        .await?;
        let parse =
            |s: &str| chrono::DateTime::parse_from_rfc3339(s).map(|d| d.with_timezone(&Utc));
        rows.into_iter()
            .map(|r| {
                let id: String = r.get(0);
                Ok((
                    id.parse()?,
                    crate::trust::KnownPeer {
                        fingerprint: r.get(1),
                        name: r.get(2),
                        first_seen: parse(&r.get::<String, _>(3))?,
                        verified_at: r
                            .get::<Option<String>, _>(4)
                            .map(|v| parse(&v))
                            .transpose()?,
                    },
                ))
            })
            .collect()
    }

    pub async fn save_known_peer(
        &self,
        id: nc_core::DeviceId,
        k: &crate::trust::KnownPeer,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO known_peers(device_id, fingerprint, name, first_seen, verified_at) VALUES(?,?,?,?,?)
             ON CONFLICT(device_id) DO UPDATE SET fingerprint = excluded.fingerprint, name = excluded.name,
               first_seen = excluded.first_seen, verified_at = excluded.verified_at",
        )
        .bind(id.to_string())
        .bind(&k.fingerprint)
        .bind(&k.name)
        .bind(k.first_seen.to_rfc3339())
        .bind(k.verified_at.map(|v| v.to_rfc3339()))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn audit(&self, action: &str, detail: serde_json::Value) -> anyhow::Result<()> {
        sqlx::query("INSERT INTO audit_local(at, action, detail_json) VALUES(?, ?, ?)")
            .bind(Utc::now().to_rfc3339())
            .bind(action)
            .bind(detail.to_string())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Audit from a non-async thread (telemetry loop). Fire-and-forget on the runtime.
    pub fn audit_blocking(&self, action: &str, detail: serde_json::Value) {
        let db = self.clone();
        let action = action.to_string();
        self.rt.spawn(async move {
            if let Err(e) = db.audit(&action, detail).await {
                tracing::error!(error = %e, "audit write failed");
            }
        });
    }

    pub async fn recent_audit(&self, limit: i64) -> anyhow::Result<Vec<nc_api::local::AuditEntry>> {
        let rows = sqlx::query(
            "SELECT seq, at, action, detail_json FROM audit_local ORDER BY seq DESC LIMIT ?",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(nc_api::local::AuditEntry {
                    seq: r.get(0),
                    at: chrono::DateTime::parse_from_rfc3339(&r.get::<String, _>(1))?
                        .with_timezone(&Utc),
                    action: r.get(2),
                    detail: serde_json::from_str(&r.get::<String, _>(3))?,
                })
            })
            .collect()
    }
}

#[cfg(unix)]
fn protect_database_files(data_dir: &Path) -> std::io::Result<()> {
    use std::fs::{self, OpenOptions, Permissions};
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    for name in [
        "agent.db",
        "agent.db-wal",
        "agent.db-shm",
        "agent.db-journal",
    ] {
        let path = data_dir.join(name);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => {
                fs::set_permissions(&path, Permissions::from_mode(0o600))?
            }
            Ok(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "invalid agent database file",
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if name == "agent.db" {
                    OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(&path)?;
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
