// The Ncompute app's local agent API, as the Python SDK reaches it: the agent listens on
// 127.0.0.1 and writes its port and a per-start token to agent.json in its data folder, which
// only the signed-in user can read. Nothing leaves this computer except through the agent.
import { readFile } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";

export class AgentError extends Error {
  constructor(message: string, readonly code = "ERROR", readonly status?: number) {
    super(message);
  }
}

/** Where the app's agent writes agent.json (the same places as the SDK's default_endpoint_file). */
export function defaultEndpointFile(env: NodeJS.ProcessEnv = process.env, platform = process.platform, home = homedir()): string {
  if (env.NC_AGENT_ENDPOINT) return env.NC_AGENT_ENDPOINT;
  if (platform === "win32") {
    return join(env.LOCALAPPDATA || join(home, "AppData", "Local"), "Ncompute", "Ncompute", "data", "agent", "agent.json");
  }
  if (platform === "darwin") return join(home, "Library", "Application Support", "com.Ncompute.Ncompute", "agent", "agent.json");
  return join(env.XDG_DATA_HOME || join(home, ".local", "share"), "ncompute", "agent", "agent.json");
}

interface Endpoint { base: string; token: string }

export class Agent {
  constructor(private readonly endpointFile: () => string, private readonly timeoutMs = 30000) {}

  /** Read agent.json on every call: the app writes a new port and token each time it starts. */
  private async endpoint(): Promise<Endpoint> {
    const path = this.endpointFile();
    let text: string;
    try {
      text = await readFile(path, "utf8");
    } catch {
      throw new AgentError("The Ncompute app does not seem to be running on this computer. Open it and try again.", "NOT_RUNNING");
    }
    let info: { port?: unknown; token?: unknown };
    try {
      info = JSON.parse(text);
    } catch {
      throw new AgentError(`${path} is not valid: restart the Ncompute app.`, "NOT_RUNNING");
    }
    const port = Number(info.port);
    if (!Number.isInteger(port) || port <= 0 || port >= 65536 || typeof info.token !== "string") {
      throw new AgentError(`${path} is not valid: restart the Ncompute app.`, "NOT_RUNNING");
    }
    return { base: `http://127.0.0.1:${port}`, token: info.token };
  }

  async request<T = unknown>(method: string, path: string, body?: unknown): Promise<T> {
    const { base, token } = await this.endpoint();
    let r: Response;
    try {
      r = await fetch(base + path, {
        method,
        headers: { authorization: `Bearer ${token}`, ...(body === undefined ? {} : { "content-type": "application/json" }) },
        body: body === undefined ? undefined : JSON.stringify(body),
        signal: AbortSignal.timeout(this.timeoutMs),
      });
    } catch (e) {
      const why = e instanceof Error && e.name === "TimeoutError" ? "it did not answer" : "it may have closed";
      throw new AgentError(`Could not reach the Ncompute app (${why}). Is it still running?`, "NOT_RUNNING");
    }
    const text = await r.text();
    if (!r.ok) {
      let err: { message?: string; code?: string } = {};
      try {
        err = JSON.parse(text);
      } catch {
        /* not JSON */
      }
      throw new AgentError(err.message || `${r.status} ${r.statusText}`, err.code ?? "HTTP", r.status);
    }
    return (text ? JSON.parse(text) : null) as T;
  }
}
