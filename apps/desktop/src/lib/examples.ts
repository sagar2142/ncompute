// Reading training examples, to show what is in a file before anything starts. The job reads
// them the same way (_finetune_model.py in the Python SDK); both are tested against
// python/ncompute-sdk/tests/examples.json.

export interface Message { role: "system" | "user" | "assistant"; content: string }
export type Example = { messages: Message[] } | { text: string };
export interface Examples { examples: Example[]; problems: string[] }

export const EXAMPLE_KINDS = [".jsonl", ".json", ".csv", ".tsv", ".txt", ".md"];
const ASK = ["prompt", "instruction", "question", "input", "user", "q"];
const REPLY = ["response", "completion", "output", "answer", "assistant", "reply", "a"];
const ROLES = new Map<string, Message["role"]>([["user", "user"], ["human", "user"], ["assistant", "assistant"],
  ["gpt", "assistant"], ["bot", "assistant"], ["model", "assistant"], ["system", "system"]]);
const ASKS = /^(?:q|question|user|prompt|human)\s*:\s*(.*)$/is;
const REPLIES = /^(?:a|answer|assistant|reply|response)\s*:\s*(.*)$/is;

const words = (v: unknown): string => (typeof v === "string" ? v.trim() : typeof v === "number" ? String(v) : "");

/** One record as a conversation or a text; null when it is neither. */
export function example(record: unknown): Example | null {
  if (typeof record === "string") return record.trim() ? { text: record.trim() } : null;
  if (!record || typeof record !== "object" || Array.isArray(record)) return null;
  const r = new Map(Object.entries(record).map(([k, v]) => [k.trim().toLowerCase(), v as unknown]));
  const turns = ["messages", "conversations", "conversation"].map((k) => r.get(k)).find(Array.isArray);
  if (turns) {
    const messages: Message[] = [];
    for (const t of turns as unknown[]) {
      const turn = t && typeof t === "object" ? (t as Record<string, unknown>) : {};
      const role = ROLES.get(words(turn.role ?? turn.from).toLowerCase());
      const content = words(turn.content ?? turn.value);
      if (!role || !content) return null;
      messages.push({ role, content });
    }
    const first = messages.findIndex((m) => m.role === "user");
    return first >= 0 && messages.slice(first).some((m) => m.role === "assistant") ? { messages } : null;
  }
  const pick = (names: string[]) => names.map((k) => words(r.get(k))).find(Boolean) ?? "";
  const both = words(r.get("instruction")) && words(r.get("input"));
  const ask = both ? `${words(r.get("instruction"))}\n\n${words(r.get("input"))}` : pick(ASK);
  const reply = pick(REPLY);
  if (ask && reply) {
    const system = words(r.get("system"));
    return { messages: [...(system ? [{ role: "system" as const, content: system }] : []), { role: "user", content: ask }, { role: "assistant", content: reply }] };
  }
  const text = words(r.get("text"));
  return text && !ask && !reply ? { text } : null;
}

/** "Q: …" and "A: …" written one after another; null when the text is not that. */
function pairs(text: string): { question: string; answer: string }[] | null {
  const out: string[][] = [];
  for (const line of text.split(/\r\n|\r|\n/)) {
    const ask = ASKS.exec(line.trim());
    const last = out.at(-1);
    const reply = !ask && last?.length === 2 ? REPLIES.exec(line.trim()) : null;
    if (ask) out.push(["", ask[1]!]);
    else if (reply) last!.push(reply[1]!);
    else if (last) last[last.length - 1] += `\n${line}`;
    else if (line.trim()) return null;
  }
  return out.length ? out.map((p) => ({ question: p[1]!, answer: p[2] ?? "" })) : null;
}

/** A table's rows: fields may be quoted, and hold separators and line breaks then. */
export function tableRows(text: string, separator: string): string[][] {
  const rows: string[][] = [];
  let row: string[] = [];
  let field = "";
  let quoted = false;
  let begun = false;
  const endField = () => { row.push(field); field = ""; begun = false; };
  const endRow = () => { endField(); if (row.some((c) => c.trim())) rows.push(row); row = []; };
  for (let i = 0; i < text.length; i++) {
    const c = text[i]!;
    if (quoted) {
      if (c !== '"') field += c;
      else if (text[i + 1] === '"') { field += '"'; i++; }
      else quoted = false;
    } else if (c === '"' && !begun) { quoted = true; begun = true; }
    else if (c === separator) endField();
    else if (c === "\n" || c === "\r") { if (c === "\r" && text[i + 1] === "\n") i++; endRow(); }
    else { field += c; begun = true; }
  }
  if (field || row.length) endRow();
  return rows;
}

/** The examples of a file, and what could not be read in it. */
export function examplesOf(name: string, source: string): Examples {
  const dot = name.lastIndexOf(".");
  const kind = dot < 0 ? "" : name.slice(dot).toLowerCase();
  const text = source.replace(/^\uFEFF/, "");
  const problems: string[] = [];
  let records: [number, unknown][] = [];
  let place = "example";
  if (kind === ".jsonl") {
    place = "line";
    text.split("\n").forEach((line, i) => {
      if (!line.trim()) return;
      try { records.push([i + 1, JSON.parse(line)]); }
      catch { problems.push(`${name}, line ${i + 1}: not valid JSON`); }
    });
  } else if (kind === ".json") {
    let data: unknown;
    try { data = JSON.parse(text); }
    catch { return { examples: [], problems: [`${name}: not valid JSON`] }; }
    if (data && typeof data === "object" && !Array.isArray(data)) {
      const record = data;
      data = example(record) ? [record] : Object.values(record).find((v) => Array.isArray(v) && v.length > 0 && !!v[0] && typeof v[0] === "object" && !Array.isArray(v[0])) ?? [record];
    }
    records = Array.isArray(data) ? data.map((r, i) => [i + 1, r]) : [];
  } else if (kind === ".csv" || kind === ".tsv") {
    place = "row";
    const [first, ...rows] = tableRows(text, kind === ".tsv" ? "\t" : ",");
    let head = (first ?? []).map((c) => c.trim().toLowerCase());
    // Two columns with names of their own: the question, then the answer.
    if (head.length === 2 && !head.some((c) => c === "text" || ASK.includes(c) || REPLY.includes(c))) head = ["question", "answer"];
    records = rows.map((r, i) => [i + 2, Object.fromEntries(head.map((h, c) => [h, r[c]] as const).filter(([, v]) => v !== undefined))]);
  } else {
    const found = pairs(text);
    if (!found) return { examples: text.trim() ? [{ text: text.trim() }] : [], problems };
    records = found.map((r, i) => [i + 1, r]);
  }
  const examples: Example[] = [];
  for (const [n, record] of records) {
    const e = example(record);
    if (e) examples.push(e);
    else problems.push(`${name}, ${place} ${n}: no question and answer in it`);
  }
  return { examples, problems };
}

/** An example in one line, for the preview. */
export function oneLine(e: Example): { ask: string | null; reply: string } {
  const flat = (s: string) => s.replace(/\s+/g, " ");
  if ("text" in e) return { ask: null, reply: flat(e.text) };
  const at = e.messages.findIndex((m, i) => m.role === "assistant" && e.messages.slice(0, i).some((x) => x.role === "user"));
  return { ask: flat(e.messages.slice(0, at).filter((m) => m.role === "user").at(-1)!.content), reply: flat(e.messages[at]!.content) };
}
