//! Reachability for devices behind NATs (`02-protocols.md` §3, ADR-0014).
//!
//! - [`stun`]: RFC 5389 Binding request/response. A device asks from its QUIC socket and
//!   learns its server-reflexive address (how NATs map that socket), which it advertises as
//!   a candidate so peers can try a direct path, with hole punching.
//! - [`control`]: the relay's control messages (allocate a session port, bind a side).
//! - [`ticket`]: relay tickets the control plane signs per device pair and holder. The
//!   relay verifies them with a shared secret; it keeps no account or room state.
//! - [`server`]: the relay. It answers STUN and forwards datagrams between the two bound
//!   sides of a session. It forwards QUIC packets end-to-end encrypted with the devices'
//!   pinned mutual TLS: it holds no keys and cannot read or forge traffic.

pub mod control;
pub mod server;
pub mod stun;
pub mod ticket;

pub use server::{RelayConfig, RelayStats, spawn};
pub use ticket::{Ticket, TicketError};
