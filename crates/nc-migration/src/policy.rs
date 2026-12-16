//! Automatic-migration policy (`08-migration-and-recovery.md` §3, `06-scheduling.md` §4).
//!
//! Pure functions. The control plane's rebalancer gathers observations (heartbeat health
//! digests, progress reports, checkpoint metrics), calls these, and acts on the result.
//!
//! What moves work automatically:
//! - **predicted critical** (safety): a relevant subsystem's temperature trend reaches the
//!   critical threshold within [`PREDICTED_CRITICAL_S`];
//! - **low battery** (safety): the device runs on battery below the owner's floor, or the
//!   owner does not allow work on battery at all;
//! - **owner busy** (owner priority): game mode or share-only-while-away holds back shared
//!   work because the owner is using the computer. It skips the benefit model and the budget
//!   like a safety trigger, but must persist for [`CONFIRMATIONS`] evaluations so that a
//!   quick switch to a full-screen window does not move anything;
//! - **sustained throttling** (performance): a relevant subsystem has been THROTTLING for
//!   at least the configured duration, and moving pays for itself by [`BENEFIT_MARGIN`].
//! - **memory pressure** (safety): the device's memory has been WARM (≥ 90% used) for
//!   [`MEMORY_SUSTAIN`]: move before the kernel's OOM killer picks a process, and give the
//!   owner's applications their memory back;
//! - **imbalance** (performance): the job runs here at under [`IMBALANCE_RATIO`]⁻¹ of the
//!   speed another healthy device has measured for this workload class
//!   ([`detect_imbalance`]); the benefit model still decides.
//!
//! Link congestion is not a trigger: a single-device job does not use the network while it
//! runs, and the migration cost already uses the measured link.
//!
//! A device that is already CRITICAL is never a migration source: it stops its work at once
//! (saving a checkpoint only if one fits in a few seconds) and the job resumes elsewhere
//! from its last registered checkpoint. Nothing starts a transfer from a critical device.

use chrono::{DateTime, Utc};
use nc_core::health::{HealthState, SubsystemDigest};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Destinations closer than this to their critical temperature are not used.
pub const MIN_DEST_HEADROOM_C: f64 = 10.0;
/// Performance-driven moves must gain this multiple of their full cost.
pub const BENEFIT_MARGIN: f64 = 1.25;
/// Trend horizon for the predicted-critical trigger.
pub const PREDICTED_CRITICAL_S: f32 = 120.0;
/// Consecutive rebalancer evaluations a performance trigger must persist for.
pub const CONFIRMATIONS: u32 = 3;
/// Slowdown assumed for a throttling subsystem when the platform reports no factor
/// (GPU throttle reasons, temperature-only signals). Recorded as an assumption.
pub const ASSUMED_THROTTLE_FACTOR: f64 = 0.8;
/// Progress samples must span at least this long to estimate a rate.
pub const MIN_RATE_WINDOW_S: f64 = 10.0;
/// Memory must stay WARM this long before it counts as pressure.
pub const MEMORY_SUSTAIN: Duration = Duration::from_secs(30);
/// Another device must have measured at least this multiple of the observed speed.
pub const IMBALANCE_RATIO: f64 = 1.5;
/// Speed measurements of a device and class needed before they are trusted.
pub const MIN_SPEED_SAMPLES: u32 = 3;
/// Weight of a new speed sample in the running average.
pub const SPEED_EWMA_ALPHA: f64 = 0.3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    PredictedCritical,
    LowBattery,
    OwnerBusy,
    MemoryPressure,
    SustainedThrottling,
    Imbalance,
}

