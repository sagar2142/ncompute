//! Workload migration state machine (`docs/architecture/08-migration-and-recovery.md` §2).
//!
//! The control plane persists the state and every transition (`migration_events`), and
//! after a restart re-issues the effects of the current state. Effects are idempotent.
//!
//! Ownership moves only at `OwnershipTransferred`, as a compare-and-set on the job's
//! execution epoch. Before that point the source still holds the lease (paused at its
//! checkpoint), so any failure rolls back by resuming the source: **no progress is lost**.

use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum State {
    Requested,
    Authorized,
    DestValidated,
    DestReserved,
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
    pub const ALL: [State; 15] = [
        State::Requested,
        State::Authorized,
        State::DestValidated,
        State::DestReserved,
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
            DestReserved => Checkpointing,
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

/// Benefit model for *automatic* migration (§3): migrate only if the expected gain beats
/// the full cost by 25%, and the destination has thermal headroom.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CostInputs {
    pub checkpoint_s: f64,
    pub transfer_s: f64,
    pub restore_s: f64,
    pub remaining_work_s_at_source: f64,
    pub remaining_work_s_at_dest: f64,
    pub dest_thermal_headroom_c: f64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CostDecision {
    pub migrate: bool,
    pub cost_s: f64,
    pub gain_s: f64,
    pub reason: String,
}

pub fn evaluate(c: &CostInputs) -> CostDecision {
    let cost_s = c.checkpoint_s + c.transfer_s + c.restore_s;
    let gain_s = c.remaining_work_s_at_source - c.remaining_work_s_at_dest;
    let (migrate, reason) = if c.dest_thermal_headroom_c < 10.0 {
        (
            false,
            format!(
                "destination thermal headroom {:.0} °C < 10 °C",
                c.dest_thermal_headroom_c
            ),
        )
    } else if gain_s > 1.25 * cost_s {
        (
            true,
            format!("gain {gain_s:.0} s > 1.25 × cost {cost_s:.0} s"),
        )
    } else {
        (
            false,
            format!("gain {gain_s:.0} s does not justify cost {cost_s:.0} s"),
        )
    };
    CostDecision {
        migrate,
        cost_s,
        gain_s,
        reason,
    }
}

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
        assert_eq!(steps.len(), 13);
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

    #[test]
    fn cost_model() {
        let c = CostInputs {
            checkpoint_s: 5.0,
            transfer_s: 20.0,
            restore_s: 5.0,
            remaining_work_s_at_source: 600.0,
            remaining_work_s_at_dest: 300.0,
            dest_thermal_headroom_c: 25.0,
        };
        assert!(evaluate(&c).migrate);
        assert!(
            !evaluate(&CostInputs {
                remaining_work_s_at_source: 330.0,
                ..c
            })
            .migrate
        );
        assert!(
            !evaluate(&CostInputs {
                dest_thermal_headroom_c: 5.0,
                ..c
            })
            .migrate
        );
    }
}
