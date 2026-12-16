import { describe, expect, it } from "vitest";
import { auditDetail, gpuLine, gpuResting, jobShortId } from "./format";

describe("job short IDs", () => {
  it("tell apart jobs started in the same minute, as ncompute jobs shows them", () => {
    expect(jobShortId("01a2609c-6f1e-7a10-8c3d-5b2e9f0a1c44")).toBe("9f0a1c44");
    expect(jobShortId("01a2609c-7a02-7c55-9e01-d4c3b2a19f87")).toBe("b2a19f87");
  });
});

describe("audit details", () => {
  it("read as words, with long IDs by their end", () => {
    expect(auditDetail({ job: "01a2609c-6f1e-7a10-8c3d-5b2e9f0a1c44", epoch: 2 })).toBe("job 9f0a1c44 · epoch 2");
    expect(auditDetail({ from_version: 58, to_version: 59, enabled: true })).toBe("from version 58 · to version 59 · enabled true");
  });
  it("show lists and nested values, and leave out empty ones", () => {
    expect(auditDetail({ jobs: ["a", "b"], reason: null, limits: { cores: 4 }, none: [] })).toBe("jobs a, b · limits (cores 4)");
    expect(auditDetail(null)).toBe("");
    expect(auditDetail("stopped by owner")).toBe("stopped by owner");
  });
});

describe("the graphics card's line", () => {
  const card = { utilization_pct: null, power_w: null, power_limit_w: 80, temperature_c: 41, vram_used_bytes: 0.25 * 1024 ** 3, vram_total_bytes: 8 * 1024 ** 3 };
  it("calls a card without a usage reading asleep, unless it draws power", () => {
    expect(gpuResting(card)).toBe(true);
    expect(gpuLine(card)).toBe("asleep · 256 MiB of 8.0 GiB · last 41 °C");
    expect(gpuResting({ ...card, power_w: 10 })).toBe(true);
    expect(gpuLine({ ...card, power_w: 45 })).toMatch(/^no usage reading · /);
    expect(gpuLine({ ...card, utilization_pct: 0 })).toMatch(/^0% busy · /);
  });
});
