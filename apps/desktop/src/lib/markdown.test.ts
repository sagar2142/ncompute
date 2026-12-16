import { describe, expect, it } from "vitest";
import { inline, markdown, type Block } from "./markdown";

const text = (s: string) => [{ t: "text", text: s }];

describe("markdown in answers", () => {
  it("reads marks inside a line", () => {
    expect(inline("Use **bold**, *soft* and `a*b`.")).toEqual([
      { t: "text", text: "Use " }, { t: "strong", children: text("bold") }, { t: "text", text: ", " }, { t: "em", children: text("soft") },
      { t: "text", text: " and " }, { t: "code", text: "a*b" }, { t: "text", text: "." },
    ]);
    expect(inline("snake_case_name and 2 * 3 * 4")).toEqual(text("snake_case_name and 2 * 3 * 4"));
    expect(inline("**not closed yet")).toEqual(text("**not closed yet"));
    expect(inline("\\*kept\\*")).toEqual(text("*kept*"));
  });

  it("keeps links to web pages only", () => {
    expect(inline("[docs](https://example.org/a)")).toEqual([{ t: "link", text: "docs", href: "https://example.org/a" }]);
    expect(inline("[x](javascript:alert(1))")).toEqual(text("[x](javascript:alert(1))"));
    expect(inline("<img src=x onerror=alert(1)>")).toEqual(text("<img src=x onerror=alert(1)>"));
  });

  it("reads code blocks, also one still being written", () => {
    expect(markdown("Run:\n```python\nfor x in y:\n    print(x)\n```\nDone")).toEqual([
      { t: "p", children: text("Run:") }, { t: "code", lang: "python", text: "for x in y:\n    print(x)" }, { t: "p", children: text("Done") },
    ]);
    expect(markdown("```js\nlet a = 1;\n# not a heading")).toEqual([{ t: "code", lang: "js", text: "let a = 1;\n# not a heading" }]);
  });

  it("reads lists with lists and code inside", () => {
    const [list, after] = markdown("1. First\n   - a\n   - b\n2. Second\n   ```\n   x\n   ```\n\nAfter") as [Extract<Block, { t: "list" }>, Block];
    expect(list.ordered && list.start === 1).toBe(true);
    expect(list.items.map((i) => i.children)).toEqual([text("First"), text("Second")]);
    expect(list.items[0]!.sub).toEqual([{ t: "list", ordered: false, start: 1, items: [{ children: text("a"), sub: [] }, { children: text("b"), sub: [] }] }]);
    expect(list.items[1]!.sub).toEqual([{ t: "code", lang: "", text: "x" }]);
    expect(after).toEqual({ t: "p", children: text("After") });
  });

  it("keeps one list when its items stand apart, and continues its numbers", () => {
    const loose = markdown("- a\n\n- b\n\n- c");
    expect(loose).toHaveLength(1);
    expect((loose[0] as Extract<Block, { t: "list" }>).items).toHaveLength(3);
    expect(markdown("3. c\n4. d")[0]).toMatchObject({ ordered: true, start: 3 });
    expect(markdown("In\n2024. was a year")).toHaveLength(1);
  });

  it("reads headings, rules, quotes and tables", () => {
    expect(markdown("## Title\n\n---\n> said\n> twice")).toEqual([
      { t: "h", level: 2, children: text("Title") }, { t: "hr" }, { t: "quote", children: [{ t: "p", children: text("said\ntwice") }] },
    ]);
    expect(markdown("| a | b |\n|---|:-:|\n| 1 | 2 |\n")).toEqual([
      { t: "table", head: [text("a"), text("b")], rows: [[text("1"), text("2")]] },
    ]);
  });

  it("ends for any text", () => {
    const odd = ["", "\n\n", "```", "- ", "1.", "|", "|-|", "> ", "*", "**", "`", "[", "- a\n\n  ", "- a\n\n\n- b", "  - a\n- b\n    - c\n  d"];
    for (const s of odd) expect(Array.isArray(markdown(s)), JSON.stringify(s)).toBe(true);
    const all = "1. *a*\n   - `b`\n\n```x\ny\n```\n| a |\n|--|\n> q";
    for (let i = 0; i <= all.length; i++) markdown(all.slice(0, i));
  });
});
