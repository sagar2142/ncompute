//! Portable group membership, with a fixed set of tables and parameterized import. Used by
//! the owner's encrypted backup file (`--backup-group` / `--restore-group`) and by the backup
//! host's copy (ADR-0027).

use anyhow::{Context, ensure};
use serde_json::{Map, Value};
use sqlx::PgPool;
use std::io::Read;

const TABLES: [&str; 5] = [
    "accounts",
    "devices",
    "rooms",
    "room_members",
    "room_devices",
];
pub const MAX_DATA: usize = 8 * 1024 * 1024;

/// A consistent snapshot of the membership tables.
pub async fn snapshot(pool: &PgPool) -> anyhow::Result<Value> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let mut backup = Map::new();
    for table in TABLES {
        let query = format!("SELECT COALESCE(jsonb_agg(x),'[]'::jsonb) FROM {table} x");
        let data: Value = sqlx::query_scalar(sqlx::AssertSqlSafe(query))
            .fetch_one(&mut *tx)
            .await?;
        backup.insert(table.into(), data);
    }
    tx.commit().await?;
    let backup = Value::Object(backup);
    ensure!(
        serde_json::to_vec(&backup)?.len() <= MAX_DATA,
        "Group membership exceeds the backup size limit."
    );
    Ok(backup)
}

pub async fn export(pool: &PgPool) -> anyhow::Result<()> {
    let data = serde_json::to_vec(&snapshot(pool).await?)?;
    std::io::Write::write_all(&mut std::io::stdout().lock(), &data)?;
    Ok(())
}

/// Import a snapshot from stdin into an empty database. `generation` sets the hosting
/// generation (a backup host taking over passes its copy's generation plus one).
pub async fn restore(pool: &PgPool, generation: Option<i64>) -> anyhow::Result<()> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .take(MAX_DATA as u64 + 1)
        .read_to_end(&mut bytes)?;
    restore_from(pool, &bytes, generation).await
}

/// [`restore`] from bytes already read.
pub async fn restore_from(
    pool: &PgPool,
    bytes: &[u8],
    generation: Option<i64>,
) -> anyhow::Result<()> {
    ensure!(
        bytes.len() <= MAX_DATA,
        "Group membership exceeds the backup size limit."
    );
    let data: Map<String, Value> = serde_json::from_slice(bytes)?;
    ensure!(data.len() == TABLES.len(), "Invalid group backup tables.");
    let mut tx = pool.begin().await?;
    let populated: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM accounts)")
        .fetch_one(&mut *tx)
        .await?;
    ensure!(!populated, "Restore requires an empty group database.");
    for table in TABLES {
        let rows = data
            .get(table)
            .and_then(Value::as_array)
            .context("Invalid group backup rows")?;
        let query =
            format!("INSERT INTO {table} SELECT * FROM jsonb_populate_recordset(NULL::{table},$1)");
        sqlx::query(sqlx::AssertSqlSafe(query))
            .bind(serde_json::json!(rows))
            .execute(&mut *tx)
            .await?;
    }
    // Fresh heartbeats are required after a move.
    sqlx::query("UPDATE devices SET last_seen_at=NULL")
        .execute(&mut *tx)
        .await?;
    if let Some(generation) = generation {
        ensure!(generation >= 0, "Invalid hosting generation.");
        sqlx::query("UPDATE host_state SET generation = $1")
            .bind(generation)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}
