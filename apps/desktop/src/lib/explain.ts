/**
 * Plain-language "Why is my job waiting?".
 *
 * The scheduler (crates/nc-scheduler) records a technical summary such as
 *   `no eligible device among 2: laptop-a (offline); desk (health THROTTLING; on battery; owner disallows)`
 * This module turns it into one sentence per computer plus who can fix it. Unknown reasons pass through unchanged,
 * so a new scheduler message is never hidden.
 */

/** Who can unblock: the person submitting, the computer's owner, or nobody (it clears by itself). */
export type Fixer = "you" | "owner" | "wait";

export interface Reason {
  text: string;
  fix: string | null;
  who: Fixer;
}

export interface DeviceReasons {
  name: string;
  reasons: Reason[];
}

export interface WaitingExplanation {
  headline: string;
  devices: DeviceReasons[];
  /** Computers left out of the scheduler's summary ("3 more"). */
  more: number;
  /** The scheduler's own words, for the details toggle. */
  raw: string;
}

const GiB = 1024 ** 3;
const gib = (b: string) => `${(Number(b) / GiB).toFixed(1)} GB`;
const cores = (m: string) => `${(Number(m) / 1000).toFixed(1)}`;

type Rule = [RegExp, (m: RegExpMatchArray) => Reason];

const RULES: Rule[] = [
  [/^offline$/, () => ({ text: "is offline", fix: "Ask its owner to open Ncompute on it.", who: "owner" })],
  [/^excluded after a previous rejection or failure$/, () => ({ text: "failed this job before, so it is skipped", fix: "Rerun the job to give it another try.", who: "you" })],
  [/^not one of the computers chosen for this job$/, () => ({ text: "is not one of the computers chosen for this job", fix: "Rerun the job and tick it under Computers, or choose Any computer.", who: "you" })],
  // A group host older than the app keeps a job on its chosen computers by avoiding the others.
  [/^avoided by submitter$/, () => ({ text: "is not one of the computers chosen for this job", fix: "Rerun the job and tick it under Computers, or choose Any computer.", who: "you" })],
  [/^job is pinned to another device$/, () => ({ text: "is not the computer chosen for this job", fix: "Rerun the job and tick it under Computers, or choose Any computer.", who: "you" })],
  [/^LOCAL mode: not the submitting device$/, () => ({ text: "is not your computer, and the job is set to run only on yours", fix: "Rerun the job with Any computer under Computers.", who: "you" })],
  [/^REMOTE mode: submitting device excluded$/, () => ({ text: "is your own computer, and the job is set to run only on others", fix: "Rerun the job with Any computer under Computers.", who: "you" })],
  [/^(owner has sharing disabled|sharing is disabled by the owner)$/, () => ({ text: "has sharing paused", fix: "Its owner can turn sharing on from the top bar.", who: "owner" })],
  [/^outside the owner's availability window$/, () => ({ text: "is outside the hours its owner shares", fix: "It starts by itself when the sharing window opens.", who: "wait" })],
  [/^image (.+) not in owner allow-list$/, () => ({ text: "does not allow this job environment", fix: "Its owner can allow it under This PC → Sharing.", who: "owner" })],
  [/^the verified PyTorch environment is not ready$/, () => ({ text: "does not have the PyTorch environment yet", fix: "Import the PyTorch archive on it (This PC → Engine), or wait for a group member to share it.", who: "owner" })],
  [/^owner does not allow network access$/, () => ({ text: "does not allow jobs with internet access", fix: "Turn off network access for the job if it does not need it.", who: "you" })],
  [/^owner does not allow GPU workloads$/, () => ({ text: "does not share its graphics card", fix: "Its owner can turn on GPU sharing under This PC → Sharing.", who: "owner" })],
  [/^sandbox runtime \(Docker\) unavailable$/, () => ({ text: "has its job engine stopped", fix: "Its owner can start it under This PC → Engine.", who: "owner" })],
  [/^update this computer to use job workspaces$/, () => ({ text: "runs an older Ncompute that cannot open project folders", fix: "Its owner can update under Settings → About & updates.", who: "owner" })],
  [/^(health admission closed|health (CRITICAL|UNAVAILABLE))$/, () => ({ text: "is protecting its hardware (too hot or sensors unavailable)", fix: "It accepts work again once it cools down.", who: "wait" })],
  [/^health THROTTLING$/, () => ({ text: "is slowing itself down to stay cool", fix: "It accepts work again once it cools down.", who: "wait" })],
  [/^health (\w+)$/, (m) => ({ text: `is not accepting work (${m[1]!.toLowerCase()})`, fix: null, who: "wait" })],
  [/^health admits only checkpointable or short \(< (\d+) min\) jobs right now$/, (m) => ({ text: `only takes checkpoint-capable jobs or ones under ${m[1]} minutes right now, to protect its hardware`, fix: `Enable checkpoints for the job, or give it an expected time under ${m[1]} minutes.`, who: "you" })],
  [/^health admits only checkpointable jobs right now$/, () => ({ text: "cannot read its processor temperature, so it only takes checkpoint-capable jobs", fix: "Enable checkpoints for the job.", who: "you" })],
  [/^WARM device admits only checkpointable or short/, () => ({ text: "is warm, so it only takes short or checkpoint-capable jobs", fix: "Enable checkpoints for the job, or wait for it to cool.", who: "wait" })],
  [/^owner is using a full-screen app \(game mode\)$/, () => ({ text: "has a game or other full-screen app open (game mode)", fix: "It takes work again when the full-screen app closes.", who: "wait" })],
  [/^owner is using this computer$/, () => ({ text: "is in use by its owner right now", fix: "It takes work again when its owner is done.", who: "wait" })],
  [/^on battery; owner disallows$/, () => ({ text: "is running on battery", fix: "It accepts work again when plugged in.", who: "wait" })],
  [/^reliability (\d+)% below 50% floor$/, (m) => ({ text: `dropped too many jobs recently (${m[1]}% completed)`, fix: "It is used again after it completes work reliably.", who: "wait" })],
  [/^thermal headroom ([\d.]+) °C < ([\d.]+) °C to critical$/, (m) => ({ text: `is ${m[1]} °C from its temperature limit`, fix: "It accepts work again once it cools down.", who: "wait" })],
  [/^cpu: requested (\d+)m > schedulable (\d+)m$/, (m) => ({ text: `has ${cores(m[2]!)} free processor cores, the job asks for ${cores(m[1]!)}`, fix: "Ask for fewer cores, or wait for other jobs to finish.", who: "you" })],
  [/^memory: requested (\d+) B > schedulable (\d+) B$/, (m) => ({ text: `has ${gib(m[2]!)} of memory free, the job asks for ${gib(m[1]!)}`, fix: "Ask for less memory, or wait for other jobs to finish.", who: "you" })],
  [/^storage: requested (\d+) B > schedulable (\d+) B$/, (m) => ({ text: `has ${gib(m[2]!)} of disk shared, the job asks for ${gib(m[1]!)}`, fix: "Its owner can share more disk space.", who: "owner" })],
  [/^no GPU on device$/, () => ({ text: "has no NVIDIA graphics card", fix: null, who: "wait" })],
  [/^gpu\d+ not shared by owner$/, () => ({ text: "does not share its graphics card", fix: "Its owner can turn on GPU sharing under This PC → Sharing.", who: "owner" })],
  [/^gpu\d+ slot busy$/, () => ({ text: "has its graphics card busy with another job", fix: "It starts when that job finishes.", who: "wait" })],
  [/^gpu\d+ compute capability too low or unknown$/, () => ({ text: "has a graphics card that is too old for this job", fix: null, who: "wait" })],
  [/^gpu\d+ CUDA driver too old or unknown$/, () => ({ text: "needs a newer NVIDIA driver", fix: "Its owner can update the NVIDIA driver.", who: "owner" })],
  [/^gpu\d+ VRAM: requested (\d+) B > schedulable (\d+) B$/, (m) => ({ text: `has ${gib(m[2]!)} of graphics memory free, the job asks for ${gib(m[1]!)}`, fix: "Lower the job's graphics memory, or wait for other jobs to finish.", who: "you" })],
];

export function explainReason(raw: string): Reason {
  const r = raw.trim();
  for (const [re, f] of RULES) {
    const m = r.match(re);
    if (m) return f(m);
  }
  return { text: r, fix: null, who: "wait" };
}

/** Split on `sep` only outside parentheses, so device names and reasons with brackets stay whole. */
function splitTop(s: string, sep: string): string[] {
  const out: string[] = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < s.length; i++) {
    const c = s[i];
    if (c === "(") depth++;
    else if (c === ")") depth = Math.max(0, depth - 1);
    else if (depth === 0 && s.startsWith(sep, i)) {
      out.push(s.slice(start, i));
      start = i + sep.length;
      i += sep.length - 1;
    }
  }
  out.push(s.slice(start));
  return out.map((x) => x.trim()).filter(Boolean);
}

