import { defineConfig, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

/**
 * Browser-only development bridge.
 *
 * In the Tauri app, the Rust side proxies to the local agent and the web frontend never
 * sees the agent token (ADR-0003). When the UI runs in a plain browser via `vite`, this
 * dev-server middleware plays that role: requests to /agent/* are forwarded to the agent
 * with the token added server-side. It exists only in `vite dev`, never in builds.
 */
function agentDevBridge(): Plugin {
  const dataDir =
    process.env.NC_AGENT_DATA_DIR ??
    (process.platform === "win32"
      ? join(process.env.LOCALAPPDATA ?? join(homedir(), "AppData", "Local"), "Ncompute", "Ncompute", "data", "agent")
      : join(homedir(), ".local", "share", "ncompute", "agent"));
  return {
    name: "nc-agent-dev-bridge",
    apply: "serve",
    configureServer(server) {
      server.middlewares.use("/agent", async (req, res) => {
        try {
          const ep = JSON.parse(readFileSync(join(dataDir, "agent.json"), "utf8")) as { port: number; token: string };
          const chunks: Buffer[] = [];
          for await (const c of req) chunks.push(c as Buffer);
          const r = await fetch(`http://127.0.0.1:${ep.port}${req.url ?? "/"}`, {
            method: req.method,
            headers: { authorization: `Bearer ${ep.token}`, "content-type": "application/json" },
            body: chunks.length ? Buffer.concat(chunks) : undefined,
          });
          res.statusCode = r.status;
          res.setHeader("content-type", r.headers.get("content-type") ?? "application/json");
          res.end(Buffer.from(await r.arrayBuffer()));
        } catch (e) {
          res.statusCode = 503;
          res.setHeader("content-type", "application/json");
          res.end(JSON.stringify({ code: "AGENT_OFFLINE", message: `nc-agent not reachable (${String(e)})` }));
        }
      });
    },
  };
}

export default defineConfig({
  plugins: [react(), tailwindcss(), agentDevBridge()],
  clearScreen: false,
  server: { port: 5173, strictPort: true, host: "127.0.0.1" },
  build: { target: "es2022", sourcemap: true },
});
