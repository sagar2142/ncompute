import { describe, expect, it } from "vitest";
import cases from "../../../../python/ncompute-sdk/tests/examples.json";
import { examplesOf, oneLine, tableRows } from "./examples";

describe("training examples", () => {
  // The job reads the same cases with the same results (test_finetune.py).
  it.each(cases)("reads $file: $why", ({ file, text, examples, problems }) => {
    expect(examplesOf(file, text)).toEqual({ examples, problems });
  });

  it("shows an example in one line", () => {
    const [first, second] = examplesOf("c.jsonl", cases[1]!.text).examples;
    expect(oneLine(first!)).toEqual({ ask: "1+1?", reply: "2" });
    expect(oneLine(second!)).toEqual({ ask: "Hey", reply: "Hi" });
    expect(oneLine({ text: "a\n\n b" })).toEqual({ ask: null, reply: "a b" });
  });

  it("splits tables", () => {
    expect(tableRows('a,"b ""c"", d"\n"x\ny",', ",")).toEqual([["a", 'b "c", d'], ["x\ny", ""]]);
    expect(tableRows("", ",")).toEqual([]);
  });
});
