import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer, type Server } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { Agent, AgentError, defaultEndpointFile } from "../src/agent";

describe("finding the app", () => {
  it("uses the same agent.json as the SDK", () => {
    expect(defaultEndpointFile({ LOCALAPPDATA: "C:\\Users\\u\\AppData\\Local" }, "win32", "C:\\Users\\u")).toBe(
      join("C:\\Users\\u\\AppData\\Local", "Ncompute", "Ncompute", "data", "agent", "agent.json"));
    expect(defaultEndpointFile({}, "darwin", "/Users/u")).toBe(join("/Users/u", "Library", "Application Support", "com.Ncompute.Ncompute", "agent", "agent.json"));
    expect(defaultEndpointFile({}, "linux", "/home/u")).toBe(join("/home/u", ".local", "share", "ncompute", "agent", "agent.json"));
    expect(defaultEndpointFile({ NC_AGENT_ENDPOINT: "/x/agent.json" }, "linux", "/home/u")).toBe("/x/agent.json");
  });
});

describe("Agent", () => {
  let server: Server;
  let dir: string;
  let seen: { auth?: string; body?: string } = {};
  beforeAll(async () => {
    dir = mkdtempSync(join(tmpdir(), "nc-agent-"));
    server = createServer((req, res) => {
      let body = "";
      req.on("data", (c) => (body += c));
      req.on("end", () => {
        seen = { auth: req.headers.authorization, body };
        if (req.url === "/v1/rooms") {
          res.writeHead(200, { "content-type": "application/json" }).end('[{"id":"g","name":"Lab"}]');
        } else if (req.url === "/v1/jobs/x/cancel") {
          res.writeHead(204).end();
        } else {
          res.writeHead(400, { "content-type": "application/json" }).end('{"code":"INVALID","message":"That job does not serve a port."}');
        }
      });
    });
    await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
    const port = (server.address() as { port: number }).port;
    writeFileSync(join(dir, "agent.json"), JSON.stringify({ port, token: "secret-token" }));
  });
  afterAll(() => {
    server.close();
    rmSync(dir, { recursive: true, force: true });
  });

  it("calls the API with the app's token", async () => {
    const a = new Agent(() => join(dir, "agent.json"));
    expect(await a.request("GET", "/v1/rooms")).toEqual([{ id: "g", name: "Lab" }]);
    expect(seen.auth).toBe("Bearer secret-token");
    expect(await a.request("POST", "/v1/jobs/x/cancel", {})).toBeNull();
    expect(seen.body).toBe("{}");
  });

  it("passes on the app's message when it refuses", async () => {
    const a = new Agent(() => join(dir, "agent.json"));
    const e = (await a.request("POST", "/v1/jobs/y/service/open", { port: 0 }).catch((x: unknown) => x)) as AgentError;
    expect(e).toBeInstanceOf(AgentError);
    expect(e.message).toBe("That job does not serve a port.");
    expect(e.status).toBe(400);
    expect(e.code).toBe("INVALID");
  });

  it("says when the app is not running", async () => {
    const missing = new Agent(() => join(dir, "nope.json"));
    await expect(missing.request("GET", "/v1/rooms")).rejects.toMatchObject({ code: "NOT_RUNNING" });
    writeFileSync(join(dir, "closed.json"), JSON.stringify({ port: 1, token: "t" }));
    const closed = new Agent(() => join(dir, "closed.json"), 2000);
    await expect(closed.request("GET", "/v1/rooms")).rejects.toMatchObject({ code: "NOT_RUNNING" });
  });
});
