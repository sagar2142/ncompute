//! Windows signals via Performance Data Helper (PDH) and the Win32 power API.
//!
//! Counters (English names, so they work on localized Windows):
//! - `\Processor Information(_Total)\% Processor Performance` × `Processor Frequency`
//!   → effective MHz
//! - `\Processor Information(_Total)\% Performance Limit` → throttle indicator
//! - `\Thermal Zone Information(*)\Temperature` (Kelvin), `% Passive Limit`,
//!   `Throttle Reasons` → ACPI thermal zones (not per-core die sensors)
//!
//! CPU package power is not exposed by Windows without a kernel driver and is reported as
//! unavailable rather than estimated.

use crate::PlatformCpu;
use nc_core::hardware::{PowerSample, SensorAvailability, SensorStatus, ThermalZoneSample};
use std::collections::BTreeMap;
use windows_sys::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PdhAddEnglishCounterW,
    PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhGetFormattedCounterValue,
    PdhOpenQueryW,
};

/// PDH handles are plain integers in windows-sys 0.59.
type PdhQuery = isize;
type PdhCounter = isize;
use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

const PDH_MORE_DATA: u32 = 0x8000_07D2;
const PDH_CSTATUS_VALID_DATA: u32 = 0;
const PDH_CSTATUS_NEW_DATA: u32 = 1;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// An open PDH query with named counters.
struct Pdh {
    query: PdhQuery,
    counters: BTreeMap<&'static str, PdhCounter>,
    missing: Vec<&'static str>,
}

impl Pdh {
    fn open(paths: &[(&'static str, &'static str)]) -> Option<Self> {
        let mut query: PdhQuery = 0;
        // SAFETY: null data source = real-time data; `query` is a valid out pointer.
        let status = unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) };
        if status != 0 {
            tracing::warn!(status, "PdhOpenQueryW failed");
            return None;
        }
        let mut counters = BTreeMap::new();
        let mut missing = Vec::new();
        for (key, path) in paths {
            let w = wide(path);
            let mut h: PdhCounter = 0;
            // SAFETY: `query` is open, `w` is NUL-terminated UTF-16, `h` is a valid out ptr.
            let st = unsafe { PdhAddEnglishCounterW(query, w.as_ptr(), 0, &mut h) };
            if st == 0 {
                counters.insert(*key, h);
            } else {
                tracing::debug!(counter = *path, status = st, "PDH counter not available");
                missing.push(*key);
            }
        }
        // Rate counters need a baseline collection.
        // SAFETY: `query` is open.
        unsafe { PdhCollectQueryData(query) };
        Some(Self {
            query,
            counters,
            missing,
        })
    }

    fn collect(&self) -> bool {
        // SAFETY: `query` is open for the lifetime of self.
        unsafe { PdhCollectQueryData(self.query) == 0 }
    }

    fn value(&self, key: &str) -> Option<f64> {
        let h = *self.counters.get(key)?;
        // SAFETY: plain-old-data out struct.
        let mut v: PDH_FMT_COUNTERVALUE = unsafe { std::mem::zeroed() };
        // SAFETY: `h` belongs to our open query; `v` is a valid out pointer.
        let st =
            unsafe { PdhGetFormattedCounterValue(h, PDH_FMT_DOUBLE, std::ptr::null_mut(), &mut v) };
        if st != 0 || !(v.CStatus == PDH_CSTATUS_VALID_DATA || v.CStatus == PDH_CSTATUS_NEW_DATA) {
            return None;
        }
        // SAFETY: PDH_FMT_DOUBLE requested, so the double member is the initialized one.
        Some(unsafe { v.Anonymous.doubleValue })
    }

    /// Wildcard counter → (instance name, value) pairs.
    fn array(&self, key: &str) -> Vec<(String, f64)> {
        let Some(&h) = self.counters.get(key) else {
            return Vec::new();
        };
        let mut size: u32 = 0;
        let mut count: u32 = 0;
        // SAFETY: first call with null buffer queries the required size.
        let st = unsafe {
            PdhGetFormattedCounterArrayW(
                h,
                PDH_FMT_DOUBLE,
                &mut size,
                &mut count,
                std::ptr::null_mut(),
            )
        };
        if st != PDH_MORE_DATA || size == 0 {
            return Vec::new();
        }
        // Allocate as u64 to satisfy the item struct's alignment.
        let words = (size as usize).div_ceil(8);
        let mut buf: Vec<u64> = vec![0; words];
        let items = buf.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        // SAFETY: buffer is at least `size` bytes and suitably aligned.
        let st = unsafe {
            PdhGetFormattedCounterArrayW(h, PDH_FMT_DOUBLE, &mut size, &mut count, items)
        };
        if st != 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count as usize {
            // SAFETY: PDH wrote `count` items into the buffer.
            let item = unsafe { &*items.add(i) };
            if !(item.FmtValue.CStatus == PDH_CSTATUS_VALID_DATA
                || item.FmtValue.CStatus == PDH_CSTATUS_NEW_DATA)
            {
                continue;
            }
            // SAFETY: szName is a NUL-terminated wide string inside the same buffer.
            let name = unsafe { wide_to_string(item.szName) };
            // SAFETY: double member requested.
            out.push((name, unsafe { item.FmtValue.Anonymous.doubleValue }));
        }
        out
    }
}

