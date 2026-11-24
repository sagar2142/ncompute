//! Workload migration state machine (`docs/architecture/08-migration-and-recovery.md` §2).
//!
//! The control plane persists the state and every transition (`migration_events`), and
//! after a restart re-issues the effects of the current state. Effects are idempotent.
//!
//! Ownership moves only at `OwnershipTransferred`, as a compare-and-set on the job's
//! execution epoch. Before that point the source still holds the lease (paused at its
//! checkpoint), so any failure rolls back by resuming the source: **no progress is lost**.
//!
//! `DestPreparing` (pre-warming) starts the destination sandbox before the source is asked
//! to checkpoint: container start, imports and model construction happen while the source
//! still runs, and the workload then waits in `restore()` for the checkpoint. The source
//! pauses only once the destination is warm, which takes cold start out of the interruption.

use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum State {
    Requested,
    Authorized,
    DestValidated,
    DestReserved,
    DestPreparing,
    Checkpointing,
    Transferring,
    Verifying,
    Restoring,
    DestReady,
    OwnershipTransferred,
    Resumed,
    SourceStopped,
    Completed,
    Failed,
    RolledBack,
}

impl State {
    pub const ALL: [State; 16] = [
        State::Requested,
        State::Authorized,
        State::DestValidated,
        State::DestReserved,
        State::DestPreparing,
        State::Checkpointing,
        State::Transferring,
        State::Verifying,
        State::Restoring,
        State::DestReady,
        State::OwnershipTransferred,
        State::Resumed,
        State::SourceStopped,
        State::Completed,
        State::Failed,
        State::RolledBack,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            State::Requested => "REQUESTED",
            State::Authorized => "AUTHORIZED",
            State::DestValidated => "DEST_VALIDATED",
            State::DestReserved => "DEST_RESERVED",
            State::DestPreparing => "DEST_PREPARING",
            State::Checkpointing => "CHECKPOINTING",
            State::Transferring => "TRANSFERRING",
            State::Verifying => "VERIFYING",
            State::Restoring => "RESTORING",
            State::DestReady => "DEST_READY",
            State::OwnershipTransferred => "OWNERSHIP_TRANSFERRED",
            State::Resumed => "RESUMED",
            State::SourceStopped => "SOURCE_STOPPED",
            State::Completed => "COMPLETED",
            State::Failed => "FAILED",
            State::RolledBack => "ROLLED_BACK",
        }
    }

    pub fn parse(s: &str) -> Option<State> {
        State::ALL.into_iter().find(|x| x.as_str() == s)
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, State::Completed | State::RolledBack)
    }

    /// The source has been asked to checkpoint and pause (and must be resumed on rollback).
    pub fn source_paused(self) -> bool {
        matches!(
            self,
            State::Checkpointing
                | State::Transferring
                | State::Verifying
                | State::Restoring
                | State::DestReady
        )
    }

    /// Ownership has moved to the destination (the source is fenced).
    pub fn ownership_moved(self) -> bool {
        matches!(
            self,
            State::OwnershipTransferred | State::Resumed | State::SourceStopped | State::Completed
        )
    }

    /// The happy-path successor.
    pub fn next(self) -> Option<State> {
        use State::*;
        Some(match self {
            Requested => Authorized,
            Authorized => DestValidated,
            DestValidated => DestReserved,
            DestReserved => DestPreparing,
            DestPreparing => Checkpointing,
            Checkpointing => Transferring,
            Transferring => Verifying,
            Verifying => Restoring,
            Restoring => DestReady,
            DestReady => OwnershipTransferred,
            OwnershipTransferred => Resumed,
            Resumed => SourceStopped,
            SourceStopped => Completed,
            Completed | Failed | RolledBack => return None,
        })
    }
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid migration transition {from} → {to}")]
pub struct InvalidTransition {
    pub from: State,
    pub to: State,
}

/// Validate a transition: forward one step, or to `Failed` from any non-terminal state,
/// or `Failed → RolledBack`.
pub fn transition(from: State, to: State) -> Result<State, InvalidTransition> {
    let ok = from.next() == Some(to)
        || (to == State::Failed && !from.is_terminal() && from != State::Failed)
        || (from == State::Failed && to == State::RolledBack);
    if ok {
        Ok(to)
    } else {
        Err(InvalidTransition { from, to })
    }
}

/// What recovery a failure requires, given where it happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Recovery {
    /// Before ownership moved: release the destination, resume the paused source.
    ResumeSource,
    /// After ownership moved: the destination owns the job; if it dies, normal lease
    /// expiry re-places the job from the migration checkpoint.
    LeaseRecovery,
}

pub fn recovery_for(failed_in: State) -> Recovery {
    if failed_in.ownership_moved() {
        Recovery::LeaseRecovery
    } else {
        Recovery::ResumeSource
    }
}

pub mod policy;
pub use policy::{CostDecision, CostInputs, Trigger, evaluate};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn happy_path_walks_every_spec_step() {
        let mut s = State::Requested;
        let mut steps = vec![s];
        while let Some(n) = s.next() {
            s = transition(s, n).unwrap();
            steps.push(s);
        }
        assert_eq!(s, State::Completed);
        assert_eq!(steps.len(), 14);
        assert!(!State::DestPreparing.source_paused() && State::Checkpointing.source_paused());
    }

    #[test]
    fn no_skipping_and_failure_rules() {
        assert!(transition(State::Checkpointing, State::DestReady).is_err());
        assert!(
            transition(State::DestReady, State::Resumed).is_err(),
            "ownership must transfer first"
        );
        assert!(transition(State::Transferring, State::Failed).is_ok());
        assert!(transition(State::Completed, State::Failed).is_err());
        assert!(transition(State::Failed, State::RolledBack).is_ok());
        assert!(transition(State::RolledBack, State::Failed).is_err());
        for s in State::ALL {
            assert_eq!(State::parse(s.as_str()), Some(s));
        }
    }

    #[test]
    fn recovery_depends_on_ownership() {
        assert_eq!(recovery_for(State::Restoring), Recovery::ResumeSource);
        assert_eq!(recovery_for(State::DestReady), Recovery::ResumeSource);
        assert_eq!(
            recovery_for(State::OwnershipTransferred),
            Recovery::LeaseRecovery
        );
    }
}
