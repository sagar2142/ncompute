// Scenario 24: a service job reached from another computer. A submits a small web server
// (service: port 8080, share "me", a password in its environment) pinned to B; A forwards a local port to it
// (POST /v1/jobs/{id}/service/open), which A's agent carries over the peer network to B, where
// B's agent relays it into the sandbox. Verifies: the service becomes ready; requests through
// A's local port reach it (GET, a 2 MiB body byte for byte, a POST echoed back, 8 at once); the
// forward is listed and counts its connections; closing it frees the port; "Stop and keep
// files" (POST /v1/jobs/{id}/stop) ends it as SUCCEEDED with the result it wrote on SIGTERM. B's
// owner, another member, can neither open the service from B, where it runs, nor read its password.
import { createHash } from "node:crypto";
import { connect } from "node:net";
import { A_DIR, agent, B_DIR, B_NAME, follow, shareForTest, sleep, spec, waitSchedulable } from "./agent.mjs";

const A = agent(A_DIR);
const B = agent(B_DIR);
const room = (await A.get("/v1/rooms"))[0];
const bId = room.devices.find((d) => d.name === B_NAME).id;
await shareForTest(A);
await shareForTest(B);
await sleep(5000);
await waitSchedulable(B, B_NAME);

const script = `
import hashlib, json, signal, sys, ncompute
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

BIG = bytes((i * 7) % 251 for i in range(2 * 1024 * 1024))
served = {"n": 0}

class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def send(self, body, kind="text/plain"):
        self.send_response(200)
        self.send_header("content-type", kind)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def do_GET(self):
        served["n"] += 1
        if self.path == "/big":
            self.send(BIG, "application/octet-stream")
        else:
            self.send(b"hello from the service")
    def do_POST(self):
        served["n"] += 1
        body = self.rfile.read(int(self.headers.get("content-length", "0")))
        self.send(json.dumps({"len": len(body), "sha256": hashlib.sha256(body).hexdigest()}).encode(), "application/json")
    def log_message(self, *a):
        pass

server = ThreadingHTTPServer(("127.0.0.1", 8080), Handler)

def stop(*_):
    ncompute.result({"served": served["n"], "big_sha256": hashlib.sha256(BIG).hexdigest()})
    sys.exit(0)

signal.signal(signal.SIGTERM, stop)
print("serving on 8080", flush=True)
server.serve_forever()
`;

const job = await A.post(`/v1/rooms/${room.id}/jobs`, spec("service-e2e", script, {
  service: { port: 8080, share: "me" },
  env: { SERVICE_PASSWORD: "only-for-a", COLOUR: "green" },
  placement: { prefer_device: null, avoid_devices: [], pin_device: bId },
  estimate: { class: "cpu-batch", reference_runtime_s: 60, work_units: null, long_running: true },
  max_retries: 0,
}));
console.log(`  service job ${job.id} submitted, pinned to ${B_NAME}`);

let ok = true;
const check = (cond, msg) => {
  console.log(`${cond ? "VERIFIED" : "FAILED"}: ${msg}`);
  ok &&= cond;
};

// Ready: running on B and its port accepts connections (A probes it through B).
const t0 = Date.now();
let status;
for (;;) {
  status = await A.get(`/v1/jobs/${job.id}/service`);
  if (status.ready) break;
  if (["SUCCEEDED", "FAILED", "CANCELLED"].includes(status.state)) throw new Error(`service ended: ${status.state}`);
  if (Date.now() - t0 > 180000) throw new Error(`not ready: ${status.state} ${status.reason ?? ""}`);
  await sleep(1000);
}
console.log(`  ready after ${((Date.now() - t0) / 1000).toFixed(1)}s on ${status.holder_name}`);
check(status.holder_name === B_NAME, "the service runs on B");

const fwd = await A.post(`/v1/jobs/${job.id}/service/open`, { port: 0 });
const again = await A.post(`/v1/jobs/${job.id}/service/open`, { port: 0 });
console.log(`  forwarded ${fwd.url}`);
check(fwd.port > 0 && again.port === fwd.port, "opening the forward twice returns the same local port");

const hello = await (await fetch(`${fwd.url}/`)).text();
check(hello === "hello from the service", "a GET through A's local port reaches the service on B");

const want = createHash("sha256");
want.update(Buffer.from(Array.from({ length: 2 * 1024 * 1024 }, (_, i) => (i * 7) % 251)));
const wantSha = want.digest("hex");
const big = Buffer.from(await (await fetch(`${fwd.url}/big`)).arrayBuffer());
check(big.length === 2 * 1024 * 1024 && createHash("sha256").update(big).digest("hex") === wantSha, "a 2 MiB body arrives byte for byte");

const payload = Buffer.alloc(512 * 1024, 0x5a);
const echoed = await (await fetch(`${fwd.url}/echo`, { method: "POST", body: payload })).json();
check(echoed.len === payload.length && echoed.sha256 === createHash("sha256").update(payload).digest("hex"), "a 512 KiB POST body reaches the service intact");

const many = await Promise.all(Array.from({ length: 8 }, () => fetch(`${fwd.url}/`).then((r) => r.text())));
check(many.every((t) => t === "hello from the service"), "8 connections at once are all served");

// The service is A's alone, also on the computer that runs it.
const fromB = await B.get(`/v1/jobs/${job.id}/service`);
console.log(`  from B: ready ${fromB.ready}, ${fromB.reason}`);
check(!fromB.ready && /may not connect/.test(fromB.reason ?? ""), "B's app may not open A's service, although it runs on B");
const opened = await B.post(`/v1/jobs/${job.id}/service/open`, { port: 0 });
const answer = await fetch(`${opened.url}/`).then((r) => r.text(), () => null);
check(answer === null, "a port B opens for it carries nothing");
await B.del(`/v1/jobs/${job.id}/service/open`);
const seenByB = (await B.get(`/v1/jobs/${job.id}`)).spec.env;
check(seenByB.SERVICE_PASSWORD === "(hidden)" && seenByB.COLOUR === "green", "B's owner sees that there is a password, not the password");

const listed = (await A.get("/v1/services/forwards")).find((f) => f.job_id === job.id);
console.log(`  forward listed: port ${listed?.port}, ${listed?.connections} connections, last error ${listed?.last_error ?? "none"}`);
check(listed?.port === fwd.port && listed.connections >= 8, "the forward is listed with its connection count");

// A program that holds a connection open must not go on using the service after the close.
const held = connect(fwd.port, "127.0.0.1");
await new Promise((resolve) => held.once("connect", resolve));
const cut = new Promise((resolve) => { held.once("close", () => resolve(true)); held.once("error", () => {}); setTimeout(() => resolve(false), 5000); });
await sleep(1000);
await A.del(`/v1/jobs/${job.id}/service/open`);
check(await cut, "closing the forward also cuts a connection that was open");
// A new connection (fetch could reuse a kept-alive one).
const refused = await new Promise((resolve) => {
  const c = connect(fwd.port, "127.0.0.1");
  c.once("connect", () => { c.destroy(); resolve(false); });
  c.once("error", () => resolve(true));
});
check(refused, "closing the forward frees the local port");

await A.post(`/v1/jobs/${job.id}/stop`, {});
const done = await follow(A, job.id, { timeoutMs: 120000 });
console.log(`  stopped: ${done.state}, result ${JSON.stringify(done.result)}`);
check(done.state === "SUCCEEDED", "Stop and keep files ends the service as SUCCEEDED");
check(done.result?.served >= 11 && done.result?.big_sha256 === wantSha, "the result it wrote on SIGTERM was kept");
if (!ok) process.exit(1);
