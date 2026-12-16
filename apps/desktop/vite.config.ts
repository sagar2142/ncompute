import { defineConfig, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { timingSafeEqual } from "node:crypto";

const maxBody = 16 * 1024 * 1024;

/**
 * Browser-only development bridge.
 *
 * In the Tauri app, the Rust side proxies to the local agent and the web frontend never
 * sees the agent token (ADR-0003). When the UI runs in a plain browser via `vite`, this
 * dev-server middleware can play that role when the developer supplies a preview token.
 * Tauri always uses its own proxy. The browser token is separate from the agent token.
 */
function agentDevBridge(): Plugin {
  const previewToken = Buffer.from(process.env.NC_DEV_AGENT_BRIDGE_TOKEN ?? "");
  const dataDir =
    process.env.NC_AGENT_DATA_DIR ??
    (process.platform === "win32"
      ? join(process.env.LOCALAPPDATA ?? join(homedir(), "AppData", "Local"), "Ncompute", "Ncompute", "data", "agent")
      : join(homedir(), ".local", "share", "ncompute", "agent"));
  return {
    name: "nc-agent-dev-bridge",
    apply: "serve",
    configureServer(server) {
      // The port it serves on (5173, or another one given with --port).
      const port = server.config.server.port ?? 5173;
      const allowedHosts = new Set([`127.0.0.1:${port}`, `localhost:${port}`]);
      server.middlewares.use("/agent", async (req, res) => {
        const fail = (status: number, code: string, message: string) => {
          res.statusCode = status;
          res.setHeader("content-type", "application/json");
          res.end(JSON.stringify({ code, message }));
        };
        res.setHeader("cache-control", "no-store");
        if (previewToken.length < 32) {
          fail(503, "DEV_BRIDGE_DISABLED", "Open Ncompute Desktop or configure an authenticated browser preview.");
          return;
        }
        const host = req.headers.host ?? "";
        const origin = req.headers.origin;
        if (!allowedHosts.has(host) || (origin !== undefined && origin !== `http://${host}`)) {
          fail(403, "FORBIDDEN", "This browser preview must be accessed locally.");
          return;
        }
        const header = req.headers["x-ncompute-preview-token"];
        const given = Buffer.from(typeof header === "string" ? header : "");
        if (given.length !== previewToken.length || !timingSafeEqual(given, previewToken)) {
          fail(401, "UNAUTHORIZED", "Browser preview token required.");
          return;
        }
        const route = req.url ?? "";
        const path = route.split("?", 1)[0]!;
        if (!/^\/v1\/[a-z0-9_./-]+$/i.test(path) || path.includes("..") || route.includes("#") || route.includes("\\")
          || !["GET", "POST", "PUT", "DELETE"].includes(req.method ?? "")) {
          fail(400, "INVALID", "Invalid agent request.");
          return;
        }
        try {
          const ep = JSON.parse(readFileSync(join(dataDir, "agent.json"), "utf8")) as { port: number; token: string };
          const chunks: Buffer[] = [];
          let length = 0;
          for await (const chunk of req.iterator({ destroyOnReturn: false })) {
            const buffer = chunk as Buffer;
            length += buffer.length;
            if (length > maxBody) {
              fail(413, "INVALID", "Agent request is too large.");
              req.resume();
              return;
            }
            chunks.push(buffer);
          }
          if (!Number.isInteger(ep.port) || ep.port < 1 || ep.port > 65535 || typeof ep.token !== "string") {
            fail(503, "AGENT_OFFLINE", "Invalid local agent endpoint.");
            return;
          }
          const chat = path.endsWith("/service/chat");
          const left = new AbortController();
          res.on("close", () => left.abort());
          const r = await fetch(`http://127.0.0.1:${ep.port}${route}`, {
            method: req.method,
            headers: { authorization: `Bearer ${ep.token}`, "content-type": "application/json" },
            body: length ? Buffer.concat(chunks, length) : undefined,
            redirect: "error",
            signal: chat ? left.signal : AbortSignal.timeout(path === "/v1/onboard/host" ? 90_000 : 30_000),
          });
          res.statusCode = r.status;
          res.setHeader("content-type", r.headers.get("content-type") ?? "application/json");
          if (chat && r.body) {
            // A model's answer, passed on while it is generated; a page that leaves ends it.
            for await (const part of r.body) res.write(part);
            res.end();
            return;
          }
          res.end(Buffer.from(await r.arrayBuffer()));
        } catch {
          if (res.headersSent || res.destroyed) {
            res.destroy();
            return;
          }
          fail(503, "AGENT_OFFLINE", "Could not reach the local agent.");
        }
      });
    },
  };
}

export default defineConfig({
  plugins: [react(), tailwindcss(), agentDevBridge()],
  clearScreen: false,
  server: { port: 5173, strictPort: true, host: "127.0.0.1", cors: false },
  build: { target: "es2022" },
});
