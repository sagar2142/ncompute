//! Experiment tracking and early stopping for sweeps.
//!
//! A workload records metrics with `ncompute.metric(loss=0.3, step=5)`. A sweep may name one
//! of them in [`EarlyStop`]: the group host then stops a running trial whose best value so far
//! is worse than the median of the other trials' best values at the same step (the median
//! stopping rule), so its computer goes to the trials still waiting.

use serde::{Deserialize, Serialize};

/// The error of a trial the group host stopped early. A sweep whose other trials succeeded
/// still succeeds.
pub const STOPPED_EARLY: &str = "Stopped early";

/// Whether lower or higher values of the metric are better.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Goal {
    /// Lower is better (loss, error).
    Min,
    /// Higher is better (accuracy, reward).
    Max,
}

impl Goal {
    fn better(self, a: f64, b: f64) -> bool {
        match self {
            Self::Min => a < b,
            Self::Max => a > b,
        }
    }
}

/// Stop trials that fall behind (a sweep's `stop_early`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EarlyStop {
    /// The metric the trials are compared on.
    pub metric: String,
    pub goal: Goal,
    /// A trial is compared only once it recorded this step (warm-up: early steps are noisy).
    #[serde(default = "default_after_steps")]
    pub after_steps: u64,
    /// ...and only against at least this many other trials that reached the same step.
    #[serde(default = "default_min_trials")]
    pub min_trials: u32,
}

fn default_after_steps() -> u64 {
    5
}

fn default_min_trials() -> u32 {
    3
}

impl EarlyStop {
    pub fn validate(&self) -> Result<(), String> {
        if !crate::job::valid_metric_name(&self.metric) {
            return Err("Name the metric to compare trials on (letters, digits, _ . / -).".into());
        }
        if self.after_steps == 0 || self.after_steps > 1_000_000 {
            return Err("Compare trials from step 1 to 1,000,000.".into());
        }
        if !(1..=255).contains(&self.min_trials) {
            return Err("Compare against 1 to 255 other trials.".into());
        }
        Ok(())
    }
}

/// Why a trial was stopped: its best value by `step`, and the median of the others'.
#[derive(Debug, Clone, PartialEq)]
pub struct StopDecision {
    pub step: u64,
    pub best: f64,
    pub median: f64,
    pub compared: usize,
}

impl StopDecision {
    pub fn reason(&self, rule: &EarlyStop) -> String {
        format!(
            "{STOPPED_EARLY}: best {} {} by step {} was {} than the median {} of {} other trials.",
            rule.metric,
            fmt(self.best),
            self.step,
            match rule.goal {
                Goal::Min => "higher",
                Goal::Max => "lower",
            },
            fmt(self.median),
            self.compared
        )
    }
}

fn fmt(v: f64) -> String {
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-" {
        "0".into()
    } else {
        s.into()
    }
}

/// The best value among the points up to `step` (points in step order).
fn best_until(goal: Goal, points: &[(u64, f64)], step: u64) -> Option<f64> {
    points
        .iter()
        .take_while(|(s, _)| *s <= step)
        .map(|&(_, v)| v)
        .reduce(|a, b| if goal.better(b, a) { b } else { a })
}

