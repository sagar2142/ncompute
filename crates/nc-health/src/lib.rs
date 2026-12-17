//! Hardware Health Engine (`docs/architecture/04-telemetry-and-health.md`).
//!
//! Pure and deterministic: feed it `TelemetrySample`s (real or replayed) and the owner's
//! policy; it returns a `HealthReport` with per-subsystem states, an admission policy, and
//! recommended actions. It never touches hardware. It only restricts what Ncompute runs.

pub mod thresholds;

use chrono::{DateTime, Utc};
use nc_core::hardware::{GpuInfo, GpuSample, HardwareInventory, TelemetrySample};
use nc_core::health::{
    AdmissionPolicy, Confidence, HealthAction, HealthReport, HealthState, Severity, Subsystem,
    SubsystemHealth, Urgency,
};
use nc_core::policy::SharingPolicy;
use std::collections::{BTreeMap, VecDeque};
use thresholds::{Thresholds, cpu_thresholds, gpu_thresholds};

use HealthState::{Critical, Healthy, Throttling, Unavailable, Warm};

#[derive(Debug, Clone)]
pub struct HealthConfig {
    /// Consecutive samples above the current level needed to escalate (not CRITICAL).
    pub k_up: u32,
    /// Consecutive samples below the current level (with margin) needed to de-escalate.
    pub k_down: u32,
    /// Hysteresis margin applied when evaluating de-escalation, °C.
    pub margin_c: f32,
    /// A GPU this far below its warm threshold is cool: the driver's protective flags then
    /// count only if the card is really held back.
    pub cool_gpu_margin_c: f32,
    /// Minimum time in a state before de-escalating.
    pub min_dwell_s: i64,
    /// Samples with missing required data before a subsystem becomes UNAVAILABLE.
    pub stale_after_samples: u32,
    /// Window for trend estimation.
    pub trend_window: usize,
    /// Minimum samples before a trend is reported.
    pub trend_min_samples: usize,
    /// Memory used fraction thresholds.
    pub memory_warm: f32,
    pub memory_critical: f32,
    /// Windows `% Performance Limit` below this (on AC, sustained) means throttling.
    pub perf_limit_throttle_pct: f32,
    /// Seconds-to-critical below which migration becomes urgent.
    pub urgent_seconds_to_critical: f32,
}

impl Default for HealthConfig {
    fn default() -> Self {
        Self {
            k_up: 3,
            k_down: 10,
            margin_c: 3.0,
            cool_gpu_margin_c: 10.0,
            min_dwell_s: 30,
            stale_after_samples: 3,
            trend_window: 60,
            trend_min_samples: 10,
            memory_warm: 0.90,
            memory_critical: 0.97,
            perf_limit_throttle_pct: 85.0,
            urgent_seconds_to_critical: 120.0,
        }
    }
}

/// Pre-hysteresis evaluation of one subsystem for one sample.
#[derive(Debug, Clone)]
struct Evaluation {
    subsystem: Subsystem,
    /// `None` = required data missing in this sample.
    raw: Option<HealthState>,
    /// Level with the hysteresis margin applied (≥ raw). Used to decide de-escalation.
    shifted: Option<HealthState>,
    /// Skip the stale counter and go UNAVAILABLE now (e.g. GPU lost).
    immediate_unavailable: bool,
    confidence: Confidence,
    reasons: Vec<String>,
    metric: Option<f32>,
    thresholds: Option<Thresholds>,
}

#[derive(Debug, Clone)]
struct Tracker {
    state: HealthState,
    since: DateTime<Utc>,
    up_run: u32,
    up_min: HealthState,
    down_run: u32,
    down_max: HealthState,
    missing_run: u32,
    trend: VecDeque<(f64, f32)>,
    urgent_announced: bool,
    last: Option<Evaluation>,
}

