# Ncompute — Elastic Compute

Securely pool the computing resources of several computers that their owners explicitly chose to share. Run workloads
on them inside isolated sandboxes, protect each machine's hardware health, and move checkpoint-capable workloads
between computers without losing progress.

> Proprietary and confidential. © 2026 Ncompute. See [LICENSE](LICENSE).

## Repository map

```
apps/desktop/            Tauri 2 + React + TypeScript + Tailwind desktop app (talks only to the local agent)
services/nc-agent/       Node agent: telemetry, health, resource ledger, local API, control-plane client
services/nc-control-plane/  Axum + PostgreSQL: accounts, devices, rooms, leases, audit
crates/                  Libraries (nc-core, nc-health, nc-resources, nc-telemetry, nc-identity, nc-api, …)
proto/ncompute/v1/       Peer data-plane Protobuf contracts
docs/                    Architecture, ADRs, threat model, test strategy, benchmarks, runbooks
deploy/                  Dev compose files and worker container images
```

Start with [docs/architecture/00-overview.md](docs/architecture/00-overview.md). What works today and what does not is
in [docs/capabilities.md](docs/capabilities.md). Phase status is in [docs/roadmap.md](docs/roadmap.md).

## Host or join from the desktop app

[Download the Windows x64 installer](https://github.com/sagar2142/ncompute-releases/releases/latest).

In first-run setup, choose **Host a group**, enter a group name and your name, and copy the join code. Use **Join a group** on other computers on the same local network. Paste the code and enter your name to join. An invitation also gives an invite link (`ncompute://join/<code>`), a ready-to-send message and a QR code of the link: opening the link on a computer with Ncompute installed brings up the join form with the code filled in. Joining still takes a click there. If Windows prompts for network access, allow it on private networks. The host can create another code from **Groups** or the Ncompute system tray menu.

On the host, open **Settings → About & updates → System tray** and turn on **Keep Ncompute running when I close the window**. Closing the window then leaves the group online. The tray menu can reopen the window, generate a join code, pause local sharing, or quit Ncompute. Quitting also stops the local host.

The Windows installer includes the control plane and PostgreSQL runtime. The host's group data and TLS identity stay in the agent data directory, so the group comes back when the host reopens Ncompute.

The installer includes the Python environment for CPU jobs and the egress proxy used when an owner enables workload networking. To run a first job on the host, turn on sharing from **Home**, then open **Jobs** and submit the example Python job. Additional environments can arrive from group members.

### Connect Linux devices

Use the [Linux worker kit](docs/runbooks/linux-worker.md) to add CPU cores and RAM from 64-bit ARM or x86 Linux devices, including headless servers and Raspberry Pi boards. In the desktop app choose **My group → Groups & invites → Invite a device → Linux worker**, then paste the join code on the Linux device. The device can stay online as a user service.

## Run and revisit jobs

- **Runtimes**. Write a job in Python 3.12, JavaScript (Node.js 26 LTS) or Bash, or run PyTorch on the CPU or on a CUDA GPU. Python reports through the `ncompute` SDK. Other languages print a `##NC {"event":"progress","fraction":0.5}` line for progress and write their result to `/nc/out/result.json`. Each runtime shows on how many online computers it is ready. A computer gets the Node.js environment from another one in its group that has it.
- **Project folder**. Choose or drop a folder, review the files to share with your group, and pick a Python or JavaScript (`.js`, `.mjs`, `.cjs`) entry script. Read project files from `/nc/in/project` or relative to your script.
- **Batch job**. Use a folder of files or a CSV with column names on the first row. Each selected file or CSV row runs and retries independently. Python can read the input as JSON with `json.loads(os.environ["NC_BATCH_ITEM"])`.
- **Experiment sweep**. Enter JSON lists for the parameters. Ncompute runs every combination and shows the results side by side. Python can read the trial parameters with `json.loads(os.environ["NC_PARAMETERS"])` and report metrics with `ncompute.result(...)`.
- **Computers**. A job runs on any computer in the group by default. Choose **Computers → Choose computers** to keep it on this PC, on the other computers, or on the ones you tick. A batch or sweep spreads its runs over them. If none of them can take the job, it waits.
- **Priority and fair sharing**. Waiting jobs go in priority order, and within a priority the member using the fewest of the group's computers goes next, so one person's large sweep does not hold up everyone else. Mark background work **Low** under **Placement → Priority**. Owners and admins can mark a job **High**. A job that has waited about 20 seconds and fits nowhere pauses lower-priority jobs that save checkpoints (PyTorch training, for example). They continue from that checkpoint once there is room again, and the pause does not use up a retry.
- **Packages**. List the Python packages (as in `requirements.txt`) or Node.js dependencies a job needs in its **Packages** card, or, for a project folder, keep **Install from requirements.txt in the folder** (or `package.json`) ticked. The group installs them once, on a computer whose owner turned on **Sharing → Install packages for the group's jobs**, and the computers that run the job fetch them from the group, not from the internet. Jobs still run without network and see the packages read-only (`/nc/in/env` for Python, `/nc/in/node_modules` for Node.js). Packages come from PyPI and npm only. Python packages that bring C or C++ source are compiled (the first install then takes a few minutes); those that need a system library, Fortran or Rust do not work, nor do npm packages that need install scripts. In a group with Intel or AMD computers and ARM ones (a Raspberry Pi), each type gets its own copy when it is needed. The installing job is in the job list with its log, and a job whose packages cannot be installed fails with the reason.
- **Pipelines**. Under **Run after**, pick earlier jobs a job waits for (`ncompute run --after JOB`). It starts once they all succeeded, reads their results in `/nc/in/after/<job ID>.json` and can mount the objects they published. If one of them fails, the job fails at once with "Did not run: …". `ncompute pipeline nightly.toml` submits a whole pipeline from a file with one `[[step]]` table per step (`name`, `run`, `after`, `inputs = ["prep/data"]`, and the same settings as `ncompute run`).
- **Metrics and early stopping**. Call `ncompute.metric(loss=0.31, accuracy=0.88, step=epoch)` while a job runs. The job page charts the values, per trial for a sweep, and `ncompute metrics last` prints them. In a sweep, **Stop trials that fall behind** names a metric and whether lower or higher is better: from a given step (5 by default), a trial whose best value is worse than the median of at least 3 other trials at the same step is stopped as "Stopped early: …". It does not fail the sweep, and its computer goes to the trials still waiting.
- **Job history**. Open a run to download reviewed inputs, saved outputs, or the log tail. Open an individual batch item or trial to see its own files. **Rerun** opens an editable copy and reuses the saved inputs until you select new ones. When some items or trials of a batch or sweep fail, the job says how many succeeded and **Rerun N items** runs only the failed ones. The results of the others stay with the first run.

Project snapshots and per-run outputs each support up to 512 files and 8 MiB total. Batches and sweeps support up to 256 items or trials. Write downloadable files under `/nc/out`.

### Run a Python function from your own code

With the Ncompute app open and in a group, install the SDK (`pip install ./python/ncompute-sdk`) and decorate a function:

```python
import ncompute

@ncompute.remote(cpu=2, memory="2 GiB")
def count_primes(limit):
    import math
    return sum(all(n % d for d in range(2, math.isqrt(n) + 1)) for n in range(2, limit))

print(count_primes(200_000))               # runs on a computer in your group
jobs = count_primes.map([10_000, 20_000])  # one job each, all at once
print([job.result() for job in jobs])
```

Arguments and return values must be JSON, because they come back from another computer. The function must be self-contained: import what it needs, and pass everything else as arguments (the decorator says what is missing). Use `group="Name"` when you are in several groups, `computers=["desk", "laptop"]` to run only on those computers, `gpu="4 GiB"` for the PyTorch CUDA environment and `packages=["pandas==2.2.3"]` for packages the group installs once (see **Packages** above). Failures raise `ncompute.RemoteError` with the job's log tail.

### Run scripts from a terminal

Installing the SDK also installs the `ncompute` command (or run `python -m ncompute`). It sends a script or a project folder to your group and shows the log as it runs:

```text
ncompute run train.py -- --epochs 3                  # arguments after -- go to the script
ncompute run ./project --entry main.py --on desk -o results/
ncompute run job.sh --cpu 4 --memory "8 GiB"
ncompute run plot.py --packages "matplotlib pandas"  # or --requirements requirements.txt
ncompute jobs                                        # recent jobs; IDs can be shortened
ncompute logs last --follow
ncompute result 3f2a1c
ncompute outputs 3f2a1c -o results/
```

Python (`.py`), JavaScript (`.js`, `.mjs`, `.cjs`) and Bash (`.sh`) scripts run in their environments; `--gpu` uses PyTorch CUDA. A folder's files are in `/nc/in/project`, and files the script writes to its working directory come back with `-o`. The same files as in the app are left out of a folder: `.git`, `.venv`, `node_modules`, `__pycache__`, `.env` files and keys. A folder's `requirements.txt` (or `package.json` dependencies, with `package-lock.json` if present) becomes the job's packages; `--no-packages` leaves them out. `ncompute run` exits 1 when the job fails, so it works in scripts.

### Run notebook cells on another computer

In Jupyter, JupyterLab or a VS Code notebook:

```python
%load_ext ncompute.jupyter
```

```python
%%ncompute --cpu 4 --in limit --out primes
import math
[n for n in range(2, limit) if all(n % d for d in range(2, math.isqrt(n) + 1))]
```

The cell runs on a computer of your group and its prints appear as they happen. The value of its last line comes back like a local cell's (or into the variable named by `--out`). The cell starts in a fresh Python, so send notebook variables with `--in` (JSON values) and import what it needs inside it. Other options: `--on COMPUTER`, `--gpu`, `--runtime pytorch`, `--priority low`, `--packages "pandas scipy"` or `--requirements FILE`, `--outputs FOLDER` and `--no-wait`. A failing cell raises `RemoteError` with the traceback, pointing at the cell's own line. `%ncompute jobs` and the other commands work as line magics.

### Notebooks, web apps and AI models on your group

A job can keep serving a port until you stop it. You reach it from any computer of the group at a local address, `http://127.0.0.1:<port>/`. The connection is carried over the group's encrypted peer link to the computer that runs it, and the program itself still has no network.

```text
ncompute notebook --gpu                       # JupyterLab on a computer with a GPU, opened here
ncompute model                                # a shared AI model with an OpenAI-compatible API
ncompute model Qwen/Qwen2.5-1.5B-Instruct --gpu
ncompute teach faq.csv --name "Shop helper"   # teach a model your questions and answers
ncompute teach big.csv --name "Expert" --computers 2   # on two computers at once
ncompute model "Shop helper" --gpu            # then share it like any other
ncompute run app.py --serve 8080 --share group   # your own web app or API
ncompute open last                            # forward a local port to it and open the browser
ncompute stop last -o results/                # stop it and keep its files
```

- **Notebook** (start gallery, or `ncompute notebook`) starts JupyterLab with a fresh token that only you get. Extra packages (`--packages "pandas scikit-learn"`) are installed once for the group. Notebooks are saved in the job's folder, and **Stop and keep files** gives them back.
- **Shared AI model** (**AI → Models**, or `ncompute model [NAME]`) downloads a Hugging Face chat model once for the group, on a computer whose owner allows network access. The download is pinned to one commit and each file is checked against its SHA-256. The model is then served from a computer with a GPU, or on processors only, with memory worked out from its size. Talk to it under **AI → Chat**, or point any OpenAI client at it: `base_url="http://127.0.0.1:8000/v1"` (`/v1/chat/completions` and `/v1/completions`, with streaming, and `/v1/models`). Starting it again uses the group's copy, which is kept for 7 days after its last use. A model answers one question at a time, in order, and holds its memory until someone stops it. Conversations in the app are stored only on your computer; the computer that runs the model reads them while it answers. The API has no key of its own: only the group's computers can reach it, and each member reaches it from their own computer.
- **Teach a model** (**AI → Train**, or `ncompute teach EXAMPLES --name NAME`) starts from a ready chat model and practises with your own questions and answers. Write them in the app, or choose files: a table with the columns `question` and `answer`, JSONL or JSON (also conversations exported from chat tools), or text with `Q:` and `A:` lines. 20 examples or more work best, with the same question asked in different words. A graphics card with 2 GB to share teaches a model of 0.5 billion numbers in about a minute, and one with 4 GB up to 3 billion; without a card it takes many times longer. From 10 examples on, some are kept aside to check that it learned the meaning, and the version that answers those best is kept. Read its answers under **What it learned** before you rely on them: small models still make things up. The examples stay with the job, where members of the group can see them.
- **Teach on several computers**: choose **Several at once** next to **Computers**, or `--computers 2` (or `all`). Every computer does a part of each step, as large as it is fast. It saves time with long examples (texts of several hundred words) or a larger model; with short questions and the smallest model one computer is about as fast. **Add a computer** (or `ncompute assist JOB`) does it for a training that already runs. A helper can be closed at any time; the training goes on without it.
- **Your own service**: a script that listens on `127.0.0.1:<port>` runs with `--serve PORT`, or with **Serves a port** in the job editor. `--share me` (the default) lets only your own computers connect, and `--share group` lets every member who runs jobs connect (viewers cannot). Access is checked when a connection opens. A connection is cut within about a minute after access ends, for example when a member leaves or a computer is removed.
- **Open** in the app, `ncompute open JOB` or the VS Code extension forwards the port. A forward lasts until you close it or the service ends. **Stop and keep files** (`ncompute stop JOB -o FOLDER`) ends a service like a finished job: its files and result are kept.

### VS Code

The extension in [apps/vscode](apps/vscode) works with the Ncompute app on the same computer, as the Python SDK does. **Run on My Group** sends the open script, and **Run Folder on My Group** sends a project folder. The **Ncompute** view in the activity bar lists jobs, with each job's log, result and output files. Commands start a notebook or a shared AI model and open, copy or stop services. Settings choose the group, the computers, the CPU and memory, the files to leave out and where outputs go. Build it with `npm run package` in `apps/vscode` and install the `.vsix` (**Extensions → … → Install from VSIX**).

### Ready-to-run jobs and workflows

- **Run jobs → Ready-to-run jobs** runs a CSV summary or image resize after you review the input files. Open the completed job to download the output.
- **Run jobs → Dataset library** shares up to 512 files and 2 GiB per version and up to 8 GiB of versions per group. A paused upload can resume after you reselect the same inputs. The host reuses identical 2 MiB chunks. **Use in a job** mounts the selected version read-only under `/nc/in/project`.
- **Run jobs → Schedules & workflows** runs completed job definitions again, once or on an interval. A workflow can run up to six steps. Each following step uses an inline Python job and can read its predecessor's saved files under `/nc/in/project/previous`. Missed starts are shown for manual catch-up.
- **My group → Groups & invites → Group health** shows host reachability, the local engine, and connected computers. On the Join screen, **Check group connection** verifies the host before using the code.
- **My group → Groups & invites → Backup host** names another computer in your group that keeps a copy of the group and the host's key. When the host is away, open the same card on that computer and choose **Host the group from this computer**. Computers on the same network move to it with their existing join codes, and the old host joins it as a member when it comes back. Jobs and history from before the move stay on the old host.
- **My group → Groups & invites → Group backup** exports an encrypted copy of group membership, device registrations, and the host's identity. Stop the old host before moving a group. On a fresh installation choose **Restore a group** in setup and share a fresh join code afterward. Keep job outputs, datasets, schedules, and checkpoints separately.

### GPU jobs and multi-PC training

1. On a computer with an NVIDIA Turing GPU or newer and a driver that supports CUDA 13.0, turn on GPU sharing under **This PC → Sharing**. The PyTorch environment (about 3 GB) is copied from a computer of your group that has it. If none has it, open **This PC → Engine** and press **Download** next to **PyTorch with CUDA**; the other computers then get it from yours. Without Internet access, download the files from the release page on another computer, put them in one folder and choose the one ending in `.tar.001` with **Import from a file**.
2. To teach a ready chat model, see **Teach a model** above. For your own training code open **AI → Train** and select **PyTorch on a GPU**. Set the memory needed by one worker. Try the inline example or choose a Python project. **Compare settings** runs independent PyTorch trials and **Run over many files** runs independent inputs. A batch path prefix can select the data files while keeping model weights and other dataset files available.
3. Choose **Multi-PC training** to train one model on two or more computers with NVIDIA cards. Select the computers and the number of rounds. In every round each computer trains on its share of the data, and the first one combines the results into the model the next round starts from. The example trains 200 steps per round and averages the models; change the model, the data and the number of steps. More steps per round means less waiting for the network. Your own scripts can use `ncompute.training.run_round`.
4. Follow a training run under **AI → Train**. Open a completed round, expand the `training-state` shared artifact under **Run files**, and download `model.pt` or `state.pt`. **Retry round** resumes with the last completed round's model and optimizer state when its artifact is available.

Use `ncompute.objects.output_dir(name)` for artifacts larger than the ordinary output-file limit. In parallel jobs, use a distinct artifact name per trial or shard. Workers keep a verified chunk cache for datasets and retrieve model artifacts from the group devices holding them.

Multi-PC training synchronizes through the job scheduler and artifact transfers. Each GPU needs room for the full model. The first worker also needs VRAM for the optimizer state and system memory for combining gradients. The SDK helper supports models without buffers (no BatchNorm).

A PyTorch job gets no more graphics memory than its computer's owner shares under **This PC → Sharing**. A job that needs more stops with PyTorch's "out of memory". AMD and Intel cards are not used.

For packaging, run `scripts/build-ai-runtime.ps1` before building the app. `scripts/release.ps1` uploads the environment with the release, where the app finds it.

## Prerequisites

| Tool | Version used | Notes |
|---|---|---|
| Rust | 1.100.0 (pinned in `rust-toolchain.toml`) | MSVC toolchain on Windows |
| Visual Studio Build Tools | 2022, "Desktop development with C++" | linker + Windows SDK |
| Node.js | ≥ 22.12 | desktop frontend (Vite 8) |
| protoc | ≥ 3.21 | peer protocol codegen |
| Docker Desktop / Engine | recent | workload sandbox (Phase 3+) and dev PostgreSQL |
| NVIDIA driver | any recent | optional; NVML ships with the driver, no CUDA toolkit needed on the host |

## Quick start (single machine)

```powershell
. .\scripts\dev-env.ps1                                   # toolchain on PATH

docker compose -f deploy/compose/dev.yml up -d postgres   # control-plane database
$env:NC_DATABASE_URL = "postgres://ncompute:ncompute@127.0.0.1:55432/ncompute"
cargo run -p nc-control-plane                             # http://127.0.0.1:47700

cargo run -p nc-agent                                     # local agent on 127.0.0.1:47610

npm install
npm run -w apps/desktop tauri dev                         # desktop app
```

For a browser-only development preview connected to the local agent, set `NC_DEV_AGENT_BRIDGE_TOKEN` to a random token before starting Vite. Open `http://127.0.0.1:5173/#agent-token=YOUR_TOKEN` in the same browser tab. The preview removes the token from the address bar and keeps it in that tab's session. Tauri uses its existing desktop connection.

In the app, open **Settings → Security**, then sign in (or create an account) against `http://127.0.0.1:47700`. This computer
registers itself. Plain `http://` is accepted only for localhost; any other control plane must use `https://`.

To try **Host a group** in a development build, stage the bundled PostgreSQL runtime once and start the agent with it.
Stop a separately started `nc-control-plane` first: the group host runs its own on port 47700.

```powershell
.\scripts\bundle-postgres.ps1                                                  # PostgreSQL 17, checksum-verified
$env:NC_HOST_POSTGRES_BIN = "$PWD\apps\desktop\src-tauri\resources\postgres\bin"
cargo run -p nc-agent
```

Without it the app reports "This build does not include a group host".

To run a second agent on the same machine (to test multi-device features):

```powershell
cargo run -p nc-agent -- --quic-bind 127.0.0.1:47620                       # agent A
cargo run -p nc-agent -- --data-dir C:\dev\ncompute-agent-b --api-port 47611 `
                         --quic-bind 127.0.0.1:47621 --device-name agent-b   # agent B
```

Sign each agent in (agent B with a second account), share both into one compute room, and they connect to each
other directly over pinned mutual-TLS QUIC. The **My group → Capacity → Network** card shows the measured link.

## Checks

```powershell
.\scripts\check.ps1           # what GitHub checks at a push, without needing its minutes
.\scripts\check.ps1 -System   # and the system tests (1-2 hours)
```

## Engineering principles

Real telemetry only, with unknown shown as unknown. Hardware safety comes before throughput. Remote code is
untrusted. Every commit is fenced by an execution epoch. No placeholder features: anything not built yet returns a
typed `Unsupported` error and is listed in [docs/capabilities.md](docs/capabilities.md). See
[CONTRIBUTING.md](CONTRIBUTING.md).
