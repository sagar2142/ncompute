# Runbook: what to verify before the next release

The features in `CHANGELOG.md` → Unreleased are built and pass CI, but some are not yet proven
end to end on real machines. **No release until every box below is ticked** (or the owner
decides an item can wait). Tick the box, add the date and the evidence (a log line, a number),
and update `docs/capabilities.md` in the same commit.

**Preview for the two-PC checks:** `0.6.0-preview.1` (2026-12-15), a ZIP on the releases page marked
pre-release, so no installed app is updated to it (`releasing-updates.md`). This list still stands
before 0.6.0.

**2026-12-17: the owner ordered the release of 0.6.0** (and said that nobody had installed the app so
far). The update key was replaced at the same time (`releasing-updates.md`), and the rebuilt job
images go up with the release. These were still open then, to do after it:

- On the second PC, by hand: the invite link, following the host to a new address, backup host
  takeover, the relay (section 2), and **AI → Models** and **AI → Train** by clicking (section 3).
- Across NAT, with the second PC on a phone hotspot (section 2).
- One teaching on two real laptops over Wi-Fi: how much time it saves (section 3).
- The owner's decisions (section 4).

Status as of 2026-12-13. The first development laptop (Intel graphics, 16 GB, busy with other
programs, often on battery) could not finish the long jobs. Continue on a Windows PC with an
NVIDIA GPU (the RTX 3050 PC); the laptop can join as the second computer.

## Next: before 0.6.1 (2026-12-24)

**What changed since 0.6.0**, all on `main` and listed in `CHANGELOG.md` → Unreleased:

- `c92d325`: on Linux, the agent reads files that a job keeps to its own user, and deletes the
  folders of finished jobs. Before, the files were lost and the folders filled the disk.
- `ec188f4`: on Linux, what a model was taught can be saved.
- `70a4f7e`, `64c1678`, `9bb8194`: system tests only, so that they fit on GitHub's machine.

**Proven on GitHub's Ubuntu machine, 2026-12-23, `c92d325`:** every check of `ci.yml` (318 Rust tests
on Linux), and the system tests: 28 passed, 4 skipped because that machine cannot run them (`16` and
`28` need an NVIDIA card, `29` and `30` need Windows). 0.6.0 itself was released without GitHub's
checks: billing had stopped them.

**To do on the GPU laptop, in this order.** Section 1 has the details of the system tests, section 3
those of the app window, section 2 those with two PCs.

- [ ] **The whole suite again**, because the agent changed: `16`, `28`, `29` and `30` passed on
      2026-12-17, before these changes. Plugged in, other programs closed:
      `$env:NC_E2E_MOVE = "1"; .\scripts\check.ps1 -Linux -System -Gpu`
- [ ] **Train** in the app window (section 3)
- [ ] **Teach a model** in the app window, on the RTX 4060, some hundred examples (section 3)
- [ ] **Teaching repeats itself on a graphics card** (since 2026-12-26, ADR-0036 point 10). PyTorch's exact
      operations are new there, and only the processor was tested. On the RTX 3050 and the RTX 4060,
      with `faq.csv` of some 40 examples and `Qwen/Qwen2.5-0.5B-Instruct`, once with 0.6.0 and twice with
      `main`: the two of `main` have the same `sha256` in their results and `exact: true` under `how`.
      Write down the seconds and the graphics memory of all three: if `main` is more than a tenth slower,
      tell the owner. Then the same with `--effort thorough` on a model held in 4 bits (`bits: 4`), and
      `$env:NC_E2E_GPU = "1"` with scenario `31`
- [ ] **A larger model** with the memory the app works out (section 3)
- [ ] **With the second PC**: teach on two laptops and write down the minutes (section 3); a training
      with the released image (section 0); the relay, across NAT, the invite link, following the host
      to a new address, and backup host takeover (section 2)
- [ ] **A real Linux computer**, if there is one: a worker kit built from `main`
      ([`linux-worker.md`](linux-worker.md)) runs some Python jobs, and the `work` folder in its data
      directory is empty afterwards. The kit has the Python environment only, so no teaching there.