impl Tracker {
    fn new(at: DateTime<Utc>) -> Self {
        Self {
            // Start HEALTHY with no history; escalation still needs k_up samples, except
            // CRITICAL which is immediate. Confidence carries the uncertainty.
            state: Healthy,
            since: at,
            up_run: 0,
            up_min: Healthy,
            down_run: 0,
            down_max: Healthy,
            missing_run: 0,
            trend: VecDeque::new(),
            urgent_announced: false,
            last: None,
        }
    }

    /// Apply hysteresis. Returns `Some((from, to))` on a state change.
    fn step(
        &mut self,
        cfg: &HealthConfig,
        ev: &Evaluation,
        at: DateTime<Utc>,
    ) -> Option<(HealthState, HealthState)> {
        let from = self.state;
        let Some(raw) = ev.raw else {
            self.up_run = 0;
            self.down_run = 0;
            self.missing_run += 1;
            // Never downgrade CRITICAL just because the sensor went quiet.
            if (ev.immediate_unavailable || self.missing_run >= cfg.stale_after_samples)
                && self.state < Unavailable
            {
                return self.set(Unavailable, at, from);
            }
            return None;
        };
        self.missing_run = 0;
        let shifted = ev.shifted.unwrap_or(raw).max(raw);

        if raw == Critical && self.state != Critical {
            return self.set(Critical, at, from);
        }
        if raw > self.state {
            self.down_run = 0;
            self.up_min = if self.up_run == 0 {
                raw
            } else {
                self.up_min.min(raw)
            };
            self.up_run += 1;
            if self.up_run >= cfg.k_up {
                let to = self.up_min;
                return self.set(to, at, from);
            }
            return None;
        }
        if shifted < self.state {
            self.up_run = 0;
            self.down_max = if self.down_run == 0 {
                shifted
            } else {
                self.down_max.max(shifted)
            };
            self.down_run += 1;
            let dwell = (at - self.since).num_seconds();
            if self.down_run >= cfg.k_down && dwell >= cfg.min_dwell_s {
                let to = self.down_max;
                return self.set(to, at, from);
            }
            return None;
        }
        self.up_run = 0;
        self.down_run = 0;
        None
    }

    fn set(
        &mut self,
        to: HealthState,
        at: DateTime<Utc>,
        from: HealthState,
    ) -> Option<(HealthState, HealthState)> {
        self.up_run = 0;
        self.down_run = 0;
        if to == from {
            return None;
        }
        self.state = to;
        self.since = at;
        self.urgent_announced = false;
        Some((from, to))
    }

    fn push_trend(&mut self, cfg: &HealthConfig, at: DateTime<Utc>, value: f32) {
        let t = at.timestamp_millis() as f64 / 1000.0;
        self.trend.push_back((t, value));
        while self.trend.len() > cfg.trend_window {
            self.trend.pop_front();
        }
    }

    /// Least-squares slope (°C/s) over the window → seconds until `critical`.
    fn seconds_to(&self, cfg: &HealthConfig, critical: f32) -> Option<f32> {
        if self.trend.len() < cfg.trend_min_samples {
            return None;
        }
        let n = self.trend.len() as f64;
        let t0 = self.trend.front()?.0;
        let (mut sx, mut sy, mut sxx, mut sxy) = (0.0, 0.0, 0.0, 0.0);
        for &(t, y) in &self.trend {
            let x = t - t0;
            let y = f64::from(y);
            sx += x;
            sy += y;
            sxx += x * x;
            sxy += x * y;
        }
        let denom = n * sxx - sx * sx;
        if denom.abs() < f64::EPSILON {
            return None;
        }
        let slope = (n * sxy - sx * sy) / denom;
        let current = f64::from(self.trend.back()?.1);
        if slope <= 0.01 || current >= f64::from(critical) {
            return None;
        }
        Some(((f64::from(critical) - current) / slope) as f32)
    }
}

