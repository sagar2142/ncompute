//! Optional copy of account activity to the developer's MongoDB (ADR-0021).
//!
//! The group host's PostgreSQL stays the source of truth; this sends a copy of who has an
//! account and when they register, sign in, sign out or change their password to the
//! database `ncompute` (collections `users` and `events`). Never sent: passwords, password
//! hashes, tokens, IP addresses.
//!
//! The connection string comes from `NC_MONGODB_URI` (environment, never a command-line
//! argument) and is never logged; only its host name is. Writes go through a bounded queue
//! and a background task: sign-in never waits for MongoDB, and a MongoDB outage only delays
//! the copy (retried with back-off; the oldest entries are dropped if the queue fills).

use mongodb::bson::{DateTime as BsonDateTime, Document, doc};
use mongodb::options::{ClientOptions, UpdateOptions};
use std::time::Duration;
use tokio::sync::mpsc;

/// Database that holds the copy.
pub const DATABASE: &str = "ncompute";
const QUEUE: usize = 10_000;

/// One account action to copy.
#[derive(Debug, Clone)]
pub struct AccountEvent {
    pub kind: &'static str,
    pub account_id: uuid::Uuid,
    pub email: String,
    pub display_name: Option<String>,
    pub at: chrono::DateTime<chrono::Utc>,
}

impl AccountEvent {
    pub fn new(
        kind: &'static str,
        account_id: uuid::Uuid,
        email: &str,
        display_name: Option<&str>,
    ) -> Self {
        Self {
            kind,
            account_id,
            email: email.to_string(),
            display_name: display_name.map(str::to_string),
            at: chrono::Utc::now(),
        }
    }
}

/// Sends account activity to MongoDB in the background.
#[derive(Debug, Clone)]
pub struct Mirror {
    tx: mpsc::Sender<AccountEvent>,
}

/// The host part of a MongoDB connection string, for logs (no user name, no password).
pub fn redacted_host(uri: &str) -> String {
    let rest = uri.split_once("://").map_or(uri, |(_, r)| r);
    let after_auth = rest.rsplit_once('@').map_or(rest, |(_, h)| h);
    after_auth
        .split(['/', '?'])
        .next()
        .unwrap_or("")
        .to_string()
}

/// What to do about an error whose own words do not say it. Atlas drops the TLS handshake with
/// an "internal error" alert when the computer's internet address is not on its access list.
fn hint(error: &str) -> &'static str {
    if error.contains("fatal alert: InternalError") {
        ". MongoDB Atlas answers like this when it does not know this computer's internet \
         address: add it in Atlas under Network Access"
    } else {
        ""
    }
}

/// The `events` document for one action.
pub fn event_doc(e: &AccountEvent, host: &str) -> Document {
    let mut d = doc! {
        "type": e.kind,
        "account_id": e.account_id.to_string(),
        "email": e.email.to_lowercase(),
        "at": BsonDateTime::from_millis(e.at.timestamp_millis()),
        "host": host,
    };
    if let Some(n) = &e.display_name {
        d.insert("display_name", n.as_str());
    }
    d
}

/// The `users` update for one action (upsert by account id).
pub fn user_update(e: &AccountEvent, host: &str) -> Document {
    let at = BsonDateTime::from_millis(e.at.timestamp_millis());
    let mut set = doc! { "email": e.email.to_lowercase(), "host": host, "updated_at": at };
    if let Some(n) = &e.display_name {
        set.insert("display_name", n.as_str());
    }
    let mut update = doc! {
        "$set": set,
        "$setOnInsert": { "created_at": at },
    };
    if e.kind == "login" || e.kind == "register" {
        update
            .get_document_mut("$set")
            .expect("just built")
            .insert("last_login_at", at);
        update.insert("$inc", doc! { "logins": 1 });
    }
    update
}

