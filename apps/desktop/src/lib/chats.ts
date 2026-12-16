import { sendChat, type ChatPart, type Turn } from "./chat";

/**
 * The conversations of one account on this computer. They are kept in the app's own storage
 * here and nowhere else; the computer that runs the model sees a conversation only while it
 * answers. An answer goes on being written when its page is left.
 */

export interface Message {
  role: "user" | "assistant";
  content: string;
  /** An answer: the model that wrote it and the computer it ran on. */
  model?: string;
  on?: string;
  tokens?: number;
  /** Seconds from the first piece to the last. */
  seconds?: number;
  /** Ended early: by the person, or at the longest allowed answer. */
  cut?: "stopped" | "length";
  error?: string;
}

export interface Conversation {
  id: string;
  title: string;
  /** The model asked last. */
  model: string;
  messages: Message[];
  updated: number;
}

export interface ChatOptions {
  instructions: string;
  temperature: number;
  maxTokens: number;
}

export const DEFAULT_OPTIONS: ChatOptions = { instructions: "", temperature: 0.7, maxTokens: 1024 };
const MAX_CHATS = 100;
/** Characters kept in all; the oldest conversations go first. */
const MAX_SIZE = 2_000_000;

export interface Server { id: string; model: string; device: string | null }
export interface Writing {
  /** Others answered first; null while the model has not said. */
  waiting: number | null;
}
export interface ChatsState {
  list: Conversation[];
  writing: Record<string, Writing>;
  options: ChatOptions;
}

export function titleOf(text: string): string {
  const line = text.trim().split("\n")[0]!.trim();
  return line.length > 60 ? `${line.slice(0, 57).trimEnd()}…` : line || "New chat";
}

/** What the model is sent: the instructions, then every question with its answer. */
export function turnsOf(messages: Message[], instructions: string): Turn[] {
  const turns: Turn[] = instructions.trim() ? [{ role: "system", content: instructions.trim() }] : [];
  for (const m of messages) {
    if (!m.content) continue; // nothing was written before it failed or was stopped
    // Two questions in a row (the first was never answered) are one: models expect turns.
    const last = turns.at(-1);
    if (last?.role === m.role) last.content += `\n\n${m.content}`;
    else turns.push({ role: m.role, content: m.content });
  }
  return turns;
}

/** Newest first, within the limits. */
export function trim(list: Conversation[]): Conversation[] {
  const sorted = [...list].sort((a, b) => b.updated - a.updated).slice(0, MAX_CHATS);
  let size = 0;
  return sorted.filter((c, i) => {
    size += JSON.stringify(c).length;
    return i === 0 || size <= MAX_SIZE;
  });
}

type Storage = Pick<globalThis.Storage, "getItem" | "setItem">;

export class Chats {
  state: ChatsState;
  private watchers = new Set<() => void>();
  private stops = new Map<string, AbortController>();

  constructor(private key: string, private storage: Storage | null, private send = sendChat, private now = () => Date.now()) {
    const saved = this.read<{ list?: Conversation[]; options?: Partial<ChatOptions> }>() ?? {};
    const list = Array.isArray(saved.list) ? saved.list.filter((c) => typeof c?.id === "string" && Array.isArray(c.messages)) : [];
    this.state = { list: trim(list), writing: {}, options: { ...DEFAULT_OPTIONS, ...saved.options } };
  }

  watch = (f: () => void) => {
    this.watchers.add(f);
    return () => void this.watchers.delete(f);
  };

  private read<T>(): T | null {
    try { return JSON.parse(this.storage?.getItem(this.key) ?? "null") as T | null; } catch { return null; }
  }

  private save() {
    try { this.storage?.setItem(this.key, JSON.stringify({ list: this.state.list, options: this.state.options })); } catch { /* full or unavailable: kept until the app closes */ }
  }

  private set(next: Partial<ChatsState>) {
    this.state = { ...this.state, ...next };
    for (const w of [...this.watchers]) w();
  }

