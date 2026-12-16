//! Checkpoint / artifact transfer over the QUIC fabric (`02-protocols.md`, transfer), and
//! link measurement.
//!
//! **Pull model.** The receiver asks; holders answer. Every chunk is re-verified (BLAKE3 of
//! the decoded bytes) before the receiver keeps it, so a holder cannot inject data.
//!
//! **Multi-source fetch.** The receiver gets the manifest from any holder, works out which
//! chunks it lacks (dedup + resume), and puts them in one shared queue. Workers on every
//! reachable holder take batches from that queue (work stealing), so a fast holder serves
//! more and a slow or failing one serves less. A batch that fails (holder gone, chunk
//! missing, chunk corrupt) goes back to the queue for another holder. Batch size adapts per
//! worker to keep each request around [`TARGET_BATCH`] long. Several workers per holder keep
//! the link busy while the receiver verifies and writes earlier chunks.
//!
//! **Bandwidth probes** measure what a link actually delivers (the scheduler's ECT and the
//! migration cost model use it). They are small, low priority, and rate-limited by the
//! serving side.
//!
//! **Upload cap.** Everything a holder serves (chunks and probes) passes one shared
//! [`UploadLimiter`] set from the owner's `max_upload_mbps`.

mod catalog;
mod fetch;
mod limit;
mod probe;
mod server;

pub use catalog::image_catalog;
pub use fetch::{
    FetchOptions, FetchProgress, FetchStats, HolderStats, fetch, fetch_manifest_only,
    fetch_tracked, fetch_with,
};
pub use limit::UploadLimiter;
pub use probe::{MAX_PROBE_BYTES, ProbeResult, probe};
pub use server::{ImageProvider, TransferServer};

use std::time::Duration;

/// Upper bound on one stored chunk on the wire (CAS stored form never exceeds this).
pub(crate) const MAX_STORED: u64 = 2 * nc_cas::MAX_CHUNK as u64 + 64;
/// Most chunk hashes accepted in one `FetchChunks` request.
pub const MAX_BATCH: usize = 256;
/// Each worker aims for requests of about this duration.
pub const TARGET_BATCH: Duration = Duration::from_millis(500);

#[cfg(test)]
mod tests;
