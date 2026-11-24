//! JSON API contracts (ADR-0009). Versioned under `/v1`.
//!
//! - [`local`]: desktop app ↔ local agent (loopback, bearer token; ADR-0003)
//! - [`control`]: agent ↔ control plane (HTTPS)

pub mod control;
pub mod local;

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
