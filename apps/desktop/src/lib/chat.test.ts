import { describe, expect, it } from "vitest";
import { readLines, type ChatBody, type ChatPart } from "./chat";
import { Chats, titleOf, trim, turnsOf, type Conversation } from "./chats";

const chunk = (content: string, more = {}) => `data: ${JSON.stringify({ choices: [{ index: 0, delta: { content }, finish_reason: null }], ...more })}\n\n`;

describe("reading an answer", () => {
  it("joins the pieces of several events", () => {
    expect(readLines(chunk("Par") + chunk("is €"))).toEqual({ text: "Paris €", waiting: 0 });
  });
  it("tells the place in the queue, the end and the tokens", () => {
    expect(readLines(": waiting 2\n\n")).toEqual({ waiting: 2 });
    expect(readLines(`data: ${JSON.stringify({ choices: [{ delta: {}, finish_reason: "length" }], usage: { completion_tokens: 12 } })}\n\ndata: [DONE]\n\n`))
      .toEqual({ finish: "length", tokens: 12 });
  });
  it("skips what it does not know", () => {
    expect(readLines("data: {broken\n\n: keep-alive\n\nevent: x\n")).toEqual({});
  });
});

function store() {
  const kept = new Map<string, string>();
  return { getItem: (k: string) => kept.get(k) ?? null, setItem: (k: string, v: string) => void kept.set(k, v) };
}
const server = { id: "job-1", model: "acme/chat", device: "desk" };
const settle = () => new Promise((r) => setTimeout(r, 0));

/** A model answered by hand: what it was sent, and the functions to answer with. */
function model() {
  const calls: { job: string; body: ChatBody; part: (p: ChatPart) => void; end: () => void; fail: (m: string) => void }[] = [];
  const send = (job: string, body: ChatBody, part: (p: ChatPart) => void, signal: AbortSignal) =>
    new Promise<void>((end, fail) => {
      signal.addEventListener("abort", () => end());
      calls.push({ job, body, part, end, fail: (m) => fail(new Error(m)) });
    });
  return { calls, send };
}

describe("conversations", () => {
  it("writes the answer as it comes and keeps it", async () => {
    const [disk, m] = [store(), model()];
    let now = 1000;
    const chats = new Chats("k", disk, m.send, () => now);
    const id = chats.ask(null, "  What is the capital of France?\nShort please ", server);
    expect(chats.get(id)!.title).toBe("What is the capital of France?");
    expect(chats.state.writing[id]).toEqual({ waiting: null });
    m.calls[0]!.part({ waiting: 1 });
    expect(chats.state.writing[id]).toEqual({ waiting: 1 });
    m.calls[0]!.part({ text: "Par", waiting: 0 });
    now = 3000;
    m.calls[0]!.part({ text: "is", waiting: 0 });
    m.calls[0]!.part({ finish: "stop", tokens: 2 });
    m.calls[0]!.end();
    await settle();
    expect(chats.state.writing).toEqual({});
    expect(chats.get(id)!.messages.at(-1)).toEqual({ role: "assistant", content: "Paris", model: "acme/chat", on: "desk", tokens: 2, seconds: 2 });
    expect(new Chats("k", disk, m.send).get(id)!.messages).toHaveLength(2);

    chats.setOptions({ instructions: "Be brief.", temperature: 0.2 });
    chats.ask(id, "And Spain?", server);
    expect(m.calls[1]!.body).toEqual({
      messages: [{ role: "system", content: "Be brief." }, { role: "user", content: "What is the capital of France?\nShort please" },
        { role: "assistant", content: "Paris" }, { role: "user", content: "And Spain?" }],
      temperature: 0.2, max_tokens: 1024,
    });
  });

  it("keeps what was written when it is stopped or fails, and can ask again", async () => {
    const m = model();
    const chats = new Chats("k", store(), m.send);
    const id = chats.ask(null, "Tell me a story", server);
    m.calls[0]!.part({ text: "Once" });
    chats.stop(id);
    await settle();
    expect(chats.get(id)!.messages.at(-1)).toMatchObject({ content: "Once", cut: "stopped" });

    chats.again(id, { ...server, model: "acme/other" });
    expect(chats.get(id)!.messages).toHaveLength(2);
    expect(m.calls[1]!.body.messages).toEqual([{ role: "user", content: "Tell me a story" }]);
    m.calls[1]!.fail("the service is not running any more");
    await settle();
    expect(chats.get(id)!.messages.at(-1)).toMatchObject({ content: "", model: "acme/other", error: "the service is not running any more" });
    expect(chats.state.writing).toEqual({});
  });

  it("removes a conversation while its answer is written", async () => {
    const [disk, m] = [store(), model()];
    const chats = new Chats("k", disk, m.send);
    const id = chats.ask(null, "Hi", server);
    chats.remove(id);
    m.calls[0]!.part({ text: "late" });
    await settle();
    expect(chats.state).toMatchObject({ list: [], writing: {} });
    expect(new Chats("k", disk, m.send).state.list).toEqual([]);
  });

  it("sends turns only, with unanswered questions joined", () => {
    expect(turnsOf([{ role: "user", content: "a" }, { role: "assistant", content: "", error: "x" }, { role: "user", content: "b" }], " "))
      .toEqual([{ role: "user", content: "a\n\nb" }]);
  });

  it("starts empty from damaged storage and drops the oldest when full", () => {
    const disk = store();
    disk.setItem("k", "{oops");
    expect(new Chats("k", disk, model().send).state.list).toEqual([]);
    const chat = (n: number, size: number): Conversation => ({ id: `${n}`, title: "", model: "", updated: n, messages: [{ role: "user", content: "x".repeat(size) }] });
    expect(trim([chat(1, 1_500_000), chat(3, 10), chat(2, 900_000)]).map((c) => c.id)).toEqual(["3", "2"]);
    expect(trim([chat(1, 3_000_000)])).toHaveLength(1);
    expect(titleOf("x".repeat(80))).toHaveLength(58);
  });
});