/// The Hardware Health Engine.
#[derive(Debug)]
pub struct HealthEngine {
    cfg: HealthConfig,
    gpus: Vec<GpuInfo>,
    trackers: BTreeMap<String, Tracker>,
    last_throttle_events: Option<u64>,
    sleep: BTreeMap<String, SleepWatch>,
}

/// Tells a temperature that a sleeping card's driver only repeats from a measured one.
///
/// Seen on an RTX 4060 Laptop GPU: without work the utilization reading disappears and the
/// temperature stays at exactly the last value (69 °C for six minutes; 63 °C on waking). Taken
/// as a measurement, a card that fell asleep hot would stay blocked until something woke it.
#[derive(Debug)]
struct SleepWatch {
    /// The card gave utilization readings before, so a missing one means something.
    reports_use: bool,
    temperature_c: Option<f32>,
    since: DateTime<Utc>,
}

/// How long the temperature must stand still without a utilization reading.
const ASLEEP_AFTER_S: i64 = 60;

impl SleepWatch {
    fn asleep(&mut self, g: &GpuSample, at: DateTime<Utc>) -> bool {
        let drawing =
            matches!((g.power_w, g.power_limit_w), (Some(w), Some(max)) if w >= max * 0.25);
        if g.utilization_pct.is_some() || drawing || g.temperature_c != self.temperature_c {
            self.reports_use |= g.utilization_pct.is_some();
            self.temperature_c = g.temperature_c;
            self.since = at;
            return false;
        }
        self.reports_use && (at - self.since).num_seconds() >= ASLEEP_AFTER_S
    }
}

impl HealthEngine {
    pub fn new(cfg: HealthConfig, inventory: &HardwareInventory) -> Self {
        Self {
            cfg,
            gpus: inventory.gpus.clone(),
            trackers: BTreeMap::new(),
            last_throttle_events: None,
            sleep: BTreeMap::new(),
        }
    }

    pub fn config(&self) -> &HealthConfig {
        &self.cfg
    }

    /// Process one sample. Call once per telemetry tick.
    pub fn observe(&mut self, s: &TelemetrySample, policy: &SharingPolicy) -> HealthReport {
        let mut evals = Vec::with_capacity(4 + s.gpus.len());
        evals.push(self.eval_cpu(s, policy));
        for gpu in &self.gpus {
            let mut ev = self.eval_gpu(gpu, s, policy);
            if let Some(g) = s.gpus.iter().find(|g| g.uuid == gpu.uuid)
                && self
                    .sleep
                    .entry(g.uuid.clone())
                    .or_insert_with(|| SleepWatch {
                        reports_use: false,
                        temperature_c: None,
                        since: s.at,
                    })
                    .asleep(g, s.at)
                && let Some(t) = g.temperature_c
                && ev.raw.is_some_and(|level| level > Healthy)
            {
                (ev.raw, ev.shifted, ev.metric) = (Some(Healthy), Some(Healthy), None);
                ev.reasons = vec![format!(
                    "the card is asleep; its driver repeats the last temperature ({t:.0} °C)"
                )];
            }
            evals.push(ev);
        }
        evals.push(self.eval_memory(s));
        evals.push(eval_power(s, policy));
        evals.push(eval_agent(s));

        let mut subsystems = Vec::with_capacity(evals.len());
        let mut actions = Vec::new();
        for ev in evals {
            let key = ev.subsystem.to_string();
            let cfg = &self.cfg;
            let tracker = self
                .trackers
                .entry(key)
                .or_insert_with(|| Tracker::new(s.at));
            if let (Some(m), Some(_)) = (ev.metric, ev.thresholds) {
                tracker.push_trend(cfg, s.at, m);
            }
            let change = tracker.step(cfg, &ev, s.at);
            let stc = ev
                .thresholds
                .and_then(|t| tracker.seconds_to(cfg, t.critical));
            if let Some((from, to)) = change {
                actions.extend(transition_actions(&ev.subsystem, from, to, &ev.reasons));
            }
            if let Some(secs) = stc
                && secs < cfg.urgent_seconds_to_critical
                && matches!(tracker.state, Warm | Throttling)
                && !tracker.urgent_announced
            {
                tracker.urgent_announced = true;
                actions.push(HealthAction::EvaluateMigration {
                    subsystem: ev.subsystem.clone(),
                    urgency: Urgency::Soon,
                });
                actions.push(HealthAction::Notify {
                    severity: Severity::Warning,
                    message: format!(
                        "{}: temperature trend reaches critical in ~{:.0} s",
                        ev.subsystem, secs
                    ),
                });
            }
            subsystems.push(SubsystemHealth {
                subsystem: ev.subsystem.clone(),
                state: tracker.state,
                confidence: ev.confidence,
                raw_state: ev.raw.unwrap_or(Unavailable),
                since: tracker.since,
                reasons: ev.reasons.clone(),
                metric: ev.metric,
                limits: ev.thresholds.map(|t| t.view()),
                seconds_to_critical: stc,
            });
            tracker.last = Some(ev);
        }

        let overall = subsystems
            .iter()
            .map(|x| x.state)
            .max()
            .unwrap_or(Unavailable);
        let overall_confidence = subsystems
            .iter()
            .filter(|x| !matches!(x.subsystem, Subsystem::Agent | Subsystem::Memory))
            .map(|x| x.confidence)
            .min()
            .unwrap_or(Confidence::None);
        let admission = admission(&subsystems);
        HealthReport {
            at: s.at,
            overall,
            overall_confidence,
            subsystems,
            admission,
            actions,
        }
    }

