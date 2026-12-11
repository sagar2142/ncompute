import { describe, expect, it } from "vitest";
import { jobShortId } from "./format";

describe("job short IDs", () => {
  it("tell apart jobs started in the same minute, as ncompute jobs shows them", () => {
    expect(jobShortId("01a2609c-6f1e-7a10-8c3d-5b2e9f0a1c44")).toBe("9f0a1c44");
    expect(jobShortId("01a2609c-7a02-7c55-9e01-d4c3b2a19f87")).toBe("b2a19f87");
  });
});