impl Trigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PredictedCritical => "predicted_critical",
            Self::LowBattery => "low_battery",
            Self::OwnerBusy => "owner_busy",
            Self::MemoryPressure => "memory_pressure",
            Self::SustainedThrottling => "sustained_throttling",
            Self::Imbalance => "imbalance",
        }
    }

    /// Safety triggers skip the per-job cooldown, the hourly budget, the confirmation count
    /// and the benefit requirement (staying means a forced stop). They never skip the
    /// destination checks.
    pub fn is_safety(self) -> bool {
        !matches!(self, Self::SustainedThrottling | Self::Imbalance)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Detected {
    pub trigger: Trigger,
    /// Subsystem that fired (`cpu`, `gpu0`, `power`).
    pub subsystem: String,
    pub detail: String,
    /// When the condition began (throttling: state entry), for rate windows.
    pub since: Option<DateTime<Utc>>,
}

/// What the source device reported in its latest heartbeat.
#[derive(Debug, Clone, Copy)]
pub struct SourceObservation<'a> {
    pub subsystems: &'a [SubsystemDigest],
    pub on_battery: bool,
    pub battery_pct: Option<u8>,
    pub allow_on_battery: bool,
    pub min_battery_pct: u8,
    /// Game mode / share-only-while-away reason the device reported, if any.
    pub owner_busy: Option<&'a str>,
}

/// Subsystems that matter to a job: the CPU always (every workload needs it), plus the GPU
/// it was granted.
fn relevant(d: &SubsystemDigest, gpu_index: Option<u32>) -> bool {
    d.subsystem == "cpu" || gpu_index.is_some_and(|i| d.subsystem == format!("gpu{i}"))
}

/// The most urgent trigger for a job running on the observed device, if any.
pub fn detect(
    obs: &SourceObservation<'_>,
    gpu_index: Option<u32>,
    now: DateTime<Utc>,
    sustain: Duration,
) -> Option<Detected> {
    let rel: Vec<&SubsystemDigest> = obs
        .subsystems
        .iter()
        .filter(|d| relevant(d, gpu_index))
        .collect();
    // Critical devices handle themselves (stop now); never start a transfer from one.
    if rel.iter().any(|d| d.state == HealthState::Critical) {
        return None;
    }
    if let Some(d) = rel
        .iter()
        .filter(|d| {
            d.seconds_to_critical
                .is_some_and(|s| s < PREDICTED_CRITICAL_S)
        })
        .min_by(|a, b| {
            let k = |d: &&&SubsystemDigest| d.seconds_to_critical.unwrap_or(f32::MAX);
            k(a).total_cmp(&k(b))
        })
    {
        return Some(Detected {
            trigger: Trigger::PredictedCritical,
            subsystem: d.subsystem.clone(),
            detail: format!(
                "{} trend reaches critical in ~{:.0} s ({} °C now)",
                d.subsystem,
                d.seconds_to_critical.unwrap_or(0.0),
                d.metric.map_or_else(|| "?".into(), |m| format!("{m:.0}"))
            ),
            since: None,
        });
    }
    if obs.on_battery {
        let below = obs.battery_pct.is_some_and(|p| p < obs.min_battery_pct);
        if !obs.allow_on_battery || below {
            return Some(Detected {
                trigger: Trigger::LowBattery,
                subsystem: "power".into(),
                detail: if obs.allow_on_battery {
                    format!(
                        "on battery at {}% (owner floor {}%)",
                        obs.battery_pct.unwrap_or(0),
                        obs.min_battery_pct
                    )
                } else {
                    "on battery; the owner does not allow work on battery".into()
                },
                since: None,
            });
        }
    }
    if let Some(why) = obs.owner_busy {
        return Some(Detected {
            trigger: Trigger::OwnerBusy,
            subsystem: "owner".into(),
            detail: why.into(),
            since: None,
        });
    }
    if let Some(m) = obs.subsystems.iter().find(|d| {
        d.subsystem == "memory"
            && matches!(d.state, HealthState::Warm | HealthState::Throttling)
            && (now - d.since).num_milliseconds() as f64 / 1000.0 >= MEMORY_SUSTAIN.as_secs_f64()
    }) {
        return Some(Detected {
            trigger: Trigger::MemoryPressure,
            subsystem: "memory".into(),
            detail: format!(
                "memory {} for {:.0} s{}",
                m.state.as_str(),
                (now - m.since).num_milliseconds() as f64 / 1000.0,
                m.metric
                    .map_or_else(String::new, |u| format!(" ({u:.0}% used)"))
            ),
            since: Some(m.since),
        });
    }
    let sustain_s = sustain.as_secs_f64();
    rel.iter()
        .filter(|d| d.state == HealthState::Throttling)
        .map(|d| (d, (now - d.since).num_milliseconds() as f64 / 1000.0))
        .filter(|(_, held)| *held >= sustain_s)
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(d, held)| Detected {
            trigger: Trigger::SustainedThrottling,
            subsystem: d.subsystem.clone(),
            detail: format!("{} THROTTLING for {held:.0} s", d.subsystem),
            since: Some(d.since),
        })
}

