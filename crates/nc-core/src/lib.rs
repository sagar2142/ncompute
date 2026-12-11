//! Shared domain model for Ncompute Elastic Compute.
//!
//! This crate is deliberately IO-free. It defines identifiers, hardware inventory and
//! telemetry shapes, health states, the resource model, sharing policy, and job types.
//! Every other crate speaks in these types; wire encodings (JSON DTOs in `nc-api`,
//! Protobuf in `nc-proto`) are thin mappings over them.

pub mod environment;
pub mod experiment;
pub mod hardware;
pub mod health;
pub mod ids;
pub mod job;
pub mod net;
pub mod policy;
pub mod resources;
pub mod workspace;

pub use ids::{AccountId, DeviceId, Epoch, Hash32, JobId, RoomId};

/// Semantic version of the agent ↔ control-plane ↔ desktop contract.
pub const PROTOCOL_VERSION: &str = "1.0.0";