  private change(id: string, f: (c: Conversation) => Conversation) {
    this.set({ list: this.state.list.map((c) => (c.id === id ? f(c) : c)) });
  }

  get(id: string | null): Conversation | null {
    return this.state.list.find((c) => c.id === id) ?? null;
  }

  setOptions(options: Partial<ChatOptions>) {
    this.set({ options: { ...this.state.options, ...options } });
    this.save();
  }

  /** Ask `server`; a null `id` starts a conversation. Returns its id at once. */
  ask(id: string | null, text: string, server: Server): string {
    const content = text.trim();
    const question: Message = { role: "user", content };
    let chat = this.get(id);
    if (!chat) {
      chat = { id: crypto.randomUUID(), title: titleOf(content), model: server.model, messages: [], updated: this.now() };
    }
    const next = { ...chat, model: server.model, updated: this.now(), messages: [...chat.messages, question] };
    this.set({ list: trim([next, ...this.state.list.filter((c) => c.id !== next.id)]) });
    void this.answer(next.id, server);
    return next.id;
  }

  /** Answer the last question again, in place of the answer it has. */
  again(id: string, server: Server) {
    const chat = this.get(id);
    if (!chat || this.state.writing[id]) return;
    let end = chat.messages.length;
    while (end > 0 && chat.messages[end - 1]!.role === "assistant") end--;
    if (end === 0) return;
    this.change(id, (c) => ({ ...c, model: server.model, updated: this.now(), messages: c.messages.slice(0, end) }));
    void this.answer(id, server);
  }

  stop(id: string) {
    this.stops.get(id)?.abort();
  }

  remove(id: string) {
    this.stop(id);
    this.set({ list: this.state.list.filter((c) => c.id !== id) });
    this.save();
  }

  clear() {
    for (const c of this.state.list) this.stop(c.id);
    this.set({ list: [] });
    this.save();
  }

  private async answer(id: string, server: Server) {
    const asked = this.get(id);
    if (!asked) return;
    const { instructions, temperature, maxTokens } = this.state.options;
    const stop = new AbortController();
    this.stops.set(id, stop);
    const at = asked.messages.length;
    let answer: Message = { role: "assistant", content: "", model: server.model, ...(server.device ? { on: server.device } : {}) };
    const show = (more: Partial<Message>) => {
      answer = { ...answer, ...more };
      this.change(id, (c) => ({ ...c, messages: [...c.messages.slice(0, at), answer] }));
    };
    const waiting = (n: number | null) => this.set({ writing: { ...this.state.writing, [id]: { waiting: n } } });
    waiting(null);
    show({});
    this.save();
    let first = 0;
    let last = 0;
    const part = (p: ChatPart) => {
      if (p.waiting !== undefined && this.state.writing[id]?.waiting !== p.waiting) waiting(p.waiting);
      if (p.text) {
        last = this.now();
        first ||= last;
        show({ content: answer.content + p.text });
      }
      if (p.finish === "length") show({ cut: "length" });
      if (p.tokens !== undefined) show({ tokens: p.tokens });
    };
    try {
      await this.send(server.id, { messages: turnsOf(asked.messages, instructions), temperature, max_tokens: maxTokens }, part, stop.signal);
      if (stop.signal.aborted) show({ cut: "stopped" });
      else if (!answer.content) show({ error: "The model gave an empty answer." });
    } catch (e) {
      show({ error: e instanceof Error ? e.message : String(e) });
    }
    if (last > first) show({ seconds: (last - first) / 1000 });
    if (this.stops.get(id) === stop) this.stops.delete(id);
    const { [id]: _, ...writing } = this.state.writing;
    this.set({ writing });
    if (this.get(id)) this.save();
  }
}

const open = new Map<string, Chats>();

/** The conversations of `account` on this computer (one store for the whole app). */
export function chatsOf(account: string): Chats {
  let c = open.get(account);
  if (!c) {
    let storage: Storage | null = null;
    try { storage = window.localStorage; } catch { /* kept until the app closes */ }
    c = new Chats(`nc-chats:${account}`, storage);
    open.set(account, c);
  }
  return c;
}