    fn eval_cpu(&mut self, s: &TelemetrySample, policy: &SharingPolicy) -> Evaluation {
        let mut reasons = Vec::new();
        let mut level = Healthy;
        let mut shifted = Healthy;
        let mut have_thermal_signal = false;
        let th = cpu_thresholds(s.cpu.temperature_crit_c, policy.thermal.max_cpu_temp_c);
        let mut metric = None;
        let mut thresholds = None;

        if let Some(t) = s.cpu.temperature_c {
            have_thermal_signal = true;
            metric = Some(t);
            thresholds = Some(th);
            level = level.max(th.level(t));
            shifted = shifted.max(th.level(t + self.cfg.margin_c));
            if level > Healthy {
                reasons.push(format!(
                    "temperature {t:.0} °C ({}) vs. warm {:.0} / throttling {:.0} / critical {:.0}",
                    s.cpu.temperature_source.as_deref().unwrap_or("sensor"),
                    th.warm,
                    th.throttling,
                    th.critical
                ));
            }
        }
        for z in &s.thermal_zones {
            if let Some(p) = z.passive_limit_pct {
                have_thermal_signal = true;
                if p < 100.0 {
                    level = level.max(Throttling);
                    shifted = shifted.max(Throttling);
                    reasons.push(format!(
                        "firmware passive cooling on {} ({p:.0}% limit)",
                        z.name
                    ));
                }
            }
        }
        let on_ac = s.power.on_ac.unwrap_or(true);
        if let Some(limit) = s.cpu.performance_limit_pct {
            have_thermal_signal = true;
            if limit < self.cfg.perf_limit_throttle_pct && on_ac {
                level = level.max(Throttling);
                shifted = shifted.max(Throttling);
                reasons.push(format!(
                    "OS performance limit {limit:.0}% while on AC power"
                ));
            }
        }
        if let Some(events) = s.cpu.throttle_events {
            have_thermal_signal = true;
            if let Some(prev) = self.last_throttle_events
                && events > prev
            {
                level = level.max(Throttling);
                shifted = shifted.max(Throttling);
                reasons.push(format!(
                    "{} thermal throttle events since last sample",
                    events - prev
                ));
            }
            self.last_throttle_events = Some(events);
        }

        let confidence = match (s.cpu.temperature_c.is_some(), have_thermal_signal) {
            (true, _) if th.is_hardware_based() => Confidence::High,
            (true, _) => Confidence::Medium,
            (false, true) => Confidence::Medium,
            (false, false) => {
                reasons.push("no CPU thermal sensors exposed by this platform".into());
                Confidence::None
            }
        };
        Evaluation {
            subsystem: Subsystem::Cpu,
            raw: Some(level),
            shifted: Some(shifted),
            immediate_unavailable: false,
            confidence,
            reasons,
            metric,
            thresholds,
        }
    }

