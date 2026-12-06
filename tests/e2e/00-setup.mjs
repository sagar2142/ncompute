// Setup for the system tests: sign agents A and B in to the control plane (one account
// each), create a room on A, invite B, and share both devices into it. Idempotent enough to
// re-run: existing sign-ins are kept and an existing room named "e2e" is reused.
//
//   node tests/e2e/00-setup.mjs            (NC_E2E_CP_URL, default http://127.0.0.1:47700)
import { agent, A_DIR, B_DIR, holdSteady, sleep } from "./agent.mjs";

const CP = process.env.NC_E2E_CP_URL ?? "http://127.0.0.1:47700";
const A = agent(A_DIR);
const B = agent(B_DIR);

async function signIn(api, email) {
  const st = await api.get("/v1/status");
  if (st.control_plane?.signed_in_as && st.control_plane?.registered) {
    console.log(`  ${email}: already signed in`);
    return;
  }
  const req = { control_plane_url: CP, email, password: "e2e-correct-horse-battery", display_name: email.split("@")[0] };
  try {
    await api.post("/v1/account/sign-in", { ...req, create_account: true });
  } catch (e) {
    if (!String(e).includes("409")) throw e; // account exists: sign in instead
    await api.post("/v1/account/sign-in", { ...req, create_account: false });
  }
  console.log(`  ${email}: signed in`);
}

// CI VMs: a steady CPU temperature in place of the sensors they lack (NC_E2E_STEADY_CPU_C).
await holdSteady(A);
await holdSteady(B);

console.log("— sign in");
await signIn(A, "owner-a@e2e.test");
await signIn(B, "owner-b@e2e.test");

console.log("— room");
let room = (await A.get("/v1/rooms")).find((r) => r.name === "e2e");
if (!room) {
  room = await A.post("/v1/rooms", { name: "e2e" });
  const { code } = await A.post(`/v1/rooms/${room.id}/invites`);
  await B.post("/v1/rooms/join", { invite_code: code });
}
await A.post(`/v1/rooms/${room.id}/share-this-device`);
await B.post(`/v1/rooms/${room.id}/share-this-device`);
await sleep(3000);
room = (await A.get("/v1/rooms")).find((r) => r.id === room.id);
console.log(`  room ${room.name}: ${room.devices.map((d) => d.name).join(", ")}`);
if (room.devices.length < 2) throw new Error("both devices must be in the room");