/** Index of the "(" that closes at the entry's final ")", or -1. */
function matchingOpen(s: string): number {
  if (!s.endsWith(")")) return -1;
  let depth = 0;
  for (let i = s.length - 1; i >= 0; i--) {
    if (s[i] === ")") depth++;
    else if (s[i] === "(" && --depth === 0) return i;
  }
  return -1;
}

/** Reasons are joined with "; " but one reason ("on battery; owner disallows") contains it too. */
function splitReasons(inner: string): string[] {
  const parts = inner.split("; ");
  const out: string[] = [];
  for (const p of parts) {
    if (p === "owner disallows" && out.at(-1) === "on battery") out[out.length - 1] = "on battery; owner disallows";
    else out.push(p);
  }
  return out;
}

const NO_DEVICE = /^no eligible device among (\d+)(?::\s*(.*))?$/s;

export function explainWaiting(raw: string): WaitingExplanation {
  const m = raw.trim().match(NO_DEVICE);
  if (!m) {
    if (raw.startsWith("lease expired")) {
      return { headline: "The computer running this job stopped answering. Ncompute is moving it to another one, from its last checkpoint if it has one.", devices: [], more: 0, raw };
    }
    return { headline: raw, devices: [], more: 0, raw };
  }
  const total = Number(m[1]);
  if (total === 0 || !m[2]) {
    return { headline: "No computer in this group is shared yet. Turn on sharing here, or invite another computer.", devices: [], more: 0, raw };
  }
  const devices: DeviceReasons[] = [];
  let more = 0;
  for (const entry of splitTop(m[2], "; ")) {
    const extra = entry.match(/^(\d+) more$/);
    if (extra) {
      more = Number(extra[1]);
      continue;
    }
    const open = matchingOpen(entry);
    if (open <= 0 || entry[open - 1] !== " ") {
      devices.push({ name: entry, reasons: [] });
      continue;
    }
    devices.push({ name: entry.slice(0, open - 1), reasons: splitReasons(entry.slice(open + 1, -1)).map(explainReason) });
  }
  const all = devices.flatMap((d) => d.reasons);
  const offline = devices.length > 0 && devices.every((d) => d.reasons.some((r) => r.text === "is offline"));
  const headline = offline
    ? "Every computer that could run this job is offline."
    : all.length > 0 && all.every((r) => r.who === "wait")
      ? "No computer can take this job right now. It starts by itself when one can."
      : all.some((r) => r.who === "you")
        ? "No computer can take this job as it is set up. A change to the job may help."
        : "No computer can take this job right now. Their owners can change that.";
  return { headline, devices, more, raw };
}