/// A progress report observed by the control plane (`at_s` on a monotonic clock).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProgressPoint {
    pub at_s: f64,
    pub fraction: f64,
}

/// Seconds of work left at the rate observed since `from_s` (e.g. since throttling began),
/// or `None` if the samples are too few, too close together, or show no progress.
pub fn remaining_from_rate(samples: &[ProgressPoint], from_s: f64) -> Option<f64> {
    let window: Vec<&ProgressPoint> = samples.iter().filter(|p| p.at_s >= from_s).collect();
    let (first, last) = (window.first()?, window.last()?);
    let dt = last.at_s - first.at_s;
    let df = last.fraction - first.fraction;
    if dt < MIN_RATE_WINDOW_S || df <= 0.0 {
        return None;
    }
    Some((1.0 - last.fraction).max(0.0) / (df / dt))
}

/// Speed index observed over the samples from `from_s` on: progress rate × the submitter's
/// reference runtime (1.0 = as fast as the reference). `None` without enough data.
pub fn observed_speed(samples: &[ProgressPoint], from_s: f64, reference_s: f64) -> Option<f64> {
    let window: Vec<&ProgressPoint> = samples.iter().filter(|p| p.at_s >= from_s).collect();
    let (first, last) = (window.first()?, window.last()?);
    let dt = last.at_s - first.at_s;
    let df = last.fraction - first.fraction;
    if dt < MIN_RATE_WINDOW_S || df <= 0.0 || reference_s <= 0.0 {
        return None;
    }
    Some((df / dt * reference_s).clamp(0.01, 100.0))
}

/// Fold a speed sample into a running average.
pub fn ewma(previous: Option<f64>, sample: f64) -> f64 {
    match previous {
        Some(p) => p + SPEED_EWMA_ALPHA * (sample - p),
        None => sample,
    }
}

/// The job runs much slower here than on a device that measured this workload class.
/// `best`: (device name, measured speed) of the fastest other device.
pub fn detect_imbalance(observed: f64, best: Option<(&str, f64)>) -> Option<Detected> {
    let (name, speed) = best?;
    if speed < IMBALANCE_RATIO * observed {
        return None;
    }
    Some(Detected {
        trigger: Trigger::Imbalance,
        subsystem: "cpu".into(),
        detail: format!(
            "runs at {observed:.2}× reference here; {name} measured {speed:.2}× for this workload class"
        ),
        since: None,
    })
}

/// Inputs to the benefit model. `None` means unknown, and an unknown is never read as
/// favourable: unknown remaining work blocks performance moves.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CostInputs {
    pub checkpoint_s: f64,
    pub transfer_s: f64,
    pub restore_s: f64,
    pub remaining_work_s_at_source: Option<f64>,
    pub remaining_work_s_at_dest: Option<f64>,
    /// `None` = the destination exposes no temperature for the relevant subsystems.
    pub dest_thermal_headroom_c: Option<f64>,
    pub safety: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CostDecision {
    pub migrate: bool,
    pub cost_s: f64,
    pub gain_s: Option<f64>,
    pub reason: String,
}

