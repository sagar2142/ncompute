import { describe, expect, it } from "vitest";
import { codeFromText, inviteLink, inviteMessage, looksLikeCode, normalizeCode } from "./invite";

const CODE = "04G2Y-RT9KM-8ZQ1X-HHV3A-0PDE7";

describe("invite links", () => {
  it("builds a link that carries the code as is", () => {
    expect(inviteLink(CODE)).toBe(`ncompute://join/${CODE}`);
    expect(inviteLink(` ${CODE.toLowerCase()}\n`)).toBe(`ncompute://join/${CODE}`);
  });

  it("takes the code out of a link, a message or a pasted code", () => {
    expect(codeFromText(`ncompute://join/${CODE}`)).toBe(CODE);
    expect(codeFromText(`ncompute://join?code=${CODE.toLowerCase()}`)).toBe(CODE);
    expect(codeFromText(inviteMessage(CODE, "Lab", null))).toBe(CODE);
    expect(codeFromText(`  ${CODE.slice(0, 12)}\n${CODE.slice(12)} `)).toBe(CODE);
    expect(codeFromText(`Join code: ${CODE}\nIt works until tomorrow.`)).toBe(CODE);
  });

  it("only treats code-shaped text as a code", () => {
    expect(looksLikeCode(CODE)).toBe(true);
    for (const bad of ["", "ABC", "<script>", "AB--CD-EFGHIJK", "-ABCDEFGHIJK", "A".repeat(257), "ABCDE FGHIJ"]) {
      expect(looksLikeCode(bad), bad).toBe(false);
    }
    expect(looksLikeCode(normalizeCode("abcde fghij"))).toBe(true);
  });

  it("writes an invite message with the download page, link and code", () => {
    const m = inviteMessage(CODE, "Physics lab", "2026-12-16T10:00:00Z");
    expect(m).toContain('"Physics lab"');
    expect(m).toContain("https://github.com/sagar2142/ncompute-releases/releases/latest");
    expect(m).toContain(`ncompute://join/${CODE}`);
    expect(m).toContain(`Join code: ${CODE}`);
    expect(m).toMatch(/It works until /);
    expect(inviteMessage(CODE, null, "not a date")).not.toMatch(/works until/);
  });
});
