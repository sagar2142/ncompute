# Runbook: what to verify before the next release

The features in `CHANGELOG.md` → Unreleased are built and pass CI, but some are not yet proven
end to end on real machines. **No release until every box below is ticked** (or the owner
decides an item can wait). Tick the box, add the date and the evidence (a log line, a number),
and update `docs/capabilities.md` in the same commit.

Status as of 2026-12-13. The first development laptop (Intel graphics, 16 GB, busy with other
programs, often on battery) could not finish the long jobs. Continue on a Windows PC with an
NVIDIA GPU (the RTX 3050 PC); the laptop can join as the second computer.

## Work for the GPU laptop (RTX 3050), in this order

The first laptop is done with what it could run. Everything below runs on the **GPU laptop**;
the first laptop is needed again only in step 5, where it joins as the second computer.

1. **Set up** (section 0): toolchain, database, build, baseline tests, Docker sees the GPU.
2. **Build the job images** with the current SDK (section 0), the CUDA image above all.
3. **One-PC checks** (section 1), plugged in:
   - shared AI model, e2e `25` (real readings this time);
   - notebook, e2e `26`;
   - the model and the notebook **on the GPU** (`--gpu`);
   - the VS Code extension in a real VS Code;
   - the whole suite, `run-all.mjs`.
4. **Real desktop app** (section 3): build, install on the GPU laptop, click through the new
   screens.
5. **Two-PC checks** (section 2): the GPU laptop hosts, the first laptop joins with the
   installer from step 4.
6. Update `docs/capabilities.md`, `CHANGELOG.md` and this file; tell the owner what is left.

## Rules for whoever runs this (people and coding agents)

- Do not release: no `scripts/release.ps1`, no tags, no GitHub releases.
- Work on `main`. Commit and push only when the owner asks.
- Never print, copy or commit anything under `%USERPROFILE%\.ncompute\updater` (the update
  signing key) or any other key or token.
- Do not stop Docker containers or programs you did not start; ask first. Remove only the
  `nc-*` and `nc-egress-*` containers your own runs created.
- Report honestly: what passed, what failed (with its output), and anything SIMULATED.
- UI changes: no outline borders (badges, toggles, buttons, inputs), amber (not pink) for
  warnings, cards aligned.

## 0. Set up the GPU laptop (once)

Clone outside OneDrive (for example `C:\dev\ncompute`). Then, in PowerShell:

```powershell
. .\scripts\dev-env.ps1                                   # every new PowerShell window
docker compose -f deploy/compose/dev.yml up -d postgres   # ncompute-postgres on port 55432
npm ci
cargo build -j 4
pip install -e "python/ncompute-sdk[test]"
```

Needs: Rust (`rust-toolchain.toml` pins 1.100.0; rustup installs it), Node 22, Python 3.12,
Docker Desktop on WSL 2, and an NVIDIA driver recent enough for CUDA 13.
`docker run --rm --gpus all ubuntu nvidia-smi` must show the GPU.

Baseline (all must pass before anything else):

```powershell
$env:NC_TEST_DATABASE_URL = "postgres://ncompute:ncompute@localhost:55432/ncompute"
cargo test -j 4
pytest python/ncompute-sdk -q
npm test -w apps/desktop
npm test -w apps/vscode
```

Job images with the current SDK baked in (the release must ship these):

- [ ] CUDA image: `.\scripts\build-ai-runtime.ps1` (`ncompute/worker-pytorch:2.14.1-cu130`)
- [ ] Python, Node and egress-proxy images: built by `.\scripts\build-desktop.ps1` (read it
      first: it also builds the installer)
- [ ] CPU PyTorch image: `deploy/docker/worker-pytorch`

## 1. One-PC checks (GPU laptop)

Plugged in, other heavy programs closed. Start the test group: `.\scripts\e2e-up.ps1` (it
compiles first, then starts the control plane on 127.0.0.1:47700 and agents A and B under
`C:\dev\ncompute-e2e`). Stop it with `.\scripts\e2e-up.ps1 -Down`. Details:
[`tests/e2e/README.md`](../../tests/e2e/README.md).

