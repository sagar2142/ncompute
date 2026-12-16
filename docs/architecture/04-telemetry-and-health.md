# 04 — Hardware Telemetry and the Health Engine

## 1. Sources by platform

Every reading carries a **source tag** and a **confidence**. If a sensor doesn't exist, we
report it as missing. We never invent a value or substitute a guess.

| Signal | Windows | Linux | Confidence |
|---|---|---|---|
| CPU utilization (total + per core) | `sysinfo` (PDH / NtQuerySystemInformation) | `/proc/stat` via `sysinfo` | high |
| CPU effective frequency | PDH `\Processor Information(_Total)\% Processor Performance` × base MHz | `/sys/devices/system/cpu/cpu*/cpufreq/scaling_cur_freq` | high |
| CPU performance limit (throttle indicator) | PDH `\Processor Information(_Total)\% Performance Limit` | `thermal_throttle/{core,package}_throttle_count` deltas | high (Linux), medium (Windows: the limit can also be power policy) |
| CPU / board temperature | PDH `\Thermal Zone Information(*)\Temperature` (ACPI zone, K→°C) and `% Passive Limit` | hwmon `coretemp`/`k10temp` `temp*_input`, `temp*_crit`, `temp*_max` | medium (ACPI zone is not a per-core sensor), high (coretemp) |
| CPU power | not exposed without a kernel driver → **unavailable** | RAPL `/sys/class/powercap/intel-rapl:0/energy_uj` (often root-only) | — |
| GPU (NVIDIA) temperature, utilization, VRAM, clocks, power, power limit, throttle reasons, fan, P-state, compute capability, driver/CUDA version | NVML (`nvml.dll`, ships with the driver; loaded dynamically) | NVML (`libnvidia-ml.so.1`) | high |
| GPU thermal limits | NVML `TemperatureThreshold::{Slowdown,Shutdown,GpuMax}` | same | high when reported; laptop parts may return `NotSupported` |
| Memory total/available/swap | `sysinfo` | `sysinfo` (`MemAvailable`) | high |
| Battery %, AC online | `GetSystemPowerStatus` | `/sys/class/power_supply/*` | high |
| Disk capacity | `sysinfo` | `sysinfo` | high |
| Agent responsiveness | sampler tick lag (actual vs. scheduled) | same | high |

Explicitly unsupported in this release: AMD/Intel GPU telemetry (we report the device as a
display adapter with no compute capability), CPU package power on Windows, and fan RPM for
CPU fans. Unsupported signals are listed with reasons in `docs/capabilities.md`.

### Sampling cost

- Static inventory is read at startup and every 10 minutes. Dynamic samples run every 2 s by
  default (configurable 0.5–60 s).
- Adaptive rate: when the device is idle and `HEALTHY` for 60 s the interval relaxes to 5 s.
  Any active workload or a non-`HEALTHY` state tightens it back to the configured fast rate.
- We never enumerate processes on the hot path. That is the dominant cost in `sysinfo`.
- Target: agent idle CPU below 1% of one core (measured in `docs/benchmarks/`).

## 2. Health states

```
HEALTHY ─► WARM ─► THROTTLING ─► CRITICAL
   ▲         │          │            │
   └─────────┴──────────┴────────────┘   (de-escalation: hysteresis + dwell time)
UNAVAILABLE  — required signals missing/stale, or agent unresponsive
```

The engine evaluates each **subsystem** separately (`cpu`, each `gpu[i]`, `memory`,
`power`). Device health is the worst subsystem, but scheduling uses the per-subsystem
states. A hot GPU does not block CPU-only work unless the CPU is affected too: the agent reports
its own admission rule (`allow_new_work`, `blocked_gpus`), and the scheduler follows that rule
instead of the worst state.

### Thresholds come from the hardware, then from the owner

For each subsystem the engine builds a `ThermalLimits` value:

1. **Hardware-reported limits** (NVML slowdown/shutdown/max-operating; hwmon `crit`/`max`).
2. If the hardware reports none, a **conservative fallback** table keyed by device class, marked
   `confidence = low`. Examples: laptop dGPU warm 70 °C, throttling 80 °C, critical 87 °C.
3. The **owner's cap** (sharing policy `max_gpu_temp_c`, `max_cpu_temp_c`). The effective
   limit is the *minimum* of hardware and owner limits.

GPU thresholds (`S` = hardware slowdown, `D` = shutdown, `G` = boost target temperature,
`C` = owner cap):