impl Drop for Pdh {
    fn drop(&mut self) {
        // SAFETY: closing our own open query exactly once.
        unsafe { PdhCloseQuery(self.query) };
    }
}

/// # Safety
/// `p` must be null or point to a NUL-terminated UTF-16 string.
unsafe fn wide_to_string(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    // SAFETY: caller guarantees NUL termination.
    while unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` elements are readable.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) })
}

pub(crate) struct WindowsSource {
    pdh: Option<Pdh>,
    watch: crate::zones::ZoneWatch,
    started: std::time::Instant,
}

const COUNTERS: &[(&str, &str)] = &[
    (
        "perf",
        r"\Processor Information(_Total)\% Processor Performance",
    ),
    (
        "limit",
        r"\Processor Information(_Total)\% Performance Limit",
    ),
    (
        "freq",
        r"\Processor Information(_Total)\Processor Frequency",
    ),
    ("tz_temp", r"\Thermal Zone Information(*)\Temperature"),
    (
        "tz_passive",
        r"\Thermal Zone Information(*)\% Passive Limit",
    ),
    (
        "tz_reasons",
        r"\Thermal Zone Information(*)\Throttle Reasons",
    ),
];

impl WindowsSource {
    pub fn new() -> Self {
        Self {
            pdh: Pdh::open(COUNTERS),
            watch: crate::zones::ZoneWatch::default(),
            started: std::time::Instant::now(),
        }
    }

    pub fn base_mhz(&mut self) -> Option<u32> {
        let pdh = self.pdh.as_ref()?;
        pdh.collect();
        pdh.value("freq").map(|v| v as u32).filter(|v| *v > 0)
    }

    /// `load`: processor use in percent, to tell thermal zones that only hold a constant.
    pub fn sample_cpu(&mut self, load: f32) -> PlatformCpu {
        let now_s = self.started.elapsed().as_secs_f64();
        let Some(pdh) = self.pdh.as_ref() else {
            return PlatformCpu::default();
        };
        if !pdh.collect() {
            return PlatformCpu::default();
        }
        let base = pdh.value("freq");
        let perf = pdh.value("perf");
        let effective_mhz = match (base, perf) {
            (Some(b), Some(p)) if b > 0.0 => Some((b * p / 100.0) as f32),
            _ => None,
        };
        let temps = pdh.array("tz_temp");
        let passive: BTreeMap<String, f64> = pdh.array("tz_passive").into_iter().collect();
        let reasons: BTreeMap<String, f64> = pdh.array("tz_reasons").into_iter().collect();
        let thermal_zones: Vec<ThermalZoneSample> = temps
            .iter()
            .filter(|(_, k)| *k > 200.0) // Kelvin; 0 means "not reported"
            .map(|(name, k)| {
                let mut passive_limit = passive.get(name).map(|v| *v as f32);
                // Non-zero throttle reasons also indicate active firmware throttling.
                if reasons.get(name).is_some_and(|r| *r > 0.0) {
                    passive_limit = Some(passive_limit.unwrap_or(100.0).min(99.0));
                }
                ThermalZoneSample {
                    name: name.trim_start_matches("\\_TZ.").to_string(),
                    temperature_c: (*k - 273.15) as f32,
                    passive_limit_pct: passive_limit,
                }
            })
            .collect();
        let watch = &mut self.watch;
        let constant: Vec<bool> = thermal_zones
            .iter()
            .map(|z| watch.is_constant(&z.name, z.temperature_c, load, now_s))
            .collect();
        let hottest = thermal_zones
            .iter()
            .zip(constant)
            .filter_map(|(z, constant)| (!constant).then_some(z))
            .max_by(|a, b| a.temperature_c.total_cmp(&b.temperature_c));
        PlatformCpu {
            effective_mhz,
            performance_limit_pct: pdh.value("limit").map(|v| v as f32),
            temperature_c: hottest.map(|z| z.temperature_c),
            temperature_source: hottest.map(|z| format!("acpi-thermal-zone:{}", z.name)),
            temperature_crit_c: None,
            power_w: None,
            throttle_events: None,
            load_avg_1m: None,
            thermal_zones,
        }
    }

    pub fn sensor_status(&mut self, s: &mut SensorAvailability) {
        let have = |k: &str| {
            self.pdh
                .as_ref()
                .is_some_and(|p| !p.missing.contains(&k) && p.counters.contains_key(k))
        };
        s.cpu_frequency = if have("perf") && have("freq") {
            SensorStatus::available(r"pdh:\Processor Information(_Total)\% Processor Performance")
        } else {
            SensorStatus::unavailable("PDH processor performance counters unavailable")
        };
        s.cpu_throttle = if have("limit") {
            SensorStatus::available(r"pdh:\Processor Information(_Total)\% Performance Limit")
        } else {
            SensorStatus::unavailable("PDH performance limit counter unavailable")
        };
        let zones = self.sample_cpu(0.0).thermal_zones.len();
        s.cpu_temperature = if zones > 0 {
            SensorStatus {
                available: true,
                source: Some(r"pdh:\Thermal Zone Information(*)\Temperature".into()),
                note: Some(format!(
                    "{zones} ACPI thermal zone(s); zone sensors may not be the CPU die. Per-core \
                     temperatures need a vendor kernel driver, which Ncompute does not install."
                )),
            }
        } else {
            SensorStatus::unavailable("no ACPI thermal zones exposed by firmware")
        };
        s.cpu_power = SensorStatus::unavailable(
            "Windows does not expose CPU package power without a kernel driver",
        );
        let p = power_status();
        s.battery = if p.on_ac.is_some() {
            SensorStatus::available("win32:GetSystemPowerStatus")
        } else {
            SensorStatus::unavailable("power status unknown")
        };
    }
}

pub(crate) fn power_status() -> PowerSample {
    // SAFETY: plain-old-data out struct.
    let mut st: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    // SAFETY: valid out pointer.
    if unsafe { GetSystemPowerStatus(&mut st) } == 0 {
        return PowerSample::default();
    }
    let battery_present = st.BatteryFlag != 128 && st.BatteryFlag != 255;
    PowerSample {
        battery_present,
        on_ac: match st.ACLineStatus {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        },
        battery_pct: if battery_present && st.BatteryLifePercent <= 100 {
            Some(st.BatteryLifePercent)
        } else {
            None
        },
        battery_saver: Some(st.SystemStatusFlag == 1),
    }
}