    fn eval_gpu(&self, info: &GpuInfo, s: &TelemetrySample, policy: &SharingPolicy) -> Evaluation {
        let subsystem = Subsystem::Gpu {
            index: info.index,
            uuid: info.uuid.clone(),
        };
        let share = policy.gpus.iter().find(|g| g.uuid == info.uuid);
        let th = gpu_thresholds(&info.thermal_limits, policy.thermal.max_gpu_temp_c);
        let Some(g) = s.gpus.iter().find(|g| g.uuid == info.uuid) else {
            return Evaluation {
                subsystem,
                raw: None,
                shifted: None,
                immediate_unavailable: false,
                confidence: Confidence::None,
                reasons: vec!["no sample for this GPU".into()],
                metric: None,
                thresholds: Some(th),
            };
        };
        if let Some(err) = &g.error {
            return Evaluation {
                subsystem,
                raw: None,
                shifted: None,
                immediate_unavailable: true,
                confidence: Confidence::None,
                reasons: vec![format!("GPU not responding: {err}")],
                metric: None,
                thresholds: Some(th),
            };
        }
        let Some(t) = g.temperature_c else {
            return Evaluation {
                subsystem,
                raw: None,
                shifted: None,
                immediate_unavailable: false,
                confidence: Confidence::None,
                reasons: vec!["GPU temperature not reported".into()],
                metric: None,
                thresholds: Some(th),
            };
        };
        let mut reasons = Vec::new();
        let mut level = th.level(t);
        let mut shifted = th.level(t + self.cfg.margin_c);
        if level > Healthy {
            reasons.push(format!(
                "temperature {t:.0} °C vs. warm {:.0} / throttling {:.0} / critical {:.0}",
                th.warm, th.throttling, th.critical
            ));
        }
        let protective: Vec<_> = g
            .throttle_reasons
            .iter()
            .filter(|r| r.is_protective())
            .collect();
        if !protective.is_empty() {
            if !held_back(info, g, t >= th.warm - self.cfg.cool_gpu_margin_c) {
                reasons.push(format!(
                    "the driver reports {protective:?}, but the card is not held back"
                ));
            } else {
                level = level.max(Throttling);
                shifted = shifted.max(Throttling);
                reasons.push(format!("the driver slows the card down: {protective:?}"));
            }
        }
        if let (Some(p), Some(cap)) = (g.power_w, share.and_then(|x| x.max_power_w))
            && p > cap
        {
            level = level.max(Warm);
            shifted = shifted.max(Warm);
            reasons.push(format!("power {p:.0} W above owner cap {cap:.0} W"));
        }
        let confidence = if th.is_hardware_based() {
            Confidence::High
        } else {
            Confidence::Low
        };
        Evaluation {
            subsystem,
            raw: Some(level),
            shifted: Some(shifted),
            immediate_unavailable: false,
            confidence,
            reasons,
            metric: Some(t),
            thresholds: Some(th),
        }
    }