impl Mirror {
    /// Connect (lazily: the driver connects in the background) and start the writer.
    pub async fn start(uri: &str, host: String) -> anyhow::Result<Self> {
        let mut opts = ClientOptions::parse(uri).await?;
        opts.app_name = Some("ncompute-control-plane".into());
        opts.server_selection_timeout = Some(Duration::from_secs(15));
        opts.connect_timeout = Some(Duration::from_secs(10));
        let client = mongodb::Client::with_options(opts)?;
        let db = client.database(DATABASE);
        let users = db.collection::<Document>("users");
        let events = db.collection::<Document>("events");
        let (tx, mut rx) = mpsc::channel::<AccountEvent>(QUEUE);
        tokio::spawn(async move {
            let upsert = UpdateOptions::builder().upsert(true).build();
            while let Some(e) = rx.recv().await {
                let mut wait = Duration::from_secs(1);
                loop {
                    let r = async {
                        users
                            .update_one(
                                doc! { "_id": e.account_id.to_string() },
                                user_update(&e, &host),
                            )
                            .with_options(upsert.clone())
                            .await?;
                        if e.kind != "sync" {
                            events.insert_one(event_doc(&e, &host)).await?;
                        }
                        Ok::<_, mongodb::error::Error>(())
                    }
                    .await;
                    match r {
                        Ok(()) => break,
                        Err(err) => {
                            let error = err.kind.to_string();
                            tracing::warn!(
                                error,
                                retry_in_s = wait.as_secs(),
                                "MongoDB copy delayed; retrying{}",
                                hint(&error)
                            );
                            tokio::time::sleep(wait).await;
                            wait = (wait * 2).min(Duration::from_secs(300));
                        }
                    }
                }
            }
        });
        Ok(Self { tx })
    }

    /// Queue an action; never blocks sign-in.
    pub fn record(&self, e: AccountEvent) {
        if let Err(mpsc::error::TrySendError::Full(_)) = self.tx.try_send(e) {
            tracing::warn!("MongoDB copy queue is full; an account event was dropped");
        }
    }

    /// Copy every existing account once (accounts made before the copy was turned on).
    pub async fn backfill(&self, pool: &sqlx::PgPool) -> anyhow::Result<usize> {
        use sqlx::Row;
        let rows = sqlx::query("SELECT id, email, display_name FROM accounts")
            .fetch_all(pool)
            .await?;
        let n = rows.len();
        for r in rows {
            let id: uuid::Uuid = r.get(0);
            let email: String = r.get(1);
            let name: String = r.get(2);
            self.record(AccountEvent::new("sync", id, &email, Some(&name)));
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_atlas_refusal_says_where_to_allow_this_computer() {
        // As logged on 2026-12-16, shortened.
        let refused = "Server selection timeout: No available servers. Topology: { Type: \
            ReplicaSetNoPrimary, Servers: [ { Type: Unknown, Error: Kind: I/O error: received \
            fatal alert: InternalError } ] }";
        assert!(hint(refused).contains("Network Access"));
        assert_eq!(hint("Server selection timeout: No available servers."), "");
    }

    #[test]
    fn connection_string_secrets_never_reach_logs() {
        assert_eq!(
            redacted_host(
                "mongodb+srv://user:p%40ss@cluster0.example.mongodb.net/?retryWrites=true"
            ),
            "cluster0.example.mongodb.net"
        );
        assert_eq!(
            redacted_host("mongodb://h1:27017,h2:27017/db"),
            "h1:27017,h2:27017"
        );
    }

    #[test]
    fn documents_carry_no_secrets() {
        let e = AccountEvent::new(
            "login",
            uuid::Uuid::nil(),
            "Maria@Example.org",
            Some("Maria"),
        );
        let ev = event_doc(&e, "host-a");
        let up = user_update(&e, "host-a");
        for d in [&ev, &up] {
            let text = d.to_string().to_lowercase();
            assert!(
                !text.contains("password") && !text.contains("token") && !text.contains("hash"),
                "{text}"
            );
        }
        assert_eq!(ev.get_str("email").unwrap(), "maria@example.org");
        assert_eq!(ev.get_str("type").unwrap(), "login");
        assert!(up.get_document("$inc").is_ok(), "a login counts");
        let sync = user_update(
            &AccountEvent::new("sync", uuid::Uuid::nil(), "a@b.co", None),
            "h",
        );
        assert!(
            sync.get_document("$inc").is_err(),
            "a sync does not count as a login"
        );
    }
}