| Threshold | Formula (first available) | RTX 3050 Laptop (measured: S 97, D 100, G 87) |
|---|---|---|
| critical | `min(S − 2, D − 5)` · `D − 5` · `S − 2` · default 92 | 95 °C |
| throttling | `G` · `S − 10` · `D − 13` · default 85 | 87 °C |
| warm | `throttling − 10` · default 75 | 77 °C |
| owner cap | `throttling = min(·, C)`, `warm = min(·, C − 8)`, `critical = min(·, C + 5)` | — |

Ordering `warm < throttling < critical` is enforced after combining. NVML's "max operating
temperature" is **not** used: this RTX 3050 Laptop reports 105 °C there, above its own 100 °C
shutdown.

Raw level for a GPU sample at temperature `T`:

| Level | Condition (any) |
|---|---|
| CRITICAL | `T ≥ critical` |
| THROTTLING | NVML reasons include `HW_SLOWDOWN`, `HW_THERMAL_SLOWDOWN`, `SW_THERMAL_SLOWDOWN` or `HW_POWER_BRAKE_SLOWDOWN`; `T ≥ throttling` |
| WARM | `T ≥ warm`; power draw above the owner's `max_power_w` |
| HEALTHY | otherwise |

A protective reason counts only with evidence that it means something: the card is known to be
working (utilization of 10% or more; without that reading, at least a quarter of its power limit),
**and** it is less than 10 °C below `warm` or its core clock is at most half its maximum (the
hardware slowdown divides the clock by two or more). Laptop drivers raise these flags on a card that
has nothing to slow down (measured: RTX 4060 Laptop GPU, `SW_THERMAL_SLOWDOWN` without a break
whenever idle, at 31 °C and at 62 °C right after a job, no utilization reading; gone under load at
2595 MHz and 45 W). The temperature itself is judged in any case, with one
exception: a card that gave utilization readings before, gives none now, draws little power and has
repeated the same temperature for a minute is asleep, and its driver repeats an old value (measured:
69 °C for six minutes, 63 °C on waking). Such a reading does not raise the state.

`SW_POWER_CAP` is reported but does **not** raise the level. Power-capped clocks under load
are normal operation, not a thermal emergency.

Windows CPU temperature: the hottest ACPI thermal zone. Some laptops expose a zone with a constant in
it (measured: i7-13650HX laptop, 27.85 °C at every load), so a zone whose value has not changed for
ten minutes while the smoothed load moved by 10 points is left out until it changes
(`nc-telemetry/src/zones.rs`). The state then rests on the two limits below, with Medium confidence.

Windows CPU: `% Passive Limit < 100` on any thermal zone means THROTTLING (the firmware is
applying passive cooling). `% Performance Limit < 85` for longer than the sustain window,
**while on AC power**, means THROTTLING. On battery the same reading is attributed to power
policy and counts as a power constraint instead.

### Hysteresis and sustain windows

- **Escalate** to WARM or THROTTLING only after `k_up = 3` consecutive samples at or above that
  level. Escalate to **CRITICAL on the first sample**: safety does not wait.
- **De-escalate** only after `k_down = 10` consecutive samples whose level is lower *when the
  thresholds are shifted down by a 3 °C margin*, and only after at least 30 s in the current state.
- A **stale** sensor (no fresh reading for 3 intervals) moves the subsystem to UNAVAILABLE.

### Trend

The engine keeps a 60-sample window per temperature and fits a least-squares slope. It
publishes `seconds_to_critical` when the slope is positive. The migration policy uses that
estimate to act before a hard stop is needed.

## 3. What each state does

| State | Admission of new work | Running work | User notification |
|---|---|---|---|
| HEALTHY (high confidence) | up to 100% of contribution | — | — |
| HEALTHY (low confidence / sensors missing) | up to 50% of contribution, no jobs marked `long_running` without checkpoint support | — | "limited telemetry" badge |
| WARM | new work only if it is checkpointable or estimated to finish in under 10 min | concurrency reduced by one slot | toast |
| THROTTLING | no new work | evaluate checkpoint + migration (see 08) | toast + Migration page entry |
| CRITICAL | no new work | **checkpoint only if it takes < 5 s; otherwise stop at once**; never run an expensive migration | persistent alert |
| UNAVAILABLE | no new work | lease renewals continue only while the agent itself is responsive | alert |

The engine never changes fan curves, clocks or power limits, and never overrides OS power
plans. It only restricts what Ncompute itself runs.
