import { useMemo } from "react";
import { LineChart, type Point, type Threshold } from "../components/LineChart";
import { Card, ConfidenceNote, cx, Empty, Grid, KV, Page, SimulatedTag, StatusBadge, subsystemLabel } from "../components/ui";
import { bytes, GiB, mhz, pct, temp, watts } from "../lib/format";
import { useAgent, useTelemetry } from "../lib/store";
import type { SubsystemHealth, TelemetrySample } from "../lib/types";

const WINDOW = 10 * 60 * 1000;

function series(h: TelemetrySample[], f: (s: TelemetrySample) => number | null | undefined, fields: string[] = []): Point[] {
  return h.map((s) => ({
    t: new Date(s.at).getTime(),
    v: f(s) ?? null,
    simulated: !!s.simulated_fields?.some((x) => fields.some((p) => x.startsWith(p))),
  }));
}

function thresholdsOf(sh: SubsystemHealth | undefined): Threshold[] {
  if (!sh?.limits) return [];
  return [
    { value: sh.limits.throttling_c, label: "throttling", tone: "throttle" },
    { value: sh.limits.critical_c, label: "critical", tone: "critical" },
  ];
}

export function Hardware() {
  const { inventory } = useAgent();
  const { latest, history } = useTelemetry();
  const sub = (kind: string, index?: number) =>
    latest?.health.subsystems.find((s) => s.subsystem.kind === kind && (index == null || ("index" in s.subsystem && s.subsystem.index === index)));
  const s = latest?.sample;
  const sim = !!s?.simulated_fields?.length;

  const cpu = useMemo(() => series(history, (x) => x.cpu.utilization_pct, ["cpu.utilization"]), [history]);
  const cpuT = useMemo(() => series(history, (x) => x.cpu.temperature_c, ["cpu.temperature", "thermal_zones"]), [history]);
  const mem = useMemo(() => series(history, (x) => (x.memory.total_bytes - x.memory.available_bytes) / GiB, ["memory"]), [history]);
  const gpuIdx = inventory?.gpus.map((g) => g.index) ?? [];

  if (!s || !inventory) {
    return (
      <Page title="Hardware">
        <Empty title="Waiting for telemetry from the local agent" />
      </Page>
    );
  }
  const cpuH = sub("cpu");

  return (
    <Page
      title="Hardware"
      subtitle={`${inventory.cpu.brand} · ${inventory.cpu.logical_cores} threads · ${bytes(inventory.memory.total_bytes, 0)} RAM`}
      actions={sim ? <SimulatedTag /> : undefined}
    >
      <Grid cols={3}>
        <Card title="CPU utilization" aside={<span className="num">{pct(s.cpu.utilization_pct)}</span>}>
          <LineChart points={cpu} max={100} unit="%" windowMs={WINDOW} />
        </Card>
        <Card
          title="CPU temperature"
          aside={
            <>
              <span className="num">{temp(s.cpu.temperature_c)}</span>
              {cpuH && <StatusBadge state={cpuH.state} />}
            </>
          }
        >
          <LineChart
            points={cpuT}
            unit="°C"
            windowMs={WINDOW}
            thresholds={thresholdsOf(cpuH)}
            emptyText={inventory.sensors.cpu_temperature.note ?? "This platform exposes no CPU temperature sensor"}
          />
          {s.cpu.temperature_source && <p className="mt-2 text-[11px] text-ink-3">Source: {s.cpu.temperature_source}</p>}
        </Card>
        <Card title="Memory used" aside={<span className="num">{bytes(s.memory.total_bytes - s.memory.available_bytes)} / {bytes(s.memory.total_bytes, 0)}</span>}>
          <LineChart points={mem} max={s.memory.total_bytes / GiB} unit="GiB" format={(v) => v.toFixed(1)} windowMs={WINDOW} />
        </Card>
      </Grid>

      {gpuIdx.map((i) => (
        <GpuRow key={i} index={i} history={history} health={sub("gpu", i)} />
      ))}
      {!gpuIdx.length && (
        <Card title="GPU">
          <Empty title="No NVIDIA GPU detected">{inventory.sensors.gpu.note}</Empty>
        </Card>
      )}

      <Grid cols={2}>
        <Card title="Health" aside={latest && <ConfidenceNote c={latest.health.overall_confidence} />}>
          <ul className="flex flex-col divide-y divide-line">
            {latest!.health.subsystems.map((h) => (
              <li key={JSON.stringify(h.subsystem)} className="flex flex-col gap-1 py-2 first:pt-0 last:pb-0">
                <div className="flex items-center justify-between">
                  <span className="text-[13px] font-medium text-ink">{subsystemLabel(h.subsystem)}</span>
                  <StatusBadge state={h.state} />
                </div>
                {h.limits && (
                  <div className="num text-xs text-ink-2">
                    Limits: warm {h.limits.warm_c.toFixed(0)} · throttling {h.limits.throttling_c.toFixed(0)} · critical {h.limits.critical_c.toFixed(0)} °C
                    <span className="text-ink-3"> ({h.limits.basis.replace(/_/g, " ")})</span>
                  </div>
                )}
                {h.reasons.map((r) => (
                  <div key={r} className="text-xs text-ink-2">{r}</div>
                ))}
                {h.seconds_to_critical != null && (
                  <div className="text-xs text-ink">Trend reaches critical in about {Math.round(h.seconds_to_critical)} s</div>
                )}
              </li>
            ))}
          </ul>
        </Card>
        <Card title="Platform & sensors">
          <KV
            rows={[
              ["CPU frequency", `${mhz(s.cpu.effective_mhz)}${inventory.cpu.base_mhz ? ` (base ${mhz(inventory.cpu.base_mhz)})` : ""}`],
              ["Performance limit", pct(s.cpu.performance_limit_pct)],
              ["Thermal zones", s.thermal_zones.length ? s.thermal_zones.map((z) => `${z.name} ${temp(z.temperature_c)}`).join(", ") : "—"],
              ["Power", s.power.battery_present ? `${s.power.on_ac ? "AC" : "battery"} · ${pct(s.power.battery_pct)}` : s.power.on_ac === false ? "battery" : "AC (no battery)"],
              ["Agent footprint", `${s.agent.cpu_pct.toFixed(2)}% of one core · ${bytes(s.agent.rss_bytes)}`],
              ["Sampling", `every ${(s.interval_ms / 1000).toFixed(1)} s · lag ${s.sampler_lag_ms.toFixed(1)} ms`],
            ]}
          />
          <div className="mt-4 border-t border-line pt-3">
            <div className="mb-2 text-xs font-medium text-ink">Sensor availability</div>
            <ul className="flex flex-col gap-1">
              {Object.entries(inventory.sensors).map(([k, v]) => (
                <li key={k} className="flex flex-wrap gap-x-3 text-xs @min-[520px]:flex-nowrap">
                  <span className="w-28 shrink-0 text-ink-2">{k.replace(/_/g, " ")}</span>
                  <span className={cx("w-[68px] shrink-0", v.available ? "text-ink" : "text-ink-3")}>{v.available ? "available" : "unavailable"}</span>
                  <span className="min-w-0 flex-1 text-ink-3 [overflow-wrap:anywhere]">
                    {v.note ?? v.source}
                  </span>
                </li>
              ))}
            </ul>
          </div>
        </Card>
      </Grid>
    </Page>
  );
}

