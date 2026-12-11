// A job's log in an Output channel of its own, followed until the job ends.
import * as vscode from "vscode";
import type { Agent } from "./agent";
import { describe, type JobView, newLines, readable, shortId, TERMINAL, unwrap } from "./project";

const MAX_CHANNELS = 8;
const POLL_MS = 1000;

interface Followed { channel: vscode.OutputChannel; stop: boolean; ended: boolean; done: Promise<JobView | null>; name: string }

export class Logs implements vscode.Disposable {
  private readonly open = new Map<string, Followed>();

  constructor(private readonly agent: Agent) {}

  /** Show the job's log, following it while it runs; resolves with the job once it ended. */
  show(job: Pick<JobView, "id" | "name">, reveal = true): Promise<JobView | null> {
    let f = this.open.get(job.id);
    if (!f) {
      this.evict();
      const channel = vscode.window.createOutputChannel(`Ncompute: ${job.name} (${shortId(job.id)})`);
      const entry: Followed = { channel, stop: false, ended: false, done: Promise.resolve(null), name: job.name };
      entry.done = this.follow(job.id, entry);
      f = entry;
      this.open.set(job.id, f);
    }
    if (reveal) f.channel.show(true);
    return f.done;
  }

  /** At most MAX_CHANNELS: close the oldest log whose job has ended (or the oldest). */
  private evict() {
    if (this.open.size < MAX_CHANNELS) return;
    const oldest = [...this.open.entries()].find(([, f]) => f.ended) ?? [...this.open.entries()][0];
    if (!oldest) return;
    const [id, f] = oldest;
    f.stop = true;
    f.channel.dispose();
    this.open.delete(id);
  }

  private async follow(jobId: string, f: Followed): Promise<JobView | null> {
    let seen: string[] = [];
    let said = "";
    let failures = 0;
    while (!f.stop) {
      let job: JobView;
      try {
        job = await this.agent.request<JobView>("GET", `/v1/jobs/${jobId}`);
        failures = 0;
      } catch (e) {
        if (++failures === 5) f.channel.appendLine(`[ncompute] ${e instanceof Error ? e.message : String(e)} (still trying)`);
        await sleep(POLL_MS * Math.min(failures, 10));
        continue;
      }
      const tail = job.log_tail ?? [];
      for (const line of newLines(seen, tail)) {
        const text = readable(line);
        if (text !== null) f.channel.appendLine(text);
      }
      seen = tail;
      const done = TERMINAL.has(job.state);
      const now = describe(job, false);
      if (!done && now !== said) {
        f.channel.appendLine(`[ncompute] ${now}`);
        said = now;
      }
      if (done) {
        f.channel.appendLine(`[ncompute] ${describe(job)}`);
        const result = unwrap(job.result);
        if (job.state === "SUCCEEDED" && result !== undefined && result !== null) {
          f.channel.appendLine(`[ncompute] Result: ${JSON.stringify(result, null, 2)}`);
        }
        f.ended = true;
        return job;
      }
      await sleep(POLL_MS);
    }
    return null;
  }

  dispose() {
    for (const f of this.open.values()) {
      f.stop = true;
      f.channel.dispose();
    }
    this.open.clear();
  }
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
