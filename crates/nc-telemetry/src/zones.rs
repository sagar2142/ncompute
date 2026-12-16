//! Temperature readings that are not measurements.
//!
//! Some laptops expose an ACPI thermal zone with a constant in it: an i7-13650HX laptop said
//! 27.85 °C (301 K) for hours, at 3% and at full load alike. Shown as the processor's
//! temperature it is wrong, and as a safety signal it never warns. A zone counts as such a
//! constant when its value has not changed for ten minutes although the load has; the first
//! change makes it a sensor again.

use std::collections::BTreeMap;

const STILL_S: f64 = 600.0;
/// Percentage points between the lowest and the highest smoothed load in that time.
const LOAD_RANGE: f32 = 10.0;
const SMOOTH_S: f64 = 30.0;

#[derive(Debug)]
struct Zone {
    value: f32,
    since_s: f64,
    at_s: f64,
    load: f32,
    low: f32,
    high: f32,
}

#[derive(Debug, Default)]
pub(crate) struct ZoneWatch {
    zones: BTreeMap<String, Zone>,
}

impl ZoneWatch {
    /// Whether `zone` only shows a constant. `load`: processor use in percent; `now_s`: any
    /// clock that only goes forward.
    pub(crate) fn is_constant(&mut self, zone: &str, value: f32, load: f32, now_s: f64) -> bool {
        let Some(z) = self.zones.get_mut(zone) else {
            self.zones.insert(
                zone.to_string(),
                Zone {
                    value,
                    since_s: now_s,
                    at_s: now_s,
                    load,
                    low: f32::MAX,
                    high: f32::MIN,
                },
            );
            return false;
        };
        let dt = (now_s - z.at_s).max(0.0);
        z.at_s = now_s;
        z.load += (load - z.load) * (1.0 - (-dt / SMOOTH_S).exp()) as f32;
        if value != z.value {
            z.value = value;
            z.since_s = now_s;
            (z.low, z.high) = (f32::MAX, f32::MIN);
            return false;
        }
        let still = now_s - z.since_s;
        // The first readings after a start say little about the load.
        if still >= 2.0 * SMOOTH_S {
            z.low = z.low.min(z.load);
            z.high = z.high.max(z.load);
        }
        still >= STILL_S && z.high - z.low >= LOAD_RANGE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feed one reading every 2 s; `load` and `value` by second. The last verdict.
    fn run(seconds: u32, load: impl Fn(u32) -> f32, value: impl Fn(u32) -> f32) -> bool {
        let mut w = ZoneWatch::default();
        let mut last = false;
        for s in (0..seconds).step_by(2) {
            last = w.is_constant("TZ00", value(s), load(s), f64::from(s));
        }
        last
    }

    #[test]
    fn a_value_that_never_moves_under_changing_load_is_no_sensor() {
        let jobs = |s: u32| if (200..400).contains(&s) { 35.0 } else { 4.0 };
        assert!(run(700, jobs, |_| 27.85));
        // Not decided before ten minutes, and never on a computer that does nothing.
        assert!(!run(590, jobs, |_| 27.85));
        assert!(!run(4000, |_| 4.0, |_| 27.85));
        // Single spikes are not load.
        assert!(!run(
            4000,
            |s| if s % 300 == 0 { 60.0 } else { 4.0 },
            |_| 27.85
        ));
    }

    #[test]
    fn a_real_sensor_stays_one_and_comes_back_at_the_first_change() {
        let jobs = |s: u32| if (200..400).contains(&s) { 35.0 } else { 4.0 };
        let real = |s: u32| {
            if (230..500).contains(&s) {
                61.85
            } else {
                44.85
            }
        };
        assert!(!run(1000, jobs, real));
        let mut w = ZoneWatch::default();
        for s in (0..800).step_by(2) {
            w.is_constant("TZ00", 27.85, jobs(s), f64::from(s));
        }
        assert!(w.is_constant("TZ00", 27.85, 4.0, 800.0));
        assert!(!w.is_constant("TZ00", 28.85, 4.0, 802.0));
    }
}
