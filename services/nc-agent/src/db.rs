//! Local SQLite persistence (WAL).

use anyhow::Context;
use chrono::Utc;
use nc_core::policy::SharingPolicy;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Row, SqlitePool};
use std::path::Path;
use std::str::FromStr;

#[derive(Clone, Debug)]
pub struct Db {
    pool: SqlitePool,
    rt: tokio::runtime::Handle,
}

impl Db {
    pub async fn open(data_dir: &Path) -> anyhow::Result<Self> {
        let path = data_dir.join("agent.db");
        let opts = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))?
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
