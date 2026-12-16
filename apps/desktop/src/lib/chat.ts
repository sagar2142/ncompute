import { AgentError, isDesktop, previewHeaders } from "./api";

/**
 * Chat with a shared model: the request, and reading the answer while it is generated. The
 * local agent carries it to the computer that runs the model (no port is opened here).
 */

export interface Turn {
  role: "system" | "user" | "assistant";
  content: string;
}

export interface ChatBody {
  messages: Turn[];
  temperature: number;
  max_tokens: number;
}

/** What an answer brings, piece by piece. */
export interface ChatPart {
  text?: string;
  /** Requests answered before this one; 0 once it is this one's turn. */
  waiting?: number;
  /** How it ended: "length" means it was cut at the longest allowed answer. */
  finish?: "stop" | "length";
  /** Tokens generated. */
  tokens?: number;
}

/**
 * Whole lines of a server-sent event stream, read into parts. Comment lines tell the place in
 * the queue (`: waiting 2`); everything unknown is skipped.
 */
export function readLines(lines: string): ChatPart {
  const part: ChatPart = {};
  let text = "";
  for (const raw of lines.split("\n")) {
    const line = raw.trimEnd();
    const waiting = /^: ?waiting (\d+)$/.exec(line);
    if (waiting) {
      part.waiting = Number(waiting[1]);
      continue;
    }
    if (!line.startsWith("data:")) continue;
    const data = line.slice(5).trim();
    if (!data || data === "[DONE]") continue;
    let chunk: { choices?: { delta?: { content?: unknown }; finish_reason?: unknown }[]; usage?: { completion_tokens?: unknown } };
    try { chunk = JSON.parse(data); } catch { continue; }
    const choice = chunk.choices?.[0];
    if (typeof choice?.delta?.content === "string") text += choice.delta.content;
    if (choice?.finish_reason === "stop" || choice?.finish_reason === "length") part.finish = choice.finish_reason;
    if (typeof chunk.usage?.completion_tokens === "number") part.tokens = chunk.usage.completion_tokens;
  }
  if (text) {
    part.text = text;
    part.waiting = 0;
  }
  return part;
}

let answers = 0;

/** Send a conversation; `onPart` gets the answer as it comes. Aborting `signal` ends it quietly. */
export async function sendChat(job: string, body: ChatBody, onPart: (p: ChatPart) => void, signal: AbortSignal): Promise<void> {
  if (signal.aborted) return;
  if (isDesktop) {
    const { Channel, invoke } = await import("@tauri-apps/api/core");
    const id = ++answers;
    const onLines = new Channel<string>();
    onLines.onmessage = (lines) => { if (!signal.aborted) onPart(readLines(lines)); };
    const stop = () => void invoke("chat_stop", { id });
    signal.addEventListener("abort", stop);
    try { await invoke("chat_send", { id, job, body, onLines }); }
    catch (e) {
      if (signal.aborted) return;
      const err = e as { code?: string; message?: string; status?: number };
      throw new AgentError(err.code ?? "ERROR", err.message ?? String(e), err.status);
    } finally { signal.removeEventListener("abort", stop); }
    return;
  }
  // A browser (vite dev): through the development bridge.
  try {
    const r = await fetch(`/agent/v1/jobs/${job}/service/chat`, {
      method: "POST", headers: { ...previewHeaders(), "content-type": "application/json" }, body: JSON.stringify(body), signal,
    });
    if (!r.ok || !r.body) {
      const e = (await r.json().catch(() => null)) as { code?: string; message?: string } | null;
      throw new AgentError(e?.code ?? "HTTP", e?.message ?? r.statusText, r.status);
    }
    const reader = r.body.pipeThrough(new TextDecoderStream()).getReader();
    let rest = "";
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      rest += value;
      const end = rest.lastIndexOf("\n") + 1;
      if (end > 0) onPart(readLines(rest.slice(0, end)));
      rest = rest.slice(end);
    }
  } catch (e) {
    if (signal.aborted) return;
    throw e;
  }
}
