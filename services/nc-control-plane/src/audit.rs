//! Hash-chained, append-only audit log (threat model T11).
//!
//! `hash = BLAKE3(prev_hash ‖ canonical(at, actor_account, actor_device, action, target, detail))`.
//! Appends are serialized with a transaction-scoped advisory lock so the chain stays linear.
//! UPDATE/DELETE are rejected by a database trigger.

use chrono::{DateTime, SubsecRound, Utc};
use nc_core::{AccountId, DeviceId};
use sqlx::{PgPool, Postgres, Row, Transaction};

const AUDIT_LOCK_KEY: i64 = 0x006e_6361_7564_6974; // "ncaudit" in ASCII

pub struct Event<'a> {
    pub actor_account: Option<AccountId>,
    pub actor_device: Option<DeviceId>,
    pub action: &'a str,
    pub target: Option<String>,
    pub detail: serde_json::Value,
}

/// JSON with object keys sorted at every level, whatever serde_json's features.
fn canonical_json(v: serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Object(map) => {
            let mut entries: Vec<(String, serde_json::Value)> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            serde_json::Value::Object(
                entries
                    .into_iter()
                    .map(|(k, v)| (k, canonical_json(v)))
                    .collect(),
            )
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.into_iter().map(canonical_json).collect())
        }
        other => other,
    }
}

fn digest(
    prev: &[u8],
    at: DateTime<Utc>,
    acc: Option<uuid::Uuid>,
    dev: Option<uuid::Uuid>,
    action: &str,
    target: Option<&str>,
    detail: &serde_json::Value,
) -> Vec<u8> {
    let mut h = blake3::Hasher::new();
    h.update(prev);
    // Keys sorted explicitly at every level: PostgreSQL's jsonb reorders them when stored,
    // and serde_json keeps insertion order when a dependency enables `preserve_order` (the
    // MongoDB driver does), so the order at write time and at verification would differ.
    let canonical = serde_json::json!([
        at.to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
        acc,
        dev,
        action,
        target,
        canonical_json(detail.clone())
    ]);
    h.update(canonical.to_string().as_bytes());
    h.finalize().as_bytes().to_vec()
}

pub async fn append_tx(tx: &mut Transaction<'_, Postgres>, e: Event<'_>) -> sqlx::Result<i64> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(AUDIT_LOCK_KEY)
        .execute(&mut **tx)
        .await?;
    let prev: Vec<u8> = sqlx::query("SELECT hash FROM audit_log ORDER BY seq DESC LIMIT 1")
        .fetch_optional(&mut **tx)
        .await?
        .map(|r| r.get(0))
        .unwrap_or_else(|| vec![0u8; 32]);
    // Postgres stores microseconds; truncate so verification recomputes the same bytes.
    let at = Utc::now().trunc_subsecs(6);
    let acc = e.actor_account.map(|a| a.0);
    let dev = e.actor_device.map(|d| d.0);
    let hash = digest(
        &prev,
        at,
        acc,
        dev,
        e.action,
        e.target.as_deref(),
        &e.detail,
    );
    let row = sqlx::query(
        "INSERT INTO audit_log(at, actor_account, actor_device, action, target, detail, prev_hash, hash)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8) RETURNING seq",
    )
    .bind(at)
    .bind(acc)
    .bind(dev)
    .bind(e.action)
    .bind(&e.target)
    .bind(&e.detail)
    .bind(&prev)
    .bind(&hash)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get(0))
}

pub async fn append(pool: &PgPool, e: Event<'_>) -> sqlx::Result<i64> {
    let mut tx = pool.begin().await?;
    let seq = append_tx(&mut tx, e).await?;
    tx.commit().await?;
    Ok(seq)
}

/// Recompute the whole chain. Returns the first broken `seq`, if any.
pub async fn verify(pool: &PgPool) -> sqlx::Result<Option<i64>> {
    let rows = sqlx::query(
        "SELECT seq, at, actor_account, actor_device, action, target, detail, prev_hash, hash
         FROM audit_log ORDER BY seq",
    )
    .fetch_all(pool)
    .await?;
    let mut prev = vec![0u8; 32];
    for r in rows {
        let seq: i64 = r.get(0);
        let stored_prev: Vec<u8> = r.get(7);
        let stored: Vec<u8> = r.get(8);
        let target: Option<String> = r.get(5);
        let detail: serde_json::Value = r.get(6);
        let action: String = r.get(4);
        let h = digest(
            &prev,
            r.get(1),
            r.get(2),
            r.get(3),
            &action,
            target.as_deref(),
            &detail,
        );
        if stored_prev != prev || stored != h {
            return Ok(Some(seq));
        }
        prev = stored;
    }
    Ok(None)
}

#[cfg(test)]
mod canonical_tests {
    #[test]
    fn audit_digest_ignores_key_order() {
        let at = chrono::Utc::now();
        let a = serde_json::json!({ "room": "r", "device": { "z": 1, "a": 2 } });
        let mut m = serde_json::Map::new();
        m.insert("device".into(), serde_json::json!({ "a": 2, "z": 1 }));
        m.insert("room".into(), serde_json::json!("r"));
        let b = serde_json::Value::Object(m);
        assert_eq!(
            super::digest(b"p", at, None, None, "x", None, &a),
            super::digest(b"p", at, None, None, "x", None, &b)
        );
    }
}