function GpuRow({ index, history, health }: { index: number; history: TelemetrySample[]; health: SubsystemHealth | undefined }) {
  const { inventory } = useAgent();
  const { latest } = useTelemetry();
  const info = inventory!.gpus.find((g) => g.index === index)!;
  const g = latest!.sample.gpus.find((x) => x.index === index);
  const pick = (f: (x: NonNullable<typeof g>) => number | null) => (s: TelemetrySample) => {
    const x = s.gpus.find((y) => y.index === index);
    return x ? f(x) : null;
  };
  const util = useMemo(() => series(history, pick((x) => x.utilization_pct)), [history]);
  const t = useMemo(() => series(history, pick((x) => x.temperature_c), ["gpus.temperature"]), [history]);
  const vram = useMemo(() => series(history, pick((x) => (x.vram_used_bytes == null ? null : x.vram_used_bytes / GiB))), [history]);
  const pw = useMemo(() => series(history, pick((x) => x.power_w)), [history]);
  return (
    <>
      <div className="flex flex-wrap items-baseline justify-between gap-x-4 gap-y-1 pt-1">
        <h2 className="text-[14px] font-semibold text-ink">
          GPU {index} · {info.name}
        </h2>
        <span className="text-xs text-ink-2">
          CC {info.compute_capability ? `${info.compute_capability.major}.${info.compute_capability.minor}` : "—"} · driver {info.driver_version ?? "—"} · CUDA {info.cuda_driver_version ?? "—"}
          {g?.pstate != null ? ` · P${g.pstate}` : ""}
        </span>
      </div>
      <Grid cols={4}>
        <Card title="Utilization" aside={<span className="num">{pct(g?.utilization_pct)}</span>}>
          <LineChart points={util} max={100} unit="%" windowMs={WINDOW} height={110} />
        </Card>
        <Card title="Temperature" aside={<><span className="num">{temp(g?.temperature_c)}</span>{health && <StatusBadge state={health.state} />}</>}>
          <LineChart points={t} unit="°C" windowMs={WINDOW} height={110} thresholds={thresholdsOf(health)} />
        </Card>
        <Card title="VRAM used" aside={<span className="num">{bytes(g?.vram_used_bytes)} / {bytes(info.vram_total_bytes, 0)}</span>}>
          <LineChart points={vram} max={info.vram_total_bytes / GiB} unit="GiB" format={(v) => v.toFixed(1)} windowMs={WINDOW} height={110} />
        </Card>
        <Card title="Power draw" aside={<span className="num">{watts(g?.power_w)}{g?.power_limit_w ? ` / ${watts(g.power_limit_w)}` : ""}</span>}>
          <LineChart points={pw} unit="W" windowMs={WINDOW} height={110} max={g?.power_limit_w ?? undefined} emptyText="Power draw not reported by this GPU" />
        </Card>
      </Grid>
      {g && (g.throttle_reasons.length > 0 || g.fan_pct != null) && (
        <p className="-mt-2 text-xs text-ink-2">
          {g.fan_pct != null && <>Fan {g.fan_pct}% · </>}
          Clock-event reasons: {g.throttle_reasons.length ? g.throttle_reasons.join(", ").replace(/_/g, " ") : "none"}
        </p>
      )}
    </>
  );
}
