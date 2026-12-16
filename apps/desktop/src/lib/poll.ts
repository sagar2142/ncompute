import { useCallback, useEffect, useRef, useSyncExternalStore } from "react";
import { AgentError } from "./api";
import { onWindowVisible, windowVisible } from "./windowVisible";

/**
 * Repeated reads of the local agent, made cheap:
 * - the same question asked by several parts of the screen is one request (give it a `key`);
 * - a page opened again shows the last answer at once and refreshes it;
 * - nothing is asked while the window is minimized or in the tray, and everything on screen is
 *   asked again the moment it comes back;
 * - an answer equal to the last one does not redraw anything;
 * - a slow answer is waited for: requests never pile up.
 * Errors are surfaced, never hidden behind old data presented as new.
 */

export interface PollState<T> {
  data: T | null;
  error: AgentError | null;
  loading: boolean;
}

interface Follower<T> {
  fn: () => Promise<T>;
  /** Time between an answer and the next question; 0 asks once. */
  ms: number;
  /** The same while the window is hidden; by default nothing is asked then. */
  hiddenMs?: number;
}

/** Same JSON value? Used to keep the previous object, so React has nothing to redraw. */
export function same(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  const ka = Object.keys(a);
  if (ka.length !== Object.keys(b).length) return false;
  return ka.every((k) => Object.hasOwn(b, k) && same((a as Record<string, unknown>)[k], (b as Record<string, unknown>)[k]));
}

const START = { data: null, error: null, loading: true };

export class Poll<T> {
  state: PollState<T> = START;
  private followers = new Set<Follower<T>>();
  private watchers = new Set<() => void>();
  private timer: ReturnType<typeof setTimeout> | undefined;
  private round = 0;
  private busy = false;
  private answeredAt = 0;
  private offVisible: (() => void) | undefined;

  watch = (changed: () => void) => {
    this.watchers.add(changed);
    return () => void this.watchers.delete(changed);
  };

  get followed(): boolean {
    return this.followers.size > 0;
  }

  /** Keep asking until the returned function is called. `again`: the question changed, the last answer does not count. */
  follow(f: Follower<T>, again: boolean): () => void {
    this.followers.add(f);
    this.offVisible ??= onWindowVisible(() => this.plan());
    if (again || f.ms === 0) void this.ask(f.fn);
    else this.plan();
    return () => {
      this.followers.delete(f);
      if (this.followers.size > 0) return this.plan();
      clearTimeout(this.timer);
      this.offVisible?.();
      this.offVisible = undefined;
    };
  }

  /** Ask now. An answer still on its way to an earlier question is dropped: it may predate a change. */
  ask = async (fn?: () => Promise<T>): Promise<void> => {
    const question = fn ?? [...this.followers].at(-1)?.fn;
    if (!question) return;
    clearTimeout(this.timer);
    const round = ++this.round;
    this.busy = true;
    let next: PollState<T>;
    try {
      const data = await question();
      next = { data: same(this.state.data, data) ? this.state.data : data, error: null, loading: false };
    } catch (e) {
      const error = e instanceof AgentError ? e : new AgentError("ERROR", String(e));
      next = { data: this.state.data, error: this.state.error?.code === error.code && this.state.error.message === error.message ? this.state.error : error, loading: false };
    }
    if (round !== this.round) return;
    this.busy = false;
    this.answeredAt = Date.now();
    const s = this.state;
    if (s.data !== next.data || s.error !== next.error || s.loading !== next.loading) {
      this.state = next;
      for (const w of [...this.watchers]) w();
    }
    this.plan();
  };

  /** The next question, after the shortest wait any follower wants; none while the window is hidden. */
  private plan() {
    clearTimeout(this.timer);
    if (this.busy || this.followers.size === 0) return;
    if (this.answeredAt === 0) return void this.ask();
    const seen = windowVisible();
    const waits = [...this.followers].map((f) => (seen ? f.ms : (f.hiddenMs ?? 0))).filter((ms) => ms > 0);
    if (waits.length === 0) return;
    this.timer = setTimeout(() => void this.ask(), Math.max(0, this.answeredAt + Math.min(...waits) - Date.now()));
  }
}

/** Polls several parts of the app share, by question. Unused ones keep their last answer for when a page is opened again. */
const shared = new Map<string, Poll<unknown>>();
const KEEP = 60;

function sharedPoll<T>(key: string): Poll<T> {
  let p = shared.get(key);
  if (p) {
    shared.delete(key);
  } else {
    p = new Poll<unknown>();
    for (const [k, old] of shared) {
      if (shared.size < KEEP) break;
      if (!old.followed) shared.delete(k);
    }
  }
  shared.set(key, p);
  return p as Poll<T>;
}

/** Another account or group host: the answers kept for pages that are not open are not theirs. */
export function forgetPolls() {
  for (const [key, p] of shared) {
    if (p.followed) void p.ask();
    else shared.delete(key);
  }
}

/**
 * Poll an endpoint every `ms` (0: ask once). `key` names the question when other parts of the app
 * ask it too; `deps` are part of it.
 */
export function usePoll<T>(fn: () => Promise<T>, ms: number, deps: unknown[] = [], key?: string, hiddenMs?: number) {
  const latest = useRef(fn);
  latest.current = fn;
  const own = useRef<Poll<T> | null>(null);
  const id = key === undefined ? undefined : `${key} ${JSON.stringify(deps)}`;
  const held = useRef<{ id: string; poll: Poll<T> } | null>(null);
  if (id !== undefined && held.current?.id !== id) held.current = { id, poll: sharedPoll<T>(id) };
  const poll = id === undefined ? (own.current ??= new Poll<T>()) : held.current!.poll;
  const state = useSyncExternalStore(poll.watch, () => poll.state);
  // A question of this component only starts over when its deps change; a shared one has another id.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  useEffect(() => poll.follow({ ms, hiddenMs, fn: () => latest.current() }, id === undefined), [poll, ms, hiddenMs, ...(id === undefined ? deps : [])]);
  const refresh = useCallback(() => poll.ask(() => latest.current()), [poll]);
  return { ...state, refresh };
}
