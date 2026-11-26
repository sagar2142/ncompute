//! JSON API contracts (ADR-0009). Versioned under `/v1`.
//!
//! - [`local`]: desktop app ↔ local agent (loopback, bearer token; ADR-0003)
//! - [`control`]: agent ↔ control plane (HTTPS)

/// `Debug` that prints secrets (passwords, bearer tokens, join codes) as `<hidden>`, so a log
/// line or error message can never leak one.
#[macro_export]
macro_rules! redacted_debug {
    ($t:ident { $($field:ident),* } hide { $($secret:ident),* }) => {
        impl std::fmt::Debug for $t {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_struct(stringify!($t))
                    $(.field(stringify!($field), &self.$field))*
                    $(.field(stringify!($secret), &"<hidden>"))*
                    .finish()
            }
        }
    };
}

pub mod control;
pub mod local;
pub mod workspace;

use serde::{Deserialize, Serialize};

/// Uniform error body for every endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    /// Stable machine-readable code, e.g. `UNAUTHORIZED`, `STALE_EPOCH`, `NOT_FOUND`,
    /// `INVALID`, `CONFLICT`, `UNSUPPORTED`, `UNAVAILABLE`.
    pub code: String,
    pub message: String,
}

impl ApiError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

pub mod codes {
    pub const UNAUTHORIZED: &str = "UNAUTHORIZED";
    pub const FORBIDDEN: &str = "FORBIDDEN";
    pub const NOT_FOUND: &str = "NOT_FOUND";
    pub const INVALID: &str = "INVALID";
    pub const CONFLICT: &str = "CONFLICT";
    pub const STALE_EPOCH: &str = "STALE_EPOCH";
    pub const UNSUPPORTED: &str = "UNSUPPORTED";
    pub const UNAVAILABLE: &str = "UNAVAILABLE";
    pub const RATE_LIMITED: &str = "RATE_LIMITED";
    pub const INTERNAL: &str = "INTERNAL";
}

#[cfg(test)]
mod redaction_tests {
    #[test]
    fn secrets_never_print() {
        let r = crate::control::LoginRequest {
            email: "a@b.co".into(),
            password: "correct-horse-battery".into(),
        };
        let d = format!("{r:?}");
        assert!(
            d.contains("a@b.co") && d.contains("<hidden>") && !d.contains("correct-horse"),
            "{d}"
        );
        let t = crate::control::DeviceTokenResponse {
            token: "secret-token-value".into(),
            expires_at: chrono::Utc::now(),
        };
        assert!(!format!("{t:?}").contains("secret-token-value"));
    }
}