/// The median stopping rule for one running trial. `trial` and each of `others` are that
/// trial's points of the rule's metric, in step order.
pub fn should_stop(
    rule: &EarlyStop,
    trial: &[(u64, f64)],
    others: &[&[(u64, f64)]],
) -> Option<StopDecision> {
    let &(step, _) = trial.last()?;
    if step < rule.after_steps {
        return None;
    }
    let best = best_until(rule.goal, trial, step)?;
    let mut theirs: Vec<f64> = others
        .iter()
        .filter(|o| o.last().is_some_and(|&(s, _)| s >= step))
        .filter_map(|o| best_until(rule.goal, o, step))
        .collect();
    if theirs.len() < rule.min_trials as usize {
        return None;
    }
    theirs.sort_by(f64::total_cmp);
    let n = theirs.len();
    let median = if n % 2 == 1 {
        theirs[n / 2]
    } else {
        (theirs[n / 2 - 1] + theirs[n / 2]) / 2.0
    };
    rule.goal.better(median, best).then_some(StopDecision {
        step,
        best,
        median,
        compared: n,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(goal: Goal) -> EarlyStop {
        EarlyStop {
            metric: "loss".into(),
            goal,
            after_steps: 2,
            min_trials: 3,
        }
    }

    fn curve(values: &[f64]) -> Vec<(u64, f64)> {
        values
            .iter()
            .enumerate()
            .map(|(i, &v)| (i as u64, v))
            .collect()
    }

    #[test]
    fn a_trial_worse_than_the_median_at_the_same_step_is_stopped() {
        let r = rule(Goal::Min);
        let good = [
            curve(&[1.0, 0.8, 0.5, 0.4]),
            curve(&[1.0, 0.7, 0.6, 0.5]),
            curve(&[1.0, 0.9, 0.7, 0.6]),
        ];
        let others: Vec<&[(u64, f64)]> = good.iter().map(Vec::as_slice).collect();
        let bad = curve(&[1.0, 0.95, 0.9]);
        let d = should_stop(&r, &bad, &others).expect("stopped");
        assert_eq!((d.step, d.best, d.median, d.compared), (2, 0.9, 0.6, 3));
        assert_eq!(
            d.reason(&r),
            "Stopped early: best loss 0.9 by step 2 was higher than the median 0.6 of 3 other trials."
        );
        // As good as the median, or better: it keeps running.
        assert_eq!(should_stop(&r, &curve(&[1.0, 0.9, 0.6]), &others), None);
        assert_eq!(should_stop(&r, &curve(&[1.0, 0.5, 0.45]), &others), None);
    }

    #[test]
    fn nothing_is_stopped_before_the_warm_up_or_without_enough_trials_that_got_as_far() {
        let r = rule(Goal::Min);
        let good = [
            curve(&[0.1, 0.1, 0.1]),
            curve(&[0.1, 0.1, 0.1]),
            curve(&[0.1, 0.1]),
        ];
        let others: Vec<&[(u64, f64)]> = good.iter().map(Vec::as_slice).collect();
        assert_eq!(
            should_stop(&r, &curve(&[9.0, 9.0]), &others),
            None,
            "step 1 < after_steps"
        );
        // At step 2 only two others got that far.
        assert_eq!(should_stop(&r, &curve(&[9.0, 9.0, 9.0]), &others), None);
        assert_eq!(should_stop(&r, &[], &others), None);
    }

    #[test]
    fn higher_is_better_and_the_best_value_so_far_counts() {
        let r = rule(Goal::Max);
        let good = [
            curve(&[0.5, 0.7, 0.8]),
            curve(&[0.5, 0.6, 0.7]),
            curve(&[0.4, 0.6, 0.9]),
            curve(&[0.2, 0.3, 0.4]),
        ];
        let others: Vec<&[(u64, f64)]> = good.iter().map(Vec::as_slice).collect();
        // Median of 0.8, 0.7, 0.9, 0.4 is 0.75. A dip after a good step is not held against it.
        assert_eq!(should_stop(&r, &curve(&[0.5, 0.76, 0.1]), &others), None);
        let d = should_stop(&r, &curve(&[0.5, 0.6, 0.7]), &others).expect("stopped");
        assert!((d.median - 0.75).abs() < 1e-9);
        assert!(d.reason(&r).contains("was lower than the median 0.75"));
    }

    #[test]
    fn rules_are_validated() {
        assert!(rule(Goal::Min).validate().is_ok());
        let mut r = rule(Goal::Min);
        r.metric = "bad name".into();
        assert!(r.validate().is_err());
        let mut r = rule(Goal::Min);
        r.after_steps = 0;
        assert!(r.validate().is_err());
        let mut r = rule(Goal::Min);
        r.min_trials = 0;
        assert!(r.validate().is_err());
        let parsed: EarlyStop = serde_json::from_str(r#"{"metric":"acc","goal":"max"}"#).unwrap();
        assert_eq!((parsed.after_steps, parsed.min_trials), (5, 3));
    }
}
