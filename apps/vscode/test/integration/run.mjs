// Integration test: the extension in a real VS Code, against a real Ncompute agent.
//
//   node test/integration/run.mjs <agent.json> [path to VS Code's executable]
//
// Starts VS Code (a separate profile: its own user data and no other extensions) with this
// extension under development and a fresh workspace, runs index.cjs in its extension host and
// prints what it verified. Use an e2e agent (tests/e2e: C:\dev\ncompute-e2e\agent-a\agent.json):
// it submits real jobs to that agent's group.
import { spawn } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const extension = resolve(here, "..", "..");
const endpoint = process.argv[2];
if (!endpoint || !existsSync(endpoint)) {
  console.error("usage: node test/integration/run.mjs <agent.json> [VS Code executable]");
  process.exit(2);
}
const defaultCode = process.platform === "win32"
  ? join(process.env.LOCALAPPDATA ?? "", "Programs", "Microsoft VS Code", "Code.exe")
  : process.platform === "darwin" ? "/Applications/Visual Studio Code.app/Contents/MacOS/Electron" : "/usr/share/code/code";
const code = process.argv[3] ?? defaultCode;
if (!existsSync(join(extension, "dist", "extension.js"))) {
  console.error("build the extension first: npm run build");
  process.exit(2);
}

const root = mkdtempSync(join(tmpdir(), "nc-vscode-it-"));
const ws = join(root, "workspace");
mkdirSync(join(ws, "project", "lib"), { recursive: true });
mkdirSync(join(ws, "project", "data"), { recursive: true });
writeFileSync(join(ws, "hello.py"), [
  "import os, ncompute",
  "print('hello from', os.uname().nodename)",
  "open('out.txt', 'w').write('written by the job\\n')",
  "ncompute.result({'answer': 42})",
  "",
].join("\n"));
writeFileSync(join(ws, "project", "main.py"), [
  "import os, ncompute",
  "from lib.helper import value",
  "here = os.path.dirname(os.path.abspath(__file__))",
  "ncompute.result({'helper': value(), 'data_sent': os.path.exists(os.path.join(here, 'data')),",
  "                 'secret_sent': os.path.exists(os.path.join(here, '.env'))})",
  "",
].join("\n"));
writeFileSync(join(ws, "project", "lib", "helper.py"), "def value():\n    return 42\n");
writeFileSync(join(ws, "project", "data", "big.csv"), "a,b\n1,2\n");
writeFileSync(join(ws, "project", ".env"), "TOKEN=do-not-send\n");
const result = join(root, "result.txt");

// A clean environment: no handles to the VS Code this may be started from.
const env = Object.fromEntries(Object.entries(process.env).filter(([k]) => !/^(VSCODE_|ELECTRON_)/.test(k)));
Object.assign(env, { NC_AGENT_ENDPOINT: resolve(endpoint), NC_VSCODE_RESULT: result });
const args = [
  `--extensionDevelopmentPath=${extension}`,
  `--extensionTestsPath=${join(here, "index.cjs")}`,
  `--user-data-dir=${join(root, "user")}`,
  `--extensions-dir=${join(root, "extensions")}`,
  "--disable-extensions",
  "--disable-workspace-trust",
  "--skip-welcome",
  "--skip-release-notes",
  "--disable-telemetry",
  "--new-window",
  ws,
];
const child = spawn(code, args, { env, stdio: ["ignore", "pipe", "pipe"] });
let log = "";
child.stdout.on("data", (d) => (log += d));
child.stderr.on("data", (d) => (log += d));
const exit = await new Promise((r) => child.on("exit", r));
const text = existsSync(result) ? readFileSync(result, "utf8") : "";
console.log(text || `no result; VS Code exited with ${exit}\n${log.slice(-4000)}`);
rmSync(root, { recursive: true, force: true });
process.exit(text && !/^FAILED/m.test(text) && exit === 0 ? 0 : 1);