/// migrate ⇔ dest headroom ≥ 10 °C (when known) ∧ (safety ∨ gain > 1.25 × cost).
pub fn evaluate(c: &CostInputs) -> CostDecision {
    let cost_s = c.checkpoint_s + c.transfer_s + c.restore_s;
    let gain_s = match (c.remaining_work_s_at_source, c.remaining_work_s_at_dest) {
        (Some(src), Some(dst)) => Some(src - dst),
        _ => None,
    };
    let (migrate, reason) = match (c.dest_thermal_headroom_c, gain_s) {
        (Some(h), _) if h < MIN_DEST_HEADROOM_C => (
            false,
            format!("destination thermal headroom {h:.0} °C < {MIN_DEST_HEADROOM_C:.0} °C"),
        ),
        _ if c.safety => (
            true,
            format!("safety trigger: staying risks a forced stop; estimated cost {cost_s:.1} s"),
        ),
        (_, None) => (
            false,
            "remaining work unknown (no progress reports or runtime estimate)".into(),
        ),
        (_, Some(g)) if g > BENEFIT_MARGIN * cost_s => (
            true,
            format!("gain {g:.1} s > {BENEFIT_MARGIN} × cost {cost_s:.1} s"),
        ),
        (_, Some(g)) => (
            false,
            format!(
                "gain {g:.1} s does not justify cost {cost_s:.1} s (needs > {BENEFIT_MARGIN}×)"
            ),
        ),
    };
    CostDecision {
        migrate,
        cost_s,
        gain_s,
        reason,
    }
}

/// Anti-thrashing state for one candidate move.
#[derive(Debug, Clone, Copy, Default)]
pub struct Guards {
    /// Seconds left in the per-job cooldown (`None` = not cooling down).
    pub cooldown_left_s: Option<f64>,
    /// Source or destination is already part of an active migration.
    pub device_busy: bool,
    /// Automatic migrations still allowed in the current hour.
    pub hourly_budget_left: u32,
    /// Consecutive evaluations that saw this trigger (including this one).
    pub confirmations: u32,
}

