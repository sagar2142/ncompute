import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Poll, same } from "./poll";
import { setWindowVisible } from "./windowVisible";

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(1_800_000_000_000);
});
afterEach(() => {
  setWindowVisible(true);
  vi.useRealTimers();
});

/** Let answers that are ready arrive. */
const settle = () => vi.advanceTimersByTimeAsync(0);

describe("same", () => {
  it("compares JSON values by content", () => {
    expect(same({ a: [1, { b: null }] }, { a: [1, { b: null }] })).toBe(true);
    expect(same({ a: 1 }, { a: 1, b: undefined })).toBe(false);
    expect(same({ a: 1, c: 2 }, { a: 1, b: 2 })).toBe(false);
    expect(same([], {})).toBe(false);
    expect(same([1, 2], [2, 1])).toBe(false);
    expect(same(null, {})).toBe(false);
  });
});

describe("Poll", () => {
  it("asks at once, then after the shortest wait anyone wants, once for everyone", async () => {
    const ask = vi.fn(async () => 1);
    const poll = new Poll<number>();
    const stopA = poll.follow({ fn: ask, ms: 5000 }, false);
    const stopB = poll.follow({ fn: ask, ms: 2000 }, false);
    await settle();
    expect(ask).toHaveBeenCalledTimes(1);
    expect(poll.state).toEqual({ data: 1, error: null, loading: false });
    await vi.advanceTimersByTimeAsync(2000);
    expect(ask).toHaveBeenCalledTimes(2);
    stopB();
    await vi.advanceTimersByTimeAsync(4000);
    expect(ask).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(1000);
    expect(ask).toHaveBeenCalledTimes(3);
    stopA();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(ask).toHaveBeenCalledTimes(3);
  });

  it("does not redraw for an equal answer, and keeps the same object", async () => {
    const poll = new Poll<{ jobs: number[] }>();
    const changed = vi.fn();
    poll.watch(changed);
    poll.follow({ fn: async () => ({ jobs: [1, 2] }), ms: 1000 }, false);
    await settle();
    const first = poll.state.data;
    expect(changed).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(5000);
    expect(changed).toHaveBeenCalledTimes(1);
    expect(poll.state.data).toBe(first);
  });

  it("asks nothing while the window is hidden, and everything that is due when it is back", async () => {
    const ask = vi.fn(async () => 1);
    const slow = vi.fn(async () => 1);
    const hidden = new Poll<number>();
    const background = new Poll<number>();
    hidden.follow({ fn: ask, ms: 2000 }, false);
    background.follow({ fn: slow, ms: 2000, hiddenMs: 30_000 }, false);
    await settle();
    setWindowVisible(false);
    await vi.advanceTimersByTimeAsync(2000); // the question already planned
    const asked = ask.mock.calls.length;
    const askedSlow = slow.mock.calls.length;
    await vi.advanceTimersByTimeAsync(60_000);
    expect(ask).toHaveBeenCalledTimes(asked);
    expect(slow).toHaveBeenCalledTimes(askedSlow + 2);
    setWindowVisible(true);
    await settle();
    expect(ask).toHaveBeenCalledTimes(asked + 1);
  });

  it("never has two questions on their way, however slow the answer", async () => {
    let answer = (_: number) => {};
    const ask = vi.fn(() => new Promise<number>((r) => (answer = r)));
    const poll = new Poll<number>();
    poll.follow({ fn: ask, ms: 1000 }, false);
    await vi.advanceTimersByTimeAsync(10_000);
    expect(ask).toHaveBeenCalledTimes(1);
    answer(7);
    await settle();
    expect(poll.state.data).toBe(7);
    await vi.advanceTimersByTimeAsync(1000);
    expect(ask).toHaveBeenCalledTimes(2);
  });

  it("drops an answer from before a change", async () => {
    const answers: ((v: string) => void)[] = [];
    const ask = () => new Promise<string>((r) => answers.push(r));
    const poll = new Poll<string>();
    poll.follow({ fn: ask, ms: 1000 }, false);
    const refreshed = poll.ask(); // after saving something
    answers[1]!("after");
    await refreshed;
    answers[0]!("before");
    await settle();
    expect(poll.state.data).toBe("after");
  });

  it("shows an error next to the last answer, and clears it with the next one", async () => {
    let fail = false;
    const poll = new Poll<number>();
    poll.follow({ fn: async () => { if (fail) throw new Error("offline"); return 3; }, ms: 1000 }, false);
    await settle();
    fail = true;
    await vi.advanceTimersByTimeAsync(1000);
    expect(poll.state.data).toBe(3);
    expect(poll.state.error?.message).toContain("offline");
    fail = false;
    await vi.advanceTimersByTimeAsync(1000);
    expect(poll.state.error).toBeNull();
  });

  it("asks once per opening when no repeat is wanted", async () => {
    const ask = vi.fn(async () => 1);
    const poll = new Poll<number>();
    poll.follow({ fn: ask, ms: 0 }, false)();
    await settle();
    poll.follow({ fn: ask, ms: 0 }, false);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(ask).toHaveBeenCalledTimes(2);
  });
});