    fn eval_memory(&self, s: &TelemetrySample) -> Evaluation {
        let used = s.memory.used_fraction();
        let level_at = |u: f32| {
            if u >= self.cfg.memory_critical {
                Critical
            } else if u >= self.cfg.memory_warm {
                Warm
            } else {
                Healthy
            }
        };
        let level = level_at(used);
        let mut reasons = Vec::new();
        if level > Healthy {
            reasons.push(format!("memory {:.1}% used", used * 100.0));
        }
        Evaluation {
            subsystem: Subsystem::Memory,
            raw: if s.memory.total_bytes == 0 {
                None
            } else {
                Some(level)
            },
            // 2-point margin for de-escalation.
            shifted: Some(level_at(used + 0.02)),
            immediate_unavailable: false,
            confidence: Confidence::High,
            reasons,
            metric: Some(used * 100.0),
            thresholds: None,
        }
    }
}

/// Whether a protective clock-event reason means anything for work.
///
/// Laptop drivers raise these flags on a card that has nothing to slow down: an RTX 4060 Laptop
/// GPU reported `SwThermalSlowdown` without a break whenever it was idle, at 31 °C and also at
/// 62 °C right after a job, with no utilization reading. So a flag counts only while the card is
/// known to be working, and then if it is `warm` or its clock is cut to half of its maximum or
/// less (what the hardware slowdown does). The temperature itself is judged in any case.
fn held_back(info: &GpuInfo, g: &GpuSample, warm: bool) -> bool {
    let busy = match (g.utilization_pct, g.power_w, g.power_limit_w) {
        (Some(u), _, _) => u >= 10,
        (None, Some(w), Some(max)) => w >= max * 0.25,
        _ => false,
    };
    let full_clock = match (g.graphics_clock_mhz, info.max_graphics_clock_mhz) {
        (Some(now), Some(max)) => now * 2 > max,
        _ => false,
    };
    busy && (warm || !full_clock)
}

fn eval_power(s: &TelemetrySample, policy: &SharingPolicy) -> Evaluation {
    let p = &s.power;
    let mut reasons = Vec::new();
    let (level, confidence) = if !p.battery_present {
        (Healthy, Confidence::High)
    } else {
        match (p.on_ac, p.battery_pct) {
            (Some(true), _) => (Healthy, Confidence::High),
            (Some(false), pct) => {
                let pct_v = pct.unwrap_or(0);
                if !policy.power.allow_on_battery {
                    reasons.push("on battery, and shares only while plugged in".into());
                    if pct_v < policy.power.min_battery_pct {
                        (Critical, Confidence::High)
                    } else {
                        (Throttling, Confidence::High)
                    }
                } else if pct_v < policy.power.min_battery_pct {
                    reasons.push(format!(
                        "battery {pct_v}% below owner minimum {}%",
                        policy.power.min_battery_pct
                    ));
                    (Critical, Confidence::High)
                } else {
                    reasons.push(format!("on battery ({pct_v}%)"));
                    (Warm, Confidence::High)
                }
            }
            (None, _) => {
                reasons.push("AC state unknown".into());
                (Warm, Confidence::Low)
            }
        }
    };
    let level = if p.battery_saver == Some(true) && level < Warm {
        reasons.push("battery saver active".into());
        Warm
    } else {
        level
    };
    Evaluation {
        subsystem: Subsystem::Power,
        raw: Some(level),
        shifted: Some(level),
        immediate_unavailable: false,
        confidence,
        reasons,
        metric: p.battery_pct.map(f32::from),
        thresholds: None,
    }
}

fn eval_agent(s: &TelemetrySample) -> Evaluation {
    let interval = s.interval_ms.max(1) as f32;
    let lag = s.sampler_lag_ms;
    let level = if lag > 5.0 * interval {
        Throttling
    } else if lag > interval {
        Warm
    } else {
        Healthy
    };
    let mut reasons = Vec::new();
    if level > Healthy {
        reasons.push(format!(
            "agent sampler {lag:.0} ms late (system overloaded?)"
        ));
    }
    Evaluation {
        subsystem: Subsystem::Agent,
        raw: Some(level),
        shifted: Some(level),
        immediate_unavailable: false,
        confidence: Confidence::High,
        reasons,
        metric: Some(lag),
        thresholds: None,
    }
}