/// `Ok` if the move may proceed, otherwise the reason to hold.
pub fn admissible(trigger: Trigger, g: &Guards) -> Result<(), String> {
    if g.device_busy {
        return Err("source or destination already has an active migration".into());
    }
    if trigger == Trigger::OwnerBusy && g.confirmations < CONFIRMATIONS {
        return Err(format!(
            "waiting for confirmation ({}/{CONFIRMATIONS} evaluations)",
            g.confirmations
        ));
    }
    if trigger.is_safety() {
        return Ok(());
    }
    if let Some(left) = g.cooldown_left_s {
        return Err(format!("per-job cooldown: {left:.0} s left"));
    }
    if g.confirmations < CONFIRMATIONS {
        return Err(format!(
            "waiting for confirmation ({}/{CONFIRMATIONS} evaluations)",
            g.confirmations
        ));
    }
    if g.hourly_budget_left == 0 {
        return Err("hourly automatic-migration budget used up".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest(sub: &str, state: HealthState, age_s: i64) -> SubsystemDigest {
        SubsystemDigest {
            subsystem: sub.into(),
            state,
            since: Utc::now() - chrono::Duration::seconds(age_s),
            metric: Some(80.0),
            critical_c: Some(95.0),
            seconds_to_critical: None,
            reason: None,
        }
    }

    fn obs(subs: &[SubsystemDigest]) -> SourceObservation<'_> {
        SourceObservation {
            subsystems: subs,
            on_battery: false,
            battery_pct: None,
            allow_on_battery: true,
            min_battery_pct: 20,
            owner_busy: None,
        }
    }

    #[test]
    fn owner_busy_moves_work_after_confirmation_without_a_benefit_test() {
        let now = Utc::now();
        let subs = [digest("cpu", HealthState::Healthy, 600)];
        let mut o = obs(&subs);
        assert!(detect(&o, None, now, SUSTAIN).is_none());
        o.owner_busy = Some(nc_core::policy::OWNER_FULLSCREEN);
        let d = detect(&o, None, now, SUSTAIN).unwrap();
        assert_eq!(d.trigger, Trigger::OwnerBusy);
        assert!(
            d.trigger.is_safety(),
            "the owner's use outranks the benefit model"
        );

        let mut g = Guards {
            cooldown_left_s: Some(100.0),
            device_busy: false,
            hourly_budget_left: 0,
            confirmations: 1,
        };
        assert!(
            admissible(Trigger::OwnerBusy, &g)
                .unwrap_err()
                .starts_with("waiting for confirmation")
        );
        g.confirmations = CONFIRMATIONS;
        assert_eq!(
            admissible(Trigger::OwnerBusy, &g),
            Ok(()),
            "cooldown and budget do not apply"
        );
    }

    const SUSTAIN: Duration = Duration::from_secs(60);

    #[test]
    fn memory_pressure_is_a_sustained_safety_trigger() {
        let now = Utc::now();
        let mut m = digest("memory", HealthState::Warm, 10);
        m.metric = Some(93.0);
        assert_eq!(
            detect(&obs(std::slice::from_ref(&m)), None, now, SUSTAIN),
            None
        );
        m.since = now - chrono::Duration::seconds(45);
        let d = detect(&obs(std::slice::from_ref(&m)), None, now, SUSTAIN).unwrap();
        assert_eq!(d.trigger, Trigger::MemoryPressure);
        assert!(d.trigger.is_safety());
        assert!(d.detail.contains("93% used"), "{}", d.detail);
    }

    #[test]
    fn speed_is_rate_times_reference_and_imbalance_needs_a_clear_gap() {
        let pts = [
            ProgressPoint {
                at_s: 0.0,
                fraction: 0.10,
            },
            ProgressPoint {
                at_s: 20.0,
                fraction: 0.20,
            },
        ];
        // 0.1 of the job in 20 s with a 100 s reference: half the reference speed.
        let s = observed_speed(&pts, 0.0, 100.0).unwrap();
        assert!((s - 0.5).abs() < 1e-9);
        assert_eq!(observed_speed(&pts[..1], 0.0, 100.0), None);
        assert_eq!(ewma(None, 0.5), 0.5);
        assert!((ewma(Some(1.0), 0.0) - 0.7).abs() < 1e-9);
        assert!(detect_imbalance(0.5, Some(("b", 0.7))).is_none());
        let d = detect_imbalance(0.5, Some(("b", 0.9))).unwrap();
        assert_eq!(d.trigger, Trigger::Imbalance);
        assert!(!d.trigger.is_safety());
        assert!(detect_imbalance(0.5, None).is_none());
    }

    #[test]
    fn throttling_must_be_sustained() {
        let now = Utc::now();
        let short = [digest("cpu", HealthState::Throttling, 30)];
        assert_eq!(detect(&obs(&short), None, now, SUSTAIN), None);
        let long = [digest("cpu", HealthState::Throttling, 75)];
        let d = detect(&obs(&long), None, now, SUSTAIN).unwrap();
        assert_eq!(d.trigger, Trigger::SustainedThrottling);
        assert!(!d.trigger.is_safety());
    }

    #[test]
    fn only_relevant_subsystems_count() {
        let now = Utc::now();
        let gpu_hot = [
            digest("cpu", HealthState::Healthy, 600),
            digest("gpu1", HealthState::Throttling, 600),
        ];
        // A CPU job, or a job on GPU 0, is not affected by GPU 1 throttling.
        assert_eq!(detect(&obs(&gpu_hot), None, now, SUSTAIN), None);
        assert_eq!(detect(&obs(&gpu_hot), Some(0), now, SUSTAIN), None);
        assert!(detect(&obs(&gpu_hot), Some(1), now, SUSTAIN).is_some());
    }

    #[test]
    fn prediction_beats_throttling_and_critical_never_migrates() {
        let now = Utc::now();
        let mut d = digest("cpu", HealthState::Throttling, 600);
        d.seconds_to_critical = Some(45.0);
        let got = detect(&obs(std::slice::from_ref(&d)), None, now, SUSTAIN).unwrap();
        assert_eq!(got.trigger, Trigger::PredictedCritical);
        assert!(got.trigger.is_safety());
        d.state = HealthState::Critical;
        assert_eq!(detect(&obs(&[d]), None, now, SUSTAIN), None);
    }

    #[test]
    fn battery_floor() {
        let subs = [digest("cpu", HealthState::Healthy, 600)];
        let mut o = obs(&subs);
        o.on_battery = true;
        o.battery_pct = Some(35);
        assert_eq!(detect(&o, None, Utc::now(), SUSTAIN), None);
        o.battery_pct = Some(15);
        assert_eq!(
            detect(&o, None, Utc::now(), SUSTAIN).unwrap().trigger,
            Trigger::LowBattery
        );
        o.battery_pct = Some(90);
        o.allow_on_battery = false;
        assert_eq!(
            detect(&o, None, Utc::now(), SUSTAIN).unwrap().trigger,
            Trigger::LowBattery
        );
    }

    #[test]
    fn rate_estimate() {
        let pts = [
            ProgressPoint {
                at_s: 0.0,
                fraction: 0.10,
            },
            ProgressPoint {
                at_s: 20.0,
                fraction: 0.30,
            },
            ProgressPoint {
                at_s: 40.0,
                fraction: 0.50,
            },
        ];
        // 1% per second → 50 s left.
        let r = remaining_from_rate(&pts, 0.0).unwrap();
        assert!((r - 50.0).abs() < 1e-9);
        // Window starts after the first sample: same rate.
        assert!((remaining_from_rate(&pts, 10.0).unwrap() - 50.0).abs() < 1e-9);
        // Too short a window, or no progress: unknown.
        assert_eq!(remaining_from_rate(&pts, 30.0), None);
        let stalled = [
            ProgressPoint {
                at_s: 0.0,
                fraction: 0.4,
            },
            ProgressPoint {
                at_s: 30.0,
                fraction: 0.4,
            },
        ];
        assert_eq!(remaining_from_rate(&stalled, 0.0), None);
    }

    #[test]
    fn cost_model() {
        let c = CostInputs {
            checkpoint_s: 5.0,
            transfer_s: 20.0,
            restore_s: 5.0,
            remaining_work_s_at_source: Some(600.0),
            remaining_work_s_at_dest: Some(300.0),
            dest_thermal_headroom_c: Some(25.0),
            safety: false,
        };
        assert!(evaluate(&c).migrate);
        let small_gain = CostInputs {
            remaining_work_s_at_source: Some(330.0),
            ..c
        };
        assert!(!evaluate(&small_gain).migrate);
        // Safety moves do not need a gain, but never go to a hot destination.
        assert!(
            evaluate(&CostInputs {
                safety: true,
                ..small_gain
            })
            .migrate
        );
        let hot = CostInputs {
            dest_thermal_headroom_c: Some(5.0),
            safety: true,
            ..c
        };
        assert!(!evaluate(&hot).migrate);
        // Unknown work never justifies a performance move; unknown headroom does not block.
        let unknown = CostInputs {
            remaining_work_s_at_source: None,
            ..c
        };
        assert!(!evaluate(&unknown).migrate);
        let no_sensor = CostInputs {
            dest_thermal_headroom_c: None,
            ..c
        };
        assert!(evaluate(&no_sensor).migrate);
    }

    #[test]
    fn guards() {
        let ok = Guards {
            cooldown_left_s: None,
            device_busy: false,
            hourly_budget_left: 1,
            confirmations: CONFIRMATIONS,
        };
        assert!(admissible(Trigger::SustainedThrottling, &ok).is_ok());
        let cooling = Guards {
            cooldown_left_s: Some(300.0),
            ..ok
        };
        assert!(admissible(Trigger::SustainedThrottling, &cooling).is_err());
        assert!(admissible(Trigger::PredictedCritical, &cooling).is_ok());
        let unconfirmed = Guards {
            confirmations: 1,
            ..ok
        };
        assert!(admissible(Trigger::SustainedThrottling, &unconfirmed).is_err());
        let busy = Guards {
            device_busy: true,
            ..ok
        };
        assert!(admissible(Trigger::PredictedCritical, &busy).is_err());
        let spent = Guards {
            hourly_budget_left: 0,
            ..ok
        };
        assert!(admissible(Trigger::SustainedThrottling, &spent).is_err());
        assert!(admissible(Trigger::LowBattery, &spent).is_ok());
    }
}