Then the owner decides on 0.6.1. Linux workers do not update themselves: they need a new kit.

### Prompt for the coding agent on the GPU laptop

Pull `main` first, then paste this:

```text
You are on the GPU laptop. Read docs/runbooks/verify-before-release.md: the section "Next: before
0.6.1" is your task list, and "Rules for whoever runs this" applies all the time.

1. git pull --ff-only, then npm ci. Check that Docker runs, that the ncompute-postgres container is
   up and that the laptop is plugged in. Tell me if something is missing.
2. Run the first item, the whole suite. It takes 1 to 2 hours: keep the PC awake, and do not build
   anything meanwhile. If a scenario fails, find the cause in its log before you run it again.
3. Do the items in the app window. Ask me for the clicks that you cannot do yourself.
4. Ask me when the second PC is ready, then do the two-PC items.

Tick a box only for what you saw pass, with the date and the evidence (a log line, a number), and say
what was SIMULATED. Fix real bugs with a test. Do not release, tag or run scripts/release.ps1. Commit
and push only when I say so. At the end, tell me what passed, what failed and what is left.
```

## Work for the GPU laptop (RTX 3050), in this order (0.6.0, kept for its details)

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
.\scripts\check.ps1 -Linux     # what GitHub checks at a push; with -System -Gpu also every scenario
```

GitHub's own checks need minutes in the account (**Billing & plans**). Without them nothing starts
there, and this command is the check. It does not cover the desktop app on Linux and the licenses of
the packages. **2026-12-17, GPU laptop:** all passed, 319 Rust tests on Windows and the same crates
without the app on Linux; no known hole in 1,057 public packages.

Job images with the current SDK baked in (the release must ship these):

- [x] CUDA image: `.\scripts\build-ai-runtime.ps1` (`ncompute/worker-pytorch:2.14.1-cu130`)
      — 2026-12-13, GPU laptop: image `sha256:73b8474ae6ec…` built with the current SDK (its
      `ncompute` package is byte-identical to `python/ncompute-sdk/src`); archive
      `release\ai-runtime\Ncompute-PyTorch_2.14.1-cu130.tar` (3.1 GB) pinned in
      `images.lock.json`. With `--gpus all`: torch 2.14.1+cu130, CUDA 13.0,
      `torch.cuda.is_available()` True on the RTX 3050 Laptop GPU, a matrix multiply on `cuda` ran.
      **Rebuilt 2026-12-14** with `TORCH_DISABLE_NATIVE_JIT=1` (the GPU model fix in section 1)
      and the fixed notebook script: `sha256:364e0a0fe300…`, archive rewritten and pinned.
      **Changed 2026-12-17 for `torch.compile` (ADR-0037):** the image brings Triton's
      driver. Built as `2.14.1-cu130` and pinned the same evening with `.\scripts\build-ai-runtime.ps1`
      (`sha256:4622a2052be3…`, with the final SDK): no release has carried the old one, so nobody
      downloads it twice
- [ ] after that, a training with the released image on two laptops: its log says "built programs for
      this card"
- [x] Python, Node and egress-proxy images: built by `.\scripts\build-desktop.ps1` (read it
      first: it also builds the installer)
      — 2026-12-13, GPU laptop: built with that script's three `docker build` lines (the
      installer comes in step 4): `worker-python:3.12-cpu` `sha256:bf74a8293b92…`,
      `worker-node:26` `sha256:be1fdb44d1fa…`, `egress-proxy:1` `sha256:cde9587c7f2c…`. The
      Python and Node images carry the current SDK (byte-identical). **Rebuilt 2026-12-14**
      after the notebook fix: Python `sha256:b1f1a97f605c…`, Node `sha256:9e3f8cf19709…`;
      egress `sha256:a461fb6f48e1…` (all from cache: its Dockerfile is unchanged since
      2026-11-26). `images.lock.json` still names the 12-13 IDs; step 4's `build-desktop.ps1`
      rewrites it. **Rebuilt 2026-12-16** by `build-desktop.ps1` and pinned in
      `images.lock.json`: Python `sha256:c6e9765850a4…`, Node `sha256:834befb7a825…`, egress
      `sha256:629ace451afb…`. **Rebuilt and pinned 2026-12-17** (transformers 5, limits on what a
      helper may send): Python `sha256:6072946587e3…`, Node `sha256:c71777ace3fc…`, PyTorch for the
      processor `sha256:274e42507696…`; egress unchanged.
- [x] CPU PyTorch image: `deploy/docker/worker-pytorch`
      — 2026-12-13, GPU laptop: `worker-pytorch:2.5-cpu` `sha256:42968be14c7b…`, current SDK
      (byte-identical). **Rebuilt 2026-12-14** after the notebook fix: `sha256:cf9102a7c704…`.
      **Replaced 2026-12-16** by `worker-pytorch:2.14.1-cpu` `sha256:a474b3eed639…`, the PyTorch
      version of the CUDA image (2.5 could run code from a checkpoint, CVE-2025-32434).

  The images of 2026-12-16 passed, in the e2e group on the GPU laptop with real readings: `16`,
  `19`, `24`, `26` and `28`, and `25` on its second run (121 s). Its first run failed because
  Hugging Face answered 502 for five minutes; `_fetch_model.py` now waits about ten minutes and
  continues. That file is also in the images, so `release.ps1` builds them once more.

## 1. One-PC checks (GPU laptop)

Plugged in, other heavy programs closed. Start the test group: `.\scripts\e2e-up.ps1` (it
compiles first, then starts the control plane on 127.0.0.1:47700 and agents A and B under
`C:\dev\ncompute-e2e`). Stop it with `.\scripts\e2e-up.ps1 -Down`. Details:
[`tests/e2e/README.md`](../../tests/e2e/README.md).

| ☐ | Check | Command | Passes when |
|---|---|---|---|
| [x] | Shared AI model | `node tests\e2e\25-shared-model.mjs` | every line VERIFIED. 2026-12-11 on the laptop: all VERIFIED with SIMULATED memory, power and CPU readings, except the tokens/s check, which read too early (fixed in the test since). Needs a run with real readings. **2026-12-13, GPU laptop, real readings** (no override; CPU 44.85 °C from `acpi-thermal-zone:TZ01`, memory 68% used, on AC, both agents HEALTHY): all 16 lines VERIFIED in 1449 s, exit 0. Pinned download (272 582 156 bytes, revision `12fd25f7…`), chat answer "The capital of France is Paris." plain and streamed, 400 on a bad request, tokens/s points 15.9 and 18.9, second start reused the group's copy. Slow: the transformers install took ~15 min (pip writes ~15k files into the job's `out` folder, a Windows bind mount, ~8 files/s), and the second start took 234 s. **2026-12-14:** a rerun on the same group found that the group's copy was deleted 1 h after its download even while a start used it (that start waited forever, "waiting for object …/model to be published"). Fixed in the control plane's object retention, with a test; the scenario now downloads on its first start (`--download`) so it also passes on a group that has the model. Then all 16 lines VERIFIED (630 s). **2026-12-15, packages as one archive on an engine volume (ADR-0033):** all lines VERIFIED in 155 s; first start 88 s (135 s with the transformers install), second start 37 s; tokens/s 22.7 and 23.6 |
| [x] | Notebook | `node tests\e2e\26-notebook.mjs` | token required, JupyterLab page, kernel over websocket, terminal, notebook saved by `ncompute stop ID -o DIR`. **2026-12-13, GPU laptop, real readings:** first run FAILED, two bugs in `_serve_notebook.py`, both fixed with tests: (1) every start crashed with `OSError: [Errno 30] Read-only file system: '/nonexistent'` (the sandbox user's `HOME` from the image's `/etc/passwd`, kept by `setdefault`, on the read-only root), so all 3 attempts failed; (2) then `POST /api/terminals` was 404, because the terminals extension's switch-on file from `pip --target` (`etc/jupyter/jupyter_server_config.d/`) was not on `JUPYTER_CONFIG_PATH`. After the fixes: all 10 lines VERIFIED, exit 0, 146 s (JupyterLab already installed for the group; the first install took ~27 min through the Windows bind mount). **2026-12-15, after ADR-0033:** first start with the install 93 s; with JupyterLab installed the notebook answers after 7 s; all lines VERIFIED, 18 s |
| [x] | Model on the GPU | `python -m ncompute model --gpu --group e2e --on agent-a` | its log says it loaded on `cuda`; `ncompute open ID` then a chat request answers. **2026-12-13, GPU laptop:** first run FAILED: loaded on `cuda`, but every chat request answered 500 `generation failed: [Errno 30] Read-only file system: '/nonexistent'`. PyTorch 2.14 sends the rotary embeddings' outer product to a Triton kernel compiled on first use, which the sandbox cannot do (read-only root with `HOME=/nonexistent`, noexec `/tmp`, no C compiler). Fixed: `TORCH_DISABLE_NATIVE_JIT=1` in `deploy/docker/worker-pytorch-cuda/Dockerfile` (image rebuilt, `sha256:364e0a0fe300…`), and scenario 16 now checks that op in the sandbox (it failed with the same error before the fix). After: `loaded Qwen/Qwen2.5-0.5B-Instruct on cuda in 80.3s`; `ncompute open bc797637` → `http://127.0.0.1:8000/`; two chat requests answered HTTP 200 "The capital of France is Paris." (1.9 s, 0.6 s); `ncompute metrics` shows 27.25 tokens/s |
| [x] | Notebook on the GPU | `python -m ncompute notebook --gpu --group e2e --on agent-a` | in the notebook, `torch.cuda.is_available()` is `True`. **2026-12-13, GPU laptop** (with `--no-browser`; the fixed CUDA image and notebook script): ready in 1779 s, nearly all of it JupyterLab's first install for the CUDA image. In a kernel (uid 65534, torch 2.14.1+cu130): `torch.cuda.is_available(): True`, device `NVIDIA GeForce RTX 3050 Laptop GPU`, an outer product ran on `cuda:0`. Stopped with `ncompute stop b54f8792 -o DIR` |
| [x] | VS Code extension in real VS Code | `npm run build -w apps/vscode`, then `node apps\vscode\test\integration\run.mjs C:\dev\ncompute-e2e\agent-a\agent.json` | every line VERIFIED. Uses the installed VS Code with a throwaway profile; do not download a portable VS Code. **2026-12-16: not run.** VS Code refused to start a second window ("Code is currently being updated") until the open one is restarted; unit tests 25 passed. **2026-12-17, after the PC was restarted:** all 9 lines VERIFIED |
| [x] | Whole suite | `node tests\e2e\run-all.mjs` (1–2 h) | all pass; includes `20-fair-share` (needs a full rerun) and the new `27-health-stop-comes-back`. **2026-12-13/14, GPU laptop, `NC_E2E_GPU=1`, real readings, on AC:** every scenario passed, but not in one clean run. The full run (78 min) passed 22: 01, 02, 03, 05–13, 15, 16 (282 s, with the new CUDA-runtime check), 17, 18, 20 (140 s), 21 (435 s), 22, 23, 24, 27 (60 s; its 120 °C is the scenario's own SIMULATED reading). It FAILED 5, each fixed and rerun: **19**, a test bug (it compared the first 8 characters of the ID; short IDs are the last 8): passed (29 s). **25** and **26** hit the 1200 s limit while a fresh group installed their packages (~15 and ~27 min through the Windows bind mount): `run-all` now gives them 5400 s. **04** and **14**: a test-harness bug from 631c51e. `controlPlane.waitDown` read through `get()`, which retries a 502 three times, 2 s apart; with Windows' ~2 s per refused connect it saw the outage only after ~15 s, so the "5 s" outage lasted ~20 s and the 15 s lease expired (job LOST; migration "source lease expired"). It now reads once (`probe`): the outage measures ~8 s. Reruns: 04 passed (127 s), 14 passed (47 s, interruption 637 ms, bitwise identical, `NC_E2E_REF` from the full run's 05). A rerun of 25 and 26 overnight FAILED only because the laptop came off mains power (agent log: `power is WARM: on battery`): placed jobs waited. On AC again: 26 passed (269 s), 25 found a real bug: the group's copy of the model was deleted 1 h after its download, under a waiting start (object retention; fixed in the control plane with a test). With the fix, 25 passed all 16 lines (630 s, tokens/s 23.1 and 24.6). **2026-12-17, GPU laptop, `NC_E2E_GPU=1`, `NC_E2E_MOVE=1`, real readings, on AC, transformers 5.27.1:** all 32 scenarios passed, 28 in the full run and 4 after a fix. **23** found a real bug: a job that ended while its computer was sending a lease renewal lost the points and log lines in it (fixed in the agent with a test; then passed 4 times in a row). **29** and **30** refused images rebuilt that day, rightly: `images.lock.json` still pinned the old ones; run `scripts\image-lock.ps1` after building images by hand. **32** was a test too short for a graphics card: the training ended before its helper was back; it now has more to learn (248 steps; the helpers did 20 % of the work, and the training moved at step 91) |

Run `python -m ncompute` with `NC_AGENT_ENDPOINT=C:\dev\ncompute-e2e\agent-a\agent.json` and
`PYTHONPATH=python\ncompute-sdk\src`, as the e2e scenarios do.

## 2. Two-PC checks (GPU laptop hosts, first laptop joins)

Follow [`two-device-test.md`](two-device-test.md). The GPU laptop hosts (`lan-host.ps1 -Fresh -Gpu`);
the first laptop installs the app built by `build-desktop.ps1` and joins. With `NC_E2E_B_REMOTE=1`,
`run-all.mjs` skips scenarios that need B's local API. Do the rest by hand.

| ☐ | Check | How |
|---|---|---|
| [x] | Service between two PCs | `ncompute run app.py --serve 8080 --on <first laptop>` on the GPU laptop, then `ncompute open ID`: the page loads through the peer connection. One PC only so far (2026-12-15): `24-services` passed between two agents, and a service started in the app on agent-b opened with **Open in browser**. **Two PCs 2026-12-16** (GPU laptop and SHREYAS): `24-services` passed, the service ran on SHREYAS and was opened here ([`two-laptops.md`](../benchmarks/two-laptops.md)) |
| [ ] | Through the relay | the same with the agents forced onto the relay (`docs/runbooks/relay.md`). One PC only so far (2026-12-15, `nc-relay` and both agents with `--force-relay`): `12` (both links relayed, ~1.9 ms), `24-services` (all 10 checks) and `06` (bitwise identical, 585 ms interruption) passed; the relay forwarded 11 MB |
| [ ] | Across NAT (hole punching) | the first laptop on a phone hotspot, a control plane and relay reachable from both |
| [ ] | Invite link on a second PC | **Invite a device** on the GPU laptop; open the `ncompute://join/...` link on the first laptop: the app opens with the code filled in. Join codes need an HTTPS control plane (`--tls-dir`; `lan-host.ps1` uses one). One PC only so far (2026-12-15): an agent hosted over HTTPS, the app's QR code decoded to its link, and opening that link started the app on a fresh agent with the code filled in; **Check group connection** said "Host verified" and **Join group** joined |
| [ ] | Members follow their host to a new address (ADR-0027) | change the GPU laptop's address on the LAN; the first laptop reconnects. One PC only so far (2026-12-15), address change SIMULATED: a member had joined through a TCP forwarder on port 47701; with the forwarder closed and the group on its backup host, it found the host over mDNS and moved to `192.168.1.14:47700` as the same device |
| [ ] | Backup host takeover, follow and stand-down | name the first laptop as backup host; take over; stand down. One PC only so far (2026-12-15, three agents, HTTPS, port 47700 for both hosts in turn): backup chosen in the host's app, copy made within seconds; host stopped; **Host the group from this computer** in the backup's app was hosting after 18 s; the member followed 47 s after the click; the old host, started again, stood down ("another computer now hosts this group"), kept its data in `host.replaced-…` and was back in the group in 5 s as the same device; a job then ran on it. Same day, after members look for a silent host every 10 s at first: three runs through the API, address change SIMULATED with a port forwarder: hosting after 13 s, the member followed 18, 19 and 28 s after the request |
| [x] | Submitter chooses the computers | **Choose computers** in the composer; jobs go only there. One PC only so far (2026-12-15): a sweep limited to agent-b in the app ran all 4 trials there. **Two PCs 2026-12-16**: `18`, a sweep limited to SHREYAS ran only there (through the API; not clicked in the app) |
| [x] | PyTorch training in rounds with CUDA | needs two NVIDIA GPUs: a second laptop with one joins from 2026-12-15. **AI → Train → Multi-PC training**. One PC only so far (two agents, the RTX 3050 in turns): loss 0.179 → 0.008 in 4 rounds, 96 s. **Two PCs 2026-12-16**, RTX 3050 and RTX 4060 at the same time: `28`, loss 0.179 → 0.010 in 3 rounds, 81 s (through the API; not clicked in the app) |
| [x] | Bigger model on the second PC's graphics card | **AI → Models**, `Qwen/Qwen2.5-1.5B-Instruct`, chat with it from this PC. **2026-12-16**: on the RTX 4060 of SHREYAS, 30 tokens/s, used from the GPU laptop over the API; started with `ncompute model`, not clicked in the app |
| [x] | Job environments over the Wi-Fi | the second PC gets the CUDA environment (3.1 GB) from this one. Free disk space: 5.3 GB here, about 16 GB there. **2026-12-15**: SHREYAS had it within 15 minutes of joining |

## 3. The real desktop app (GPU laptop)

Build and install with `.\scripts\build-desktop.ps1`, then click through the screens so far
only seen in a browser.

**2026-12-15, GPU laptop: the installer could not be built.** Tauri needs the NSIS plugin
`nsis_tauri_utils` 0.6.1; Windows Defender quarantines it as `Trojan:Win32/Suschil!rfn`, and the
owner cannot allow it on this PC. The boxes dated 2026-12-15 were checked in the release build of
the app (`npx tauri build --no-bundle --config src-tauri/tauri.bundle.json`), started from
`target\release`, **not installed**, through WebView2's debugging port: real clicks in the real
window. No outlined controls and no console errors on any of the screens. On 2026-12-16 Defender let
the plugin through and the installer was built.

- [x] the installer: build it, install it, open the app, uninstall — 2026-12-16, built with
      `-ReleaseUrl` as `release.ps1` does (924 s, 226.7 MB): installed into a test folder, the
      installed copy passed every step of `desktop-first-job.mjs` (`NC_DESKTOP_TEST_ADVANCED=1`; AC
      power SIMULATED by the test); the app opened with its engine running after 4 s and, closed,
      stopped both programs; uninstalling removed the folder, the engine, the Start menu entry and the
      `ncompute://` link, and kept the settings. Both windows show the app's logo. Signed with the
      old update key, so not for publishing
      — 2026-12-18, the published 0.6.0 (`release.ps1 -NoPublish`, tried, then `-Built`): the signature
      checked with the key inside the app; no user name, e-mail address or key in the three programs
      and the environments; installed, it passed `desktop-first-job.mjs` as above (112 s); Node.js and
      PyTorch (processor) loaded from the files of the release page and ran a job. Every page opened in
      the real window, dark and light, without console errors or outlined controls; **Check now** said
      "up to date"; closed, all its programs ended. Published at 01:51: the installer from the public
      page is the same file; the installed app downloaded Node.js (20 s) and PyTorch for the processor
      (51 s) from the page and ran a job with each; the two parts for NVIDIA cards have the right
      checksums there (not downloaded again: 3 GB)
- [x] invite QR code and link — 2026-12-15: the QR code read from a screenshot decodes to the
      `ncompute://join/…` link of a real HTTPS host; joined with it (section 2)
- [x] Notebook and Shared AI model start screens — 2026-12-15: a notebook started there was ready
      in 255 s (lab 200, 403 without the token, kernel answered, notebook kept after **Stop and
      keep files**). A model started there (SmolLM2-135M) downloaded once, the second start
      reused the group's copy and served after 237 s; **Copy API address**, a chat request: 200
      "The capital of France is Paris."; **Stop and keep files**: SUCCEEDED
- [x] **Serves a port**, **Run after**, and a sweep with **Stop trials that fall behind** —
      2026-12-15: the service page opened in the browser; the second job waited for the first and
      read its result; 2 of 4 trials stopped early. Fixed on the way: trials stopped early were
      shown as failures and offered for a rerun
- [x] metric charts for a sweep — 2026-12-15: 4 lines, the early-stopped ones dashed, table right
- [x] an `ncompute://join/...` link opened from the browser brings up the app — 2026-12-15: link
      on a page in Edge; Edge asks, **Open** brings the running app forward with the code filled
      in and a warning that the invite is for another group host

- [x] the **AI** menu (Chat, Models) — 2026-12-15, in the app window, real readings,
      Qwen2.5-0.5B-Instruct: on the processor ready 44 s after the first start and 11 s after the
      second; on the RTX 3050 ready 23 s after its packages were installed (118 s), 27 tokens/s,
      1.4 GB of the card used; answers go on while another page is open; Stop frees the model
      within about 1 s; conversations kept; the API address works and is closed for good after
      **Close**; the copy removed. Found and fixed: the form said "Fits" while nobody allowed the
      packages it needs
- [ ] **Train** in the app window: submit a sweep and a training in rounds
- [ ] **Teach a model** in the app window, on SHREYAS's RTX 4060 and with a list of some hundred
      examples: choose a file, **Teach it**, then **Chat**. Passes when **What it learned** shows
      answers like the examples and Chat gives them. (2026-12-17: passed in a browser against a real
      agent on the RTX 3050, 40 examples)
- [ ] **Teach a model** on two laptops: some thousand examples, **Several at once**, SHREYAS and the
      GPU laptop, plugged in, on their usual Wi-Fi. Passes when the line says "with SHREYAS", it
      is done sooner than on SHREYAS alone, and it goes on when SHREYAS is closed in the middle.
      Write the minutes of both into `docs/benchmarks/two-laptops.md`. (2026-12-17: passed with two
      agents on one laptop, scenario `32-teach-on-two-computers`; the speed is only SIMULATED)
- [ ] a larger model with the memory the app works out: `Qwen/Qwen2.5-1.5B-Instruct` on the
      processor and on the RTX 3050. Passes when it answers and is not stopped for memory. Needs
      about 10 GB free on the disk

The same release build, as a fresh computer without Docker would run it
(`NC_DESKTOP_TEST_ADVANCED=1`, `NC_DESKTOP_TEST_INSTALL_DIR=C:\dev\ncompute\target\release`,
`node tests\e2e\desktop-first-job.mjs`; AC power SIMULATED by the test), found two bugs.
Both are fixed. 0.4.0 and 0.5.0 contain the same code, so very likely the same bugs (those
versions were not run here): the Ncompute engine never left "starting" (the
agent panicked on its TLS connection), and restoring a group or taking over hosting failed with
"Access is denied". 2026-12-15 after the fixes: every step passed, exit 0 (engine, first job,
project, recipes, dataset, workflow, group restore).

## 4. Decisions for the owner (do not decide them yourself)

- An optional API key for the shared model (threat model T32).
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