| ☐ | Check | Command | Passes when |
|---|---|---|---|
| [ ] | Shared AI model | `node tests\e2e\25-shared-model.mjs` | every line VERIFIED. 2026-12-11 on the laptop: all VERIFIED with SIMULATED memory, power and CPU readings, except the tokens/s check, which read too early (fixed in the test since). Needs a run with real readings |
| [ ] | Notebook | `node tests\e2e\26-notebook.mjs` | token required, JupyterLab page, kernel over websocket, terminal, notebook saved by `ncompute stop ID -o DIR` |
| [ ] | Model on the GPU | `python -m ncompute model --gpu --group e2e --on agent-a` | its log says it loaded on `cuda`; `ncompute open ID` then a chat request answers |
| [ ] | Notebook on the GPU | `python -m ncompute notebook --gpu --group e2e --on agent-a` | in the notebook, `torch.cuda.is_available()` is `True` |
| [ ] | VS Code extension in real VS Code | `npm run build -w apps/vscode`, then `node apps\vscode\test\integration\run.mjs C:\dev\ncompute-e2e\agent-a\agent.json` | every line VERIFIED. Uses the installed VS Code with a throwaway profile; do not download a portable VS Code |
| [ ] | Whole suite | `node tests\e2e\run-all.mjs` (1–2 h) | all pass; includes `20-fair-share` (needs a full rerun) and the new `27-health-stop-comes-back` |

Run `python -m ncompute` with `NC_AGENT_ENDPOINT=C:\dev\ncompute-e2e\agent-a\agent.json` and
`PYTHONPATH=python\ncompute-sdk\src`, as the e2e scenarios do.

## 2. Two-PC checks (GPU laptop hosts, first laptop joins)

Follow [`two-device-test.md`](two-device-test.md). The GPU laptop hosts (`lan-host.ps1 -Fresh -Gpu`);
the first laptop installs the app built by `build-desktop.ps1` and joins. With `NC_E2E_B_REMOTE=1`,
`run-all.mjs` skips scenarios that need B's local API. Do the rest by hand.

| ☐ | Check | How |
|---|---|---|
| [ ] | Service between two PCs | `ncompute run app.py --serve 8080 --on <first laptop>` on the GPU laptop, then `ncompute open ID`: the page loads through the peer connection |
| [ ] | Through the relay | the same with the agents forced onto the relay (`docs/runbooks/relay.md`) |
| [ ] | Across NAT (hole punching) | the first laptop on a phone hotspot, a control plane and relay reachable from both |
| [ ] | Invite link on a second PC | **Invite a device** on the GPU laptop; open the `ncompute://join/...` link on the first laptop: the app opens with the code filled in. Join codes need an HTTPS control plane (`--tls-dir`; `lan-host.ps1` uses one) |
| [ ] | Members follow their host to a new address (ADR-0027) | change the GPU laptop's address on the LAN; the first laptop reconnects |
| [ ] | Backup host takeover, follow and stand-down | name the first laptop as backup host; take over; stand down |
| [ ] | Submitter chooses the computers | **Choose computers** in the composer; jobs go only there |
| [ ] | Synchronous PyTorch rounds with CUDA | needs two NVIDIA GPUs; the first laptop has none, so record it as not possible here |

## 3. The real desktop app (GPU laptop)

Build and install with `.\scripts\build-desktop.ps1`, then click through the screens so far
only seen in a browser:

- [ ] invite QR code and link
- [ ] Notebook and Shared AI model start screens
- [ ] **Serves a port**, **Run after**, and a sweep with **Stop trials that fall behind**
- [ ] metric charts for a sweep
- [ ] an `ncompute://join/...` link opened from the browser brings up the app

## 4. Decisions for the owner (do not decide them yourself)

- An optional API key for the shared model (threat model T32).
- Shipping the rebuilt job images with the release.
- Installer code signing (SmartScreen warns on the test build).

## Pitfalls seen on the first laptop

- Agent health decides what a computer takes. Memory 90% or more used is WARM, 97% is
  CRITICAL, and battery power is WARM. When WARM, an agent takes only short or checkpointable
  jobs, so services and notebooks wait with "health admits only checkpointable or short
  (< 10 min) jobs". Run plugged in, with other programs closed.
- If Windows goes into Modern Standby during a run, leases expire and jobs end LOST. Keep the
  PC awake from PowerShell with `SetThreadExecutionState([uint32]2147483651)`. The literal
  `0x80000003` is a negative Int32 in PowerShell, so that call throws.
- A busy test machine can set `NC_E2E_STEADY_CPU_C` and `NC_E2E_STEADY_MEMORY_GIB` (SIMULATED
  readings, see `tests/e2e/README.md`). Prefer real readings; say so when they were used.
- Do not run `cargo build` while scenarios run; `e2e-up.ps1` compiles before it starts.
- Headless Edge started from Node for screenshots survives `taskkill /T`. Close it over the
  DevTools protocol (`Browser.close`).

## When it is done

Update `docs/capabilities.md` (✅ with the evidence), `CHANGELOG.md` → Unreleased for fixes
users will notice, and `tests/e2e/README.md`. Fix real bugs with tests. Then tell the owner
everything is ticked; the owner decides on the release.