fn transition_actions(
    sub: &Subsystem,
    from: HealthState,
    to: HealthState,
    reasons: &[String],
) -> Vec<HealthAction> {
    let why = if reasons.is_empty() {
        String::new()
    } else {
        format!(": {}", reasons.join("; "))
    };
    // For the owner: the part by its everyday name, and what it means for shared work.
    let part = match sub {
        Subsystem::Cpu => "Processor".to_string(),
        Subsystem::Gpu { index: 0, .. } => "Graphics card".to_string(),
        Subsystem::Gpu { index, .. } => format!("Graphics card {}", index + 1),
        Subsystem::Memory => "Memory".to_string(),
        Subsystem::Power => "Power".to_string(),
        Subsystem::Agent => "Ncompute".to_string(),
    };
    let mut out = Vec::new();
    match to {
        Healthy => out.push(HealthAction::Notify {
            severity: Severity::Info,
            message: format!("{part}: back to normal"),
        }),
        Warm => {
            out.push(HealthAction::Notify {
                severity: Severity::Warning,
                message: format!("{part}: only light shared work for now{why}"),
            });
            if from < Warm {
                out.push(HealthAction::ReduceConcurrency { by: 1 });
            }
        }
        Throttling => {
            out.push(HealthAction::Notify {
                severity: Severity::Warning,
                message: format!("{part}: no new shared work for now{why}"),
            });
            out.push(HealthAction::EvaluateCheckpoint {
                subsystem: sub.clone(),
            });
            out.push(HealthAction::EvaluateMigration {
                subsystem: sub.clone(),
                urgency: Urgency::Opportunistic,
            });
        }
        Unavailable => {
            out.push(HealthAction::Notify {
                severity: Severity::Warning,
                message: format!("{part}: no readings, so no new shared work{why}"),
            });
            out.push(HealthAction::EvaluateCheckpoint {
                subsystem: sub.clone(),
            });
        }
        Critical => {
            out.push(HealthAction::Notify {
                severity: Severity::Critical,
                message: format!("{part}: shared work stopped{why}"),
            });
            out.push(HealthAction::StopWorkloads {
                subsystem: sub.clone(),
                reason: format!("{sub} critical{why}"),
            });
        }
    }
    out
}

/// Derive what the device may accept from per-subsystem states.
fn admission(subs: &[SubsystemHealth]) -> AdmissionPolicy {
    let mut p = AdmissionPolicy {
        allow_new_work: true,
        max_fraction_of_contribution: 1.0,
        only_checkpointable: false,
        max_new_job_minutes: None,
        concurrency_reduction: 0,
        blocked_gpus: Vec::new(),
    };
    for s in subs {
        if let Subsystem::Gpu { index, .. } = s.subsystem {
            if !s.state.admits_new_work() {
                p.blocked_gpus.push(index);
            } else if s.state == Warm || s.confidence <= Confidence::Low {
                p.only_checkpointable = true;
                p.max_new_job_minutes = Some(p.max_new_job_minutes.unwrap_or(10).min(10));
            }
            continue;
        }
        match s.state {
            Healthy => {
                if s.confidence <= Confidence::Low && matches!(s.subsystem, Subsystem::Cpu) {
                    // Missing telemetry ⇒ conservative, never "assume healthy".
                    p.max_fraction_of_contribution = p.max_fraction_of_contribution.min(0.5);
                    p.only_checkpointable = true;
                }
            }
            Warm => {
                p.max_fraction_of_contribution = p.max_fraction_of_contribution.min(0.5);
                p.only_checkpointable = true;
                p.max_new_job_minutes = Some(p.max_new_job_minutes.unwrap_or(10).min(10));
                p.concurrency_reduction = p.concurrency_reduction.max(1);
            }
            Throttling | Unavailable | Critical => {
                p.allow_new_work = false;
                p.max_fraction_of_contribution = 0.0;
            }
        }
    }
    p
}

#[cfg(test)]
mod tests;
