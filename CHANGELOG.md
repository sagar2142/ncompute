# Changelog

All notable changes are recorded here. Format: [Keep a Changelog](https://keepachangelog.com/),
versioning: SemVer (pre-1.0, minor bumps may break).

## [Unreleased]

### Changed
- **The same examples teach the same.** Teaching a model twice with the same examples gave two different
  results. On the same kind of computer it is now the same byte for byte, also when the training moved
  to another computer of that kind in the middle. The result has its SHA-256 and says how it was
  computed. For another try with the same examples: `ncompute teach ... --seed 1`. A training that
  other computers helped with still differs a little each time (ADR-0036).

### Fixed
- **Teach a model** on a Linux computer: the training finished, but what the model learned could not be
  saved ("could not publish objects: Permission denied").
- **Files a job keeps to its own user**, on a Linux computer: objects, output files and checkpoints
  that a job wrote that way (every file that `safetensors` saves) were lost. The agent now opens them.
- **Job folders on a Linux computer** were not deleted when a job had made folders of its own, and
  filled the disk (a downloaded AI model, for example). They are deleted now, and those that are
  left from earlier jobs when the agent starts.

## [0.6.0] - 2026-12-18

The update key was replaced (nobody outside the group used the app yet). **Computers with an earlier
version or a preview install 0.6.0 by hand once**; they refuse it as an update. After that, updates
come by themselves again.

### Added
- **Teach a model** (**AI → Train**, or `ncompute teach faq.csv --name "Shop helper"`): start from a
  ready chat model, give it questions with the answers you want, and it practises with them on one of
  the group's computers (fine-tuning, LoRA). Write the examples in the app or choose files (CSV, JSONL,
  JSON, or text with `Q:` and `A:`). On a graphics card with 4 GB a list of 40 takes about a minute
  with the smallest model. The page shows how far it is, answers from before and after, and how much
  better it answers questions it never practised. Then **Chat** starts it. What a model learned is
  small and kept until someone removes it, with a copy on a second computer. It answers on the card it
  was taught on, also where the whole model has no room (then held in 4 bits, and slower). The group
  host must be on this version (ADR-0036).
- **Teach on several computers at once**: choose **Several at once** next to **Computers**, or
  `ncompute teach ... --computers 2`. Every computer does a part of each step, as large as it is
  fast. **Add a computer** (or `ncompute assist JOB`) does it for a training that already runs. A
  helper may be closed at any time; the training goes on without it, and when the training's own
  computer is closed, it goes on from its checkpoint on another one. What is sent is small enough
  for Wi-Fi. It saves time with long examples or a larger model; with short questions and the
  smallest model one computer is about as fast (ADR-0037).
- `torch.compile` works in jobs with the PyTorch image for NVIDIA cards: PyTorch builds programs for
  this model and this card. **Teach a model** uses it by itself when the training takes longer than
  some minutes. Needs the new image.
- The starter script for **PyTorch on a GPU** computes in half precision (`torch.autocast`) and records
  its loss.
- **Home** shows what the group's computers share together right now (processor cores, memory and
  graphics cards, and how much of it no job uses), and under it what each computer shares, or why
  it shares nothing. **Computers** and **Groups & invites** say the same.
- On battery, the sharing switch is off when your settings share only while plugged in. Pressing it
  says why and offers **Share on battery**. Before, it said "Sharing is on" next to "Throttling"
  while the group got nothing.
- A computer stays awake while it runs a job for the group. Windows counts only the owner's
  keyboard and mouse, so a laptop left alone used to go to sleep in the middle of a long job.
  **This PC → Sharing → Stay awake while sharing** (off by default) keeps it awake between jobs
  too, while it is plugged in. The screen still turns off.
- A job says so while a computer copies its files, such as a model of several GB: how much is there,
  with a progress bar in the app (**AI → Models**, **Workloads**) and the same line in `ncompute` and
  VS Code. Before, it looked started, or "Loading the model into memory", for minutes.
- The group sees why a computer holds work back: **Devices** shows the reason next to each part's
  state, such as the graphics driver slowing the card down.
- The `ncompute` command (installed with the Python SDK, or `python -m ncompute`): `ncompute run`
  sends a Python, JavaScript or Bash script, or a project folder, to your group and shows its log
  as it runs. Arguments after `--` go to the script, `--on` picks computers, `--gpu` uses PyTorch
  CUDA and `-o` saves the files the script wrote. `ncompute jobs`, `logs --follow`, `show`,
  `result`, `outputs` and `cancel` take a job ID, its first characters or `last`. A folder leaves
  out the same files as the app (`.git`, `.venv`, `node_modules`, `.env` files, keys).
- Notebook cells on your group's computers: `%load_ext ncompute.jupyter`, then `%%ncompute` on a
  cell. Its prints appear as it runs and the value of its last line comes back, or into a variable
  with `--out`. `--in` sends notebook variables along; a failing cell raises `RemoteError` with a
  traceback that points at the cell's own line.
- Fair sharing in a group (ADR-0028). Waiting jobs are placed highest priority first, then the
  member using the fewest of the group's computers goes next, so one member's sweep of a hundred
  trials no longer holds up another member's single job. Jobs have a priority: **Low**, **Normal**
  or **High** (High for the group's owner and admins), set in the job editor, with
  `ncompute run --priority`, `%%ncompute --priority` or `@remote(priority=...)`.
- Making room: a waiting job that fits nowhere pauses lower-priority jobs that save checkpoints on
  one computer. Each saves a checkpoint, goes back in the queue and later continues from it on any
  computer it may run on, without using up a retry. The waiting job says which computer it is
  making room on. Control plane flags: `--preempt-after-s` (default 20), `--preempt-min-run-s`
  (default 60) and `--no-preemption`.
- Packages for a job (ADR-0029): list Python packages (`requirements.txt` style) or Node.js
  dependencies (`package.json`, with `package-lock.json` if there is one) and the group installs
  them once, on a computer whose owner allows it, and shares them peer-to-peer with the computers
  that run the jobs. Jobs still run without network and see the packages read-only. In the job
  editor's **Packages** card, with `ncompute run` (the folder's `requirements.txt` or
  `package.json`, or `--packages` and `--requirements`), `%%ncompute --packages` and
  `@remote(packages=[...])`. The installing job appears in the job list with its log; a job whose
  packages cannot be installed fails with the reason. Packages from PyPI and npm only: no URLs,
  Git, local paths or index options.
- Sharing setting **Install packages for the group's jobs** (off by default). The install
  reaches only PyPI and the npm registry, through the computer's egress proxy.
- Invite links and QR codes. Inviting a computer now gives an invite link
  (`ncompute://join/<code>`), a ready-to-send message that also says where to download Ncompute,
  and a QR code of the link for a phone. The link opens Ncompute on the other computer (or brings
  it forward) on the join form with the code filled in; joining still takes a click there.
- Pipelines: steps that run after one another. A job can wait for earlier jobs (**Run after** in
  the job editor, `ncompute run --after JOB`) and reads their results in `/nc/in/after/<id>.json`
  (`$NC_AFTER_<STEP>`) and the objects they published. `ncompute pipeline FILE` submits a whole
  pipeline from a TOML or JSON file whose steps name the steps they come after. When a step fails,
  the steps after it fail at once with "Did not run: …" instead of waiting forever.
- Experiment tracking: `ncompute.metric(loss=..., accuracy=..., step=...)` records values as a job
  runs. The job page charts them per trial of a sweep, and `ncompute metrics last` prints them.
- Early stopping for sweeps: with **Stop trials that fall behind** (`stop_early` in the sweep settings:
  the metric, lower or higher is better, from which step, against how many trials) the group host
  stops a trial whose best value so far is worse than the median of the other trials at the same
  step (the median stopping rule), as "Stopped early: …". A trial stopped early does not fail the
  sweep and frees its computer for the others.
- Services: a job can keep serving a port (`ncompute run app.py --serve 8080`, **Serves a port** in
  the job editor) until it is stopped. On any computer of the group, the app (**Open**), `ncompute
  open JOB` or the VS Code extension forwards a local port (`http://127.0.0.1:<port>/`) to it,
  carried over the encrypted peer connection to the computer that runs it; the program itself
  still has no network. A service is for its submitter (`--share me`, the default) or for every
  member of the group (`--share group`; not viewers). The computer running it checks access with
  the group host for every connection and cuts open connections within about a minute when access
  ends (a member leaves, a computer is removed). **Stop and keep files** (`ncompute stop JOB
  -o FOLDER`) stops it like a finished job: its files and result are kept.
- Notebooks on the group: **Notebook** in the app's start gallery or `ncompute notebook` starts
  JupyterLab on a computer of the group (GPU or PyTorch if you like, extra packages installed once
  for the group) and opens it in your browser, with a fresh token, for you only. Notebooks are
  saved in its folder; **Stop and keep files** gives them back.
- A new section in the app's menu, **AI**, for your group's AI models (ADR-0034). **Run jobs** keeps
  scripts, folders, batches, sweeps, notebooks, web apps, datasets and schedules.
  - **Chat**: talk to a model that runs in your group, without writing a program or opening a
    port. Answers appear as they are written, with code blocks to copy; you can stop an answer and
    ask again. When others are asking too, you see your place in line. Conversations are stored
    only on your computer.
  - **Models**: which models run, where, how much memory they hold and how fast they answer; start
    and stop them; the copies your group has downloaded, and removing them. If no computer allows
    the download yet, **Let this PC download models** turns on what is missing (Hugging Face and
    package installs only).
  - **Train**: PyTorch on a processor or graphics card, training on several computers, comparing
    settings, a model over many files, a PyTorch notebook, and the runs of all of them. Training
    runs moved here from **Schedules & workflows**.
- Shared AI model: **AI → Models** in the app or `ncompute model [NAME]` downloads a model from
  Hugging Face once for the group (on a computer that allows network access, at a pinned commit,
  each file checked by SHA-256) and serves it with an OpenAI-compatible API (`/v1/chat/completions`,
  `/v1/completions` with streaming, `/v1/models`) to everyone in the group, from a computer with a
  GPU or on processors only. The memory it asks for is worked out from the model's size. Starting
  it again uses the group's copy, kept for 7 days after its last use. When someone stops an
  answer or goes away, the model is free for the next question at once. The server records its
  speed (tokens per second) as a metric. The download carries on where a broken transfer
  stopped, and waits for a network that is not back yet (a computer just woken from sleep).
- Python packages that come only as C or C++ source (`annoy`, `hnswlib`, `fasttext`) can be used in
  jobs: the installing job fetches a compiler from PyPI (fixed version, checked by SHA-256), builds
  them and shares only the result. Packages that need a system library, Fortran or Rust still fail,
  and the message says so (ADR-0029).
- Groups that mix Intel or AMD computers with ARM ones (a Raspberry Pi as a Linux worker): packages
  are installed once per processor type, where jobs need them. Before, a job could get packages
  that do not load on its computer. A job that lists packages says when a computer has none for its
  processor.
- A limit on graphics memory: a PyTorch job gets no more than the owner of the computer shares. It
  stops with "out of memory" instead of taking the whole card (PyTorch 2.14 and later; ADR-0035).
- VS Code extension (`apps/vscode`): **Run on My Group** for the open script, **Run Folder on My
  Group** for a project folder, a **Jobs** view with each job's log, result and output files, and
  commands to start a notebook or share an AI model and open services. It talks to the Ncompute
  app on the same computer, like the Python SDK.

### Changed
- Packages for jobs install and load much faster (ADR-0033), above all on Windows. They are
  installed on the engine's own disk, shared as one file, and unpacked once per computer instead
  of copied file by file for every job. On the test laptop the first notebook of a group was
  ready after 93 s (before: about 27 minutes), and starting a shared model again took 37 s
  (before: 234 s). Packages no job used for a week are removed from the disk.
- Large shared objects, such as an AI model, are read from the engine's own disk on Windows: one
  copy per computer, used by every job that reads it (ADR-0035). On the test laptop a job read one
  at over 3,000 MB/s (before: 8 MB/s when memory-mapped, as models are).
- The example for training one model on several computers now trains 200 steps on each computer per
  round and averages the models, instead of one step per round. It learns much more per round.
- PyTorch jobs on a processor run on PyTorch 2.14.1 (before: 2.5.1), like those on a graphics card:
  environment `ncompute/worker-pytorch:2.14.1-cpu`.
- A job is given only to a computer that has its job environment. Until one has it, the job says
  which environment is missing and what to do about it.
- A model's download shows its progress inside large files too. Before, the bar stayed at 0% until
  a whole file was there.
- Storing and copying out job files, results and checkpoints uses several processor cores: 3,000
  small files are copied out about five times as fast.
- The app uses far less of your processor. Home with a running job went from about half a core
  to 5% of one, and the app minimized or in the tray from 11% to almost nothing: it stops asking
  and drawing while nobody can see it, and goes on at once when you open it. Job alerts still
  arrive. It also starts with half the code and loads each page's part when needed.
- The app works in small windows (down to 560 × 440, before 1024 × 640), such as half a laptop
  screen, and uses wide screens better. On a narrow window an opened job takes the place of the
  job list. Long names, paths and reasons are shown in full instead of cut off.
- **This PC → Engine** shows the disk space the group's files and packages use, against your limit.
- The agent no longer reads its whole file store over and over: it keeps the store's size in
  memory, cleans up only when something changed (and at least every half hour), and removes
  folders a cleanup left empty. On a computer with 20,000 stored files that was 1.5 seconds of
  work for every look at the size and about 4 seconds every five minutes.
- When the group's host moves to its backup computer, members look for it every 10 seconds at
  first instead of every 45: in a test on one computer they followed after 18–28 s (before: 47 s).
- Installing a group's packages tries again (up to three times, reusing what was downloaded) when
  a download is cut short on a slow or unreliable connection, instead of failing the jobs that
  wait for them. A package or version that does not exist still fails at once. Fetching npm for
  a Node.js install also tries again.
- The installer and the uninstaller show Ncompute's logo. Before, the uninstaller showed the
  picture of the tool it is built with.
- Task Manager and the Windows firewall call the programs behind the app "Ncompute background
  service" and "Ncompute group host", with Ncompute's icon. Before, they were `nc-agent.exe` and
  `nc-control-plane.exe`.
- A computer on battery that shares only while plugged in is marked **On battery** in the group
  instead of "Throttling". Messages about a computer's condition say in plain words what happened.

### Fixed
- `ncompute model` and the VS Code extension looked for the group's copy of a model among its last 100
  jobs only. In a busy group they downloaded it again, 3 GB for a model of 1.5 billion numbers. They now
  ask the group host for its copies, as the app does.
- Two computers with the same name in a group: `ncompute run --on`, `@ncompute.remote(computers=...)`
  and the VS Code extension now list both ids, and which one is online, so that one can be chosen.
- A graphics card in trouble no longer keeps processor jobs away from its computer. The scheduler
  used the worst part's state; it now follows the rule the computer itself reports.
- An idle graphics card is no longer taken for an overheated one. Some laptop drivers (seen on an
  RTX 4060 Laptop GPU, at 31 °C and at 62 °C right after a job) report a slowdown whenever the card
  does nothing, which kept jobs away. The report now counts only while the card works, and then if
  it is warm or its clock is cut to half or less.
- A graphics card that fell asleep hot no longer stays blocked: some drivers repeat the last
  temperature until the card wakes, so the app took old heat for real.
- The processor temperature of some laptops was a constant (28 °C for hours, at any load). A reading
  that has not moved for ten minutes while the load has is no longer shown or used.
- **Home** says "Idle" and "asleep" for a graphics card whose driver gives no usage number at rest,
  instead of "— busy", and shows how much of its memory is in use.
- Closing a service's address (**Close**, `ncompute open` ended) also cuts connections that are
  still open. Before, a program that kept its connection could go on using it.
- A waiting job whose computers have sharing off, or share no memory or processor yet, says that,
  and that the owner can change it. Before it listed every other thing in the way as well, or
  "schedulable 0 B".
- A stopped notebook, model or service kept showing a spinner on its page. The port field of the
  job editor was pushed out of its card. The health line "Reconnecting to the group host" had no
  warning colour or icon.
- A job that a computer stopped because of its health (overheating, memory nearly full) or
  because its owner lowered the sharing limits could never run on that computer again. A job
  only that computer may run, such as a pinned job or the install of the group's packages on the
  only computer that allows installs, then waited forever. The computer is now held back for a
  moment and takes the job again once it is healthy and has room.
- The job list said a finished batch or sweep was "not placed yet" (its runs are placed one by
  one), and a job that ended before it was placed now reads "did not run". The trial comparison
  shows results to four significant digits, with the full value on hover.
- Short job IDs were the same for every job started in the same minute (job IDs begin with the
  time), so `ncompute stop 01a2609c` could match a notebook and the install of its packages at
  once. `ncompute`, the notebook magic, the app and the VS Code extension now show the ID's last
  eight characters; `ncompute` finds a job by its start or its end.
- An object a job published (such as a shared model's copy) was deleted an hour after that job
  finished, even while another job that used it was still running or waiting for it; a waiting
  job then never started. An object now stays while any job that takes it as an input is
  unfinished, and for an hour after (a shared model's copy: 7 days).
- A computer that sent a job environment to a new one wrote it to its disk twice and never looked
  at the free space: the CUDA environment could fill the disk with 6 GB. It is now stored once,
  and not at all without room for it plus 2 GB. The new computer says why it is waiting ("… cannot
  send it: not enough free disk space"), and checks its own disk before a download too.
- A computer that joined its group with the very first version and was away for more than two weeks
  could not get back in: its session was over, that version kept no password, and the join code
  ended in "this device key is registered to another account". It now gets back into its own
  account with its key, by itself. Needs the new version on the group host too.
- On a Windows without the Visual C++ runtime the app opened, but its agent and group host could
  not start. The app now brings the file they need.
- Checking a job or a model before it starts said "Fits" when its packages still had to be
  installed and no computer of the group allows that. It now says so, with what to change.
- The Ncompute engine could stay on "starting" forever, so a computer without Docker Desktop ran
  no jobs: the agent crashed while it opened its encrypted connection to the engine.
- On Windows, restoring a group from a backup file and taking over hosting on the backup host
  failed with "Access is denied": the group's new files were still open when they were moved
  into place.
- On the PyTorch 2.14.1 CUDA runtime, some GPU operations failed with "Read-only file system:
  '/nonexistent'": PyTorch 2.14 compiles them with Triton on first use, which the sandbox does
  not allow (read-only root, no C compiler). Most chat models use one in every reply. The runtime
  now uses PyTorch's built-in kernels for them (`TORCH_DISABLE_NATIVE_JIT=1`); the fix comes with
  the rebuilt runtime image.
- A job that asked for every core a computer shares could wait forever: the few percent of the
  processor that Windows itself always uses counted against it ("requested 2000m > schedulable
  1940m"). Background work of up to a tenth of the processor (at most one core) no longer does.
- A job that ended while its computer was just reporting to the group host lost the last seconds of its
  charts and log.
- When the group host was away for a moment (an update, its computer asleep), the log lines and
  metrics a job sent just then were lost. They are sent again once it is back. Of a burst of more
  than 100 log lines, the newest are now shown, not the oldest.
- A pipeline with steps like `a-b` and `a_b` gave one of them the other's result in `$NC_AFTER_A_B`.
  It is now refused with the reason.
- A group whose computers all run the installed app could not get the PyTorch and Node.js
  environments, so JavaScript jobs, PyTorch and the AI chat did not start there: the installer
  carries Python only, and the others came only from a computer that already had them. **This PC →
  Engine** now has a **Download** button for an environment that no computer of the group has. It
  gets it from the Ncompute release page, goes on after a broken connection and checks it before
  use. **Import from a file** takes every environment now, not only PyTorch for NVIDIA cards.
- `ncompute model` with a private model, or one whose licence must be accepted first, asked for a
  token that could not be given. It now says that such models cannot be shared.
- **Save changes** on the **Sharing** page could undo what you had changed with the sharing switch
  at the top, or when a model asked for permission, while the page was open.
- Every computer said "agent v0.1.0", whatever version of Ncompute it had. It is the app's version
  now, so a group can see which computers are out of date.
- The app showed an old logo while it started and during the first setup.
- A model download waits up to ten minutes for a server that is out of order and then continues where
  it stopped, and says why when it gives up. Before, it gave up after about a minute and started the
  whole model over, then failed.
- A laptop left alone went to sleep in the second its last job ended, so the next job or the next step
  found it gone. A plugged-in computer now stays awake for ten minutes after a job.
- A job that ran out of memory on the only computer it may use waited for ever, as "no eligible device".
  It now ends and says "out of memory".
- A waiting job names the computers it may use first, not others that were never meant for it.
- A waiting job that lacks only a little says how much: "has 5.997 GB of graphics memory free, the job asks
  for 6.000 GB", not 6.0 and 6.0. `ncompute` says it in GiB and cores too, instead of bytes.
  `ncompute show` also says why the last try ended.
- The first setup said that nothing runs on battery. It does when you allow it.
- The group host says what to do when MongoDB Atlas refuses its copy of the accounts because this
  computer's internet address is not on the access list.
- `scripts\release.ps1` stops when this PC's update key is not the one installed apps accept.
  Before, it would have published a release that every installed app refuses.
- Job environments that an update replaces are removed from Ncompute's engine. Before, every old
  build stayed on the disk, the PyTorch one with several GB. With Docker Desktop nothing is removed.

### Security
- Passwords, tokens and keys in a job's settings (`HF_TOKEN`, `DB_PASSWORD`, an address with a
  password in it) are shown only to the person who started the job. Every member of the group,
  viewers included, could read them, and with them a notebook's token. Others now see "(hidden)";
  they cannot get the values by running or scheduling that job themselves either. Values under a
  name that does not say so are still visible to the group. Needs the new version on the group host.
- Websites can no longer use a shared model through the address a member opened for their own
  programs: the model's server answers only to this computer's own names (`127.0.0.1`,
  `localhost`) and refuses requests that come from a website's page.
- The Python SDK and the `ncompute` command talk to the app on this computer directly. With a proxy
  set for the web, their requests, with the app's access token, went to the proxy.
- A computer that runs another member's service "for me only" could open that service from its own
  app. It now needs the same permission as any other computer.
- PyTorch 2.5.1 in the environment for processors could run code hidden in a model file, even when
  it was loaded with `weights_only=True` (CVE-2025-32434). It stayed inside the job's sandbox. The
  environment now has PyTorch 2.14.1.
- A job environment under Ncompute's name that a computer did not have was looked up on Docker Hub,
  where that name is not ours: whoever publishes a program under it there would have decided what
  runs. It would have run inside the job's sandbox. These environments now come only with the
  app, from the group or from the release page.
- Shared and taught models run on transformers 5.27.1 (before: 4.57.6). In the old version a model's
  settings file could run code (CVE-2026-4372), and it had further known holes. It stayed inside the
  job's sandbox, which has no network. A model's own program files are no longer downloaded either.
- A computer of the group could answer a request for a job environment with any amount of data and
  fill the disk of the one that asked: it was checked only once all of it had arrived. At most twice
  the size of the environment is accepted now, and from no computer more than its list says. An
  archive with an impossible size in it, which kept the app's background service busy for ever, is
  refused.
- `vite` 8.4.4 (from 6.4.5) in the app's test tools: a website open on a developer's computer could
  run code through its development server (GHSA-p4f5-76q4-ffq7). It is not part of the app.
- The installed programs no longer contain the Windows user name of the computer they were built on.
- Viewers can no longer have the group's computers store copies of shared objects.
- One computer can keep at most 48 connections to the services on another, so it cannot use up
  the streams that file transfers between them need.
- `minimatch` 11.0.13, used only to package the VS Code extension (2 moderate alerts).
- `serde_with` 3.21 (from 3.17), used by the Docker client, MongoDB driver and Tauri: a map
  entry with no values could crash serialization (GHSA, moderate). The workspace now states the
  Rust version it already needs (1.88).
- The public releases repository now locks each release once it is published: its files cannot
  be replaced and its tag cannot move or be deleted. `release.ps1 -ExtraFiles` uploads extra files,
  such as the NVIDIA runtime parts, with the release, since nothing can be added afterwards.

## [0.5.0] — 2026-12-06

### Added
- The device key lives in the computer's security chip (TPM) on Windows when one is ready. It
  cannot be copied off the computer, even by a program running as you. A key kept by an older
  version moves into the TPM once, so the computer keeps its identity in its groups. Without a
  TPM the key stays encrypted for your Windows account, as before. Security → Device identity
  shows where the key is kept.
- Automatic split: tick **Choose automatically** next to Partitions (or send `max_partitions` with no
  `partitions`) and the group host picks how many partitions to run, from the computers free at that
  moment and the job's expected time. It splits only when that is at least 20% faster than the best
  single computer, says why on the job, and the editor's estimate shows the same choice before you
  submit.

### Fixed
- A computer is never given more work than it shares. Two placements at the same moment (a new job
  and the waiting ones) could each hand out the same free cores, so a computer sharing 8 cores got
  up to 12 one-core partitions and refused the extras.
- A computer that is only busy for now (no room left, its owner using it, its health, sharing
  paused, the app closing, an emergency stop) is asked again about 10 seconds later instead of
  being left out of that job for good. A job limited to one computer, or a group with one sharing
  computer, no longer waits forever after such a refusal. The job's waiting reason says so.
- A granted job could start twice on the same computer, in the same folder, when two checks for
  new work arrived before it had started.
- A computer that cannot read its processor temperature (common in virtual machines) takes only
  jobs that save checkpoints, but the group kept offering it other jobs, which it turned down
  every time. Computers now report what their health admits, and the group offers them only
  that. The waiting reason says why ("cannot read its processor temperature").

### Changed
- `@ncompute.remote`: a failed call's `RemoteError` names the exception the function raised
  ("ZeroDivisionError: division by zero"), not only the exit code.

## [0.4.0] — 2026-12-04

### Security
- Releases are signed with a new update key (the previous one was lost). Computers with 0.3.0 or older cannot
  update themselves to 0.4.0: download and run the 0.4.0 installer once on each. Later versions update themselves.

### Changed
- Desktop app on React 19, Vite 8, TypeScript 7, Tailwind CSS 4.3 and Tauri 2.13. Building it needs Node.js 22.12 or newer.
- Calmer look: status badges, tags, switches, buttons and fields have no outlines, only a soft fill. Cards side
  by side end on the same line, and Home puts your group next to recent activity.
- Jobs is a workspace: your group's jobs in a searchable list on the left, the open job on the right with Overview,
  Output, Files, Placement and per-trial tabs. New jobs open in an editor with line numbers next to their runtime,
  resources and placement settings. Datasets and Schedules have their own tabs under Run jobs.
- New app logo: an N drawn as four linked computers, one of them chosen. Brand files are in `docs/brand`.
- The job editor's **Run on** and **Where** settings became **Computers**: any computer, or the ones you choose.
  The estimate for a batch, sweep or split job now shows where its runs would go.

### Added
- Bash jobs: write a shell script instead of Python for a script, batch or sweep. Choose PyTorch on the CPU as a
  runtime too. Each runtime shows on how many online computers it is ready.
- JavaScript jobs on Node.js 26 LTS (`ncompute/worker-node:26`): scripts, batches, sweeps, and project folders
  with a `.js`, `.mjs` or `.cjs` entry script. Computers get the environment from another one in their group,
  and new members allow it by default.
- Choose the computers a job runs on: **Computers → Choose computers** in the job editor, with quick picks for
  this PC only, the other computers, or all of them. A batch or sweep spreads its runs over the chosen ones, and
  a job none of them can take waits instead of running elsewhere. Python: `@ncompute.remote(computers=["desk"])`.
- Rerun only what failed: a batch or sweep with failed items or trials says how many succeeded and offers
  **Rerun N items**, which keeps the same settings and runs only those. The finish notification says how many
  items or trials succeeded.
- Find your way in five sections: Home, Run jobs, My group, This PC and Settings, with each section's pages as tabs.
- See in plain language why a job is waiting, computer by computer, and who can change it.
- Game mode: no new shared work starts while a game or other full-screen app is open, and running shared work moves
  to another computer. Optionally share only while you are away from the computer.
- Get a desktop notification when a job you submitted finishes, fails or is cancelled.
- See where a job would run and about how long it takes before you submit it.
- See group hosts on your local network, and join a host whose address changed with your existing join code.
- Post-quantum protection: connections between computers and to the group host use the hybrid X25519MLKEM768 key
  exchange, so recorded traffic stays private against future quantum computers. Older versions still connect.
- Peer connections recover within seconds after a network change (another Wi-Fi, a cable, a new address).
- Backup host: on the hosting computer, choose another computer in your group as its backup host
  (*My group → Groups & invites*). It keeps a copy of the group, and when the host is away you can
  host the group from that computer with the same join codes. Computers on the network move to it
  by themselves, and the old host joins it as a member when it comes back. Jobs and job history
  stay on the old host.
- Computers follow their group host to a new address on the local network without a new join code.
- Python SDK: `@ncompute.remote` runs a function from your own Python code on your group's computers
  through the Ncompute app, with `.submit()` and `.map()` for several calls at once. Arguments and
  results are JSON only.

### Fixed
- Updating the app's engine keeps its job environments (no second import of the PyTorch archive,
  no re-download from other computers). If the update cannot be applied in place, the engine is
  installed fresh as before.
- Control-plane lease tests no longer depend on a 2-second wall clock and pass on a busy machine.
- Development dependencies: vitest 5; Tailwind 4.3 no longer pulls in tar (npm audit reports no vulnerabilities).

## [0.3.0] and earlier

### Added
- Run reviewed Python project folders. Each run keeps a group-scoped snapshot and downloadable outputs.
- Run image or CSV batches with independent retries. Compare experiment sweep results by parameter combination.
- Browse job history, download files and log tails, and rerun with editable settings and saved inputs.
- Keep a group online from the Windows system tray and use the tray to invite computers or pause sharing.

### Fixed
- Require live job assignments for worker inputs and reject cross-group object references and expired execution leases.
- Keep checkpoint and output access inside the worker workspace, and cap workload logs in memory and on disk.
- Protect the browser development bridge with a preview token and reject redirects or invalid TLS pins on control-plane connections.
- Bound password verification and device challenges, and remove expired credentials from the host database.
- A fresh desktop group can run its first CPU Python job without another computer supplying the worker image.
  The installer includes the pinned Python worker. New hosts start with preset CPU and memory limits and sharing
  stays paused until the owner turns it on.

### Added — automatic, signed app updates (ADR-0020)
- The app checks for a newer release 20 s after start, every 4 hours and on demand (Settings → About & updates), shows
  **Update to x.y.z**, downloads with progress, verifies the developer's signature (Tauri updater, Ed25519 public key
  built in), stops its agent gracefully (jobs move on) and restarts on the new version. `logs\update.log` records each
  step.
- Releases are delivered by the group host: `nc-control-plane --updates-dir` serves `latest.json` and the installer to
  authenticated devices; the agent relays them to the app on loopback (`/v1/update/manifest`, `/v1/update/files/…`).
  Online for everyone: the app also checks the latest GitHub release of the public, releases-only repository
  `sagar2142/ncompute-releases` (another https address with `NC_UPDATE_URL`); the newest signed release wins.
  `release.ps1` checks GitHub first, then uploads the release (installer, signature, `latest.json`) with the
  GitHub CLI; its page is the download page for new users.
- `scripts\release.ps1 -Version x.y.z -Notes …` builds, signs and publishes a release; every installer build is
  signed with the developer key from `%USERPROFILE%\.ncompute\updater` (password DPAPI-protected). Runbook:
  `docs/runbooks/releasing-updates.md`.

### Added — accounts, live conditions of every computer, a fixed app layout (ADR-0019, ADR-0010 update)
- **Accounts in the app**: signed out, the app shows *Sign in* / *Create account*; the first run is welcome → engine →
  your account (with the join code) → job environments (`POST /v1/account/auth`). Account page (profile, password
  change, sign out) and an account menu in the top bar. Signing out pauses sharing and ends the session on the host.
- **Control plane accounts**: `POST /v1/auth/logout`, `POST /v1/me/password` (ends other sessions), `POST /v1/me/claim`
  (device accounts made by join codes get a real email and password once), password rules (10–128 characters, no
  common or email-based passwords), sign-in limits (5 wrong passwords per account / 20 per address per 15 minutes,
  10 sign-ups per address per hour, `429 RATE_LIMITED`), client addresses from the connection.
- **Group management**: owners remove members (`DELETE /v1/rooms/{id}/members/{account}`; the member's computers
  leave with them) and computers from the Groups page; members may leave; the owner cannot be removed.
- **Agent**: a session the host no longer accepts is forgotten and the app asks to sign in again (devices keep
  working with their own keys); status reports the account name, device accounts, an ended session and the last
  email used; join codes no longer create device accounts.
- **Computers page**: a card of live conditions per computer (processor load and temperature, memory, graphics load,
  temperature and memory, power and battery, what it shares, the measured link to this computer) and a detail view
  with charts recorded while the app is open, per-part health with limits, shared capacity, hardware, network links
  and job environments. Home lists each group computer with its conditions.
- **Layout**: fixed sidebar and top bar, only the page area scrolls (never sideways); one page container and column
  grid on every page; the sidebar collapses to icons below 1120 px; no pill or capsule shapes (square-cornered tags,
  switch, bars); consistent page titles (Computers, Capacity, Jobs, Hardware).

### Changed — join with a code only, no sign-in (ADR-0023)
- The app no longer has sign-in, sign-up or password screens. A computer joins with the join code and its owner's
  name; the agent creates its account on the group host (random password, DPAPI-protected) and signs in again by
  itself when a session ends, repeating the failed request. "Disconnect" replaces "Sign out" and lasts until a join
  code is pasted again; rejoining keeps the same account.
- The group host accepts device accounts again.

### Fixed
- The control plane's audit chain was reported broken for entries written since the MongoDB driver was added: their
  hash used serde_json's insertion order while PostgreSQL's jsonb reorders keys. Details are hashed with sorted keys.
  Entries written by the affected builds (2026-11-24) cannot be verified on an existing host database.

### Added — a built-in account server switch (ADR-0022), off
- Releases can carry an Ncompute account server address (`release.ps1 -AccountServer https://...`, compiled in as
  `NC_ACCOUNT_SERVER`): a computer that never joined a group then signs up and signs in through that server without a
  join code, and the app stops asking for one. Off in 0.1.5; verified against a stand-in server on loopback.
- Laptops without a graphics card: `NC_IGNORE_GPUS=1`; checked that detection, the engine, job environments, sharing
  limits, screens and placement all work CPU-only.

### Fixed
- Manifest hashes depended on serde_json's map order, which the MongoDB driver changes for builds that include the
  control plane: job environments then failed to load on newly joined computers. Keys are sorted explicitly and
  received manifests are stored verbatim.

### Added — account copy to the developer's MongoDB (ADR-0021)
- With `NC_MONGODB_URI` set (stored DPAPI-encrypted by `scripts\set-mongodb.ps1`, passed by `lan-host.ps1`), the
  control plane copies account activity to MongoDB database `ncompute`: `users` (email, name, created, last sign-in,
  sign-in count) and `events` (register, login, logout, password change, claim). Existing accounts are copied at
  start. Never copied: passwords, hashes, tokens, IP addresses. Background queue: sign-in never waits for MongoDB.
  The connection string is never logged (only the server name). The sign-up form says that name, email and sign-in
  times may be shared with the developer.

### Security — end-to-end review (2026-11-24)
- **A computer removed from a group kept its running jobs** (it could keep renewing their leases, receive their data
  and report results): lease renewal, completion, checkpoint registration and object publishing now also require
  the device to still be in the job's group, and removing a computer or a member ends its leases there at once, so
  the jobs continue on other computers from their checkpoints (`a_device_removed_from_the_room_loses_its_executions`).
- Request and response types that carry passwords, bearer tokens or join codes print them as `<hidden>` in any
  debug output (`redacted_debug!`), so a future log line cannot leak one.
- Verified on the running system: the agent API refuses calls without its token, with a foreign `Host` header
  (DNS rebinding), from the network (loopback only), bodies over 2 MB and path tricks in update downloads, and sends
  no CORS permissions; the group host refuses every user and device endpoint without a login, TLS below 1.3, plain
  HTTP and bodies over 2 MB; no password or token appears in any log; the session token is stored DPAPI-encrypted;
  devices cannot act for other devices; migrations only target computers in the job's group; peers can only obtain
  the pinned job environments.

### Fixed — found by the first run across two laptops
- A wrong current password on a password change answered 401, which the agent took for an ended session and signed
  the owner out; it is 403 now, and the agent treats only the host's session check as an ended session.
- A checkpoint saved while the control plane restarted was never registered (no retry), so a migration in flight
  rolled back (scenario 14). Registration now retries for up to 45 s on network errors and 502–504, and the control
  plane answers a repeated registration with the checkpoint it already has (previously a second, dangling id).
- Some laptop GPU drivers report impossible board power (590 W on an 80 W RTX 4060 Laptop GPU): readings above 1.5×
  the enforced limit are dropped.
- Turning WSL on reported success when Windows' installer failed or the prompt was declined: the exit code is now
  checked (cancelled, failed with code N, restart needed); old `wsl.exe` builds without `--no-distribution` fall back
  to enabling the two Windows features plus `wsl --update`; virtualization turned off in the firmware is reported as
  such, with what to change, instead of "turn on WSL" again.
- Scenario 16 compared GPU results bitwise across different GPU models; CUDA picks different kernels per
  architecture, so across models the final loss must now agree to 1e-4 (bitwise on the same model, as before).

### Added — the app works on its own (ADR-0017, ADR-0018)
- **Ncompute engine**: a minimal Debian root filesystem with the open-source Docker Engine 29.9.3, containerd, runc
  and NVIDIA CDI tools (`deploy/engine`, `scripts/build-engine.ps1`, ≈ 92 MB compressed). The agent imports it as a
  per-user WSL 2 distro and runs it while it runs (`crates/nc-engine`, `--engine ncompute --engine-bundle`): Windows
  drives not mounted, interop off, only the job folder mounted, engine API on 127.0.0.1 over mutual TLS with
  certificates generated per start, GPU as the CDI device `nvidia.com/gpu=all` plus `CUDA_VISIBLE_DEVICES`. Turning
  WSL on (administrator prompt), upgrade by re-import, restart and remove are agent API calls.
- **Job images from peers**: `images.lock.json` pins each standard image's id (`scripts/image-lock.ps1`); a device
  missing one asks connected peers (`ImageCatalogQuery`/`ImageCatalog` on the peer fabric), a holder exports it into
  its CAS once, the archive is fetched multi-source, checked against the lock before `docker load` (id, no other
  names) and after (image id). Exports in use are kept from garbage collection.
- **Pinned HTTPS for a self-hosted control plane**: `nc-control-plane --tls-dir` (own key, `pin.txt`, TLS 1.3,
  bounded handshakes); the agent's client accepts only the pinned key (`control_plane_pin` on sign-in).
- **Join codes**: one string with the control plane's address, 128-bit key pin and room invite (check bytes for
  typos); `POST /v1/rooms/{id}/join-code`; `POST /v1/onboard/join` signs in with a device account (random password,
  DPAPI-protected), joins, turns sharing on with modest limits and shares the device.
- **Desktop app**: starts its bundled agent and engine when opened and stops them gracefully when closed
  (`POST /v1/agent/shutdown`); first-run onboarding (welcome, engine checks with one-click WSL, join code, job
  environment progress); new Home page; Engine page; top bar with sharing switch and Stop everything; regrouped
  navigation; "Invite a computer" dialogs. NSIS per-user installer (`scripts/build-desktop.ps1`) whose uninstaller
  removes the engine.
- `scripts/lan-host.ps1` hosts over HTTPS and prints a join code; the device kit is gone (the app replaces it).

### Added — Phase 12 (distributed object memory)
- Named, immutable objects: a workload fills `/nc/out/objects/<name>/`; on success its agent stores the directory
  in the content-addressed store and publishes it (`POST /v1/executions/{job}/{epoch}/objects`, fenced). Scope: the
  job, or the DISTRIBUTED group of a stage.
- Consumers list `spec.objects`; they are placed only when every object exists (placement prefers devices holding
  the bytes); their agent fetches them peer-to-peer (`GET /v1/jobs/{id}/inputs`) and mounts them read-only at
  `/nc/in/objects/<name>`. A group's reduce stage inherits its partitions' objects.
- Pin: `POST /v1/jobs/{scope}/objects/{name}/pin` replicates an object to a device (`ReplicateObject`).
- Objects follow checkpoint retention (retain lists, GC, dropped-replica reports); `objects`/`object_replicas` tables;
  `JobView.objects`; SDK `ncompute.objects` (`output_dir`, `input_dir`, `inputs`); desktop lists published objects.
- System test `17-objects.mjs`.

### Added — Phase 6 (GPU workers on Device A)
- `ncompute/worker-pytorch:2.5-cu121` image (CUDA 12.1 PyTorch, prewarm-capable; CUDA cache in `/tmp`, deterministic
  cuBLAS workspace).
- `tests/e2e/train.py` trains on the granted GPU with `TRAIN_DEVICE=cuda`; system test `16-gpu-migration.mjs`
  (GPU training migrated mid-run, compared bitwise to an uninterrupted GPU run); executor test of a granted GPU in the
  hardened sandbox.

### Fixed — found by the Phase 6 runs
- Migration destinations started without the job's GPU (`Prewarm`/`PrepareRestore` had no GPU; present since Phase 8):
  the scheduler's choice is now stored (`migrations.dest_gpu_index`), sent with both commands, recorded on the
  destination's execution and counted by placement.
- A destination whose workload exited before `restore()` waited until the migration was aborted; it now fails at once.
- Memory-pressure moves could pick a destination under the same pressure (ping-pong); they now need a HEALTHY one.
- Worker images copy the pure-Python SDK in directly: rebuilding after an SDK change needs no network.

### Added — Phase 5 (distributed CPU jobs, result aggregation)
- `partitions: k` (2..256) with mode `DISTRIBUTED`: the job becomes a **group** (never placed) and k **partition**
  jobs, each an ordinary job (placed, leased, fenced, retried, checkpointed, migratable) with `NC_PARTITION` and
  `NC_PARTITIONS`. Optional `reduce: true` runs a reduce job over the partition results
  (`/nc/in/partials.json`, `NC_REDUCE=1`); otherwise the result is `{"partitions": [...]}` in partition order.
  A partition that fails for good fails the group and cancels the rest; cancelling the group cancels its stages.
- Jobs table: `kind`, `parent_id`, `partition`; `JobView.kind/parent_id/partition/children`.
- Python SDK: `ncompute.partition()`, `ncompute.shard_range(n)`, `ncompute.is_reduce()`, `ncompute.partials()`.
- Desktop: partitions and reduce in the submit form; stages with per-partition progress on a group.
- System test `15-distributed-map.mjs`.

### Added — Hardening (between phases; see `docs/benchmarks/hardening.md`)
- **Destination pre-warming:** new migration state `DEST_PREPARING`. The destination starts its sandbox (`Prewarm`
  command) and the workload waits in `restore()` (`NC_RESTORE_WAIT`, event `restore_waiting`) while the source keeps
  running; the source is asked to pause only once the destination is warm. Interruption 0.6–0.8 s (was 5.8–6.5 s).
  Images declare support with the label `com.ncompute.prewarm=1`; others migrate cold.
- **Owner upload cap** (`network.max_upload_mbps`) enforced on everything a device serves: chunks and link probes
  share one GCRA limiter (`nc_transfer::UploadLimiter`), so measured links reflect the cap.
- **Checkpoint retention and garbage collection:** the control plane keeps replicas of the newest 3 checkpoints per
  job (`--checkpoint-retain`) and releases a finished job's replicas after 1 h (`--checkpoint-linger-s`); heartbeat
  responses carry the `retain` list. Agents mark-and-sweep their store every 5 min (1 h grace; dedup hits refresh
  object mtimes), evict the oldest replicas above the owner's `storage.max_bytes` (never in-use or recent data) and
  report dropped replicas (`dropped_checkpoints`). Local API `GET /v1/storage`.
- **DPAPI:** on Windows the device key (`device.key.dpapi`) and the stored session token are encrypted for the current
  user; plaintext keys from older builds are migrated, overwritten and removed (same fingerprint).
- **Egress filtering** (ADR-0015): workloads with network get their own internal Docker network; the only way out is
  the agent's egress proxy (`ncompute/egress-proxy:1`): HTTP(S) on 80/443 to public addresses only, checked after
  resolution; optional owner allow-list `workloads.egress_allow`.
- **Peer key trust** (ADR-0016): agents pin each peer's key on first use per device ID and refuse a changed key
  (critical alert); owners compare safety codes and mark peers verified (Security page); strict mode
  `network.require_verified_peers`. Local API `GET /v1/peers/trust`, `POST /v1/peers/{id}/verify`.
- **Relay:** per-source-IP (20/s, burst 40) and global (2000/s) reply limits on the STUN/allocation port
  (`--per-source-rps`, `--main-reply-rps`); relayed peers are upgraded to a direct path when one appears.
- **Rebalancer:** triggers `memory_pressure` (memory ≥ 90% for 30 s, safety) and `imbalance` (the job runs at < ⅔ of
  another healthy device's measured speed); measured per-device speeds per workload class (`device_speeds`) feed
  placement ECT and the migration cost model.
- Desktop: Network card on Resource sharing (upload cap, relay, verified-only), allowed destinations for workload
  network, checkpoint store usage, Peer keys card on Security, new trigger names and the `DEST_PREPARING` step.
- System tests: `00-setup.mjs`, `13-partition.mjs`, `14-cp-restart-migration.mjs`, `run-all.mjs`,
  `scripts/e2e-up.ps1` / `e2e-up.sh` (isolated environment, never the real agent's data), nightly CI workflow.

### Fixed
- A command acknowledgement lost during a control-plane outage left its migration waiting for the 3-minute timeout;
  agents now retry acks for up to 5 minutes.
- A migration whose source execution ended (completed, cancelled, rejected, lease lost) before the source paused is
  abandoned at once and its destination released, instead of waiting for a timeout.
- Placement now counts resources held by a migration destination that is pre-warming.

### Added — Phase 9, part 2 (NAT traversal)
- `nc-transport`: the fabric owns its UDP socket and demultiplexes it (QUIC with the fixed bit never greased;
  STUN, relay control and punch datagrams on a side channel), STUN client, hole punching, relayed connections
  with end-to-end pinned TLS, `relayed` flag on links.
- `nc-relay` crate (STUN Binding, relay control, signed per-pair tickets, relay server) and the `nc-relay`
  service (`services/nc-relay`): session per device pair, forwarding only between bound sides, rate cap,
  session limit, idle timeout, fixed session port range.
- Control plane: `--relay-addr` / `NC_RELAY_SECRET`; heartbeat responses carry per-peer relay tickets and STUN
  servers (ADR-0014).
- Agent: server-reflexive candidates, punching, relay fallback after 8 s (owner's `allow_relay`), test flag
  `--force-relay`. Desktop shows direct vs relayed links.
- Runbook `docs/runbooks/relay.md`.

### Added — Phase 9, part 1 (measured links, faster transfers)
- `nc-transfer` crate (moved out of the agent, now unit-tested with real QUIC fabrics and CAS stores):
  multi-source fetch with a shared work-stealing queue, per-batch BLAKE3 verification, requeue on corrupt,
  missing, or vanished holders, adaptive batch size, 2 requests in flight per holder.
- Peer protocol: `FetchChunks`, `BandwidthProbe`, `ProbeData` (ADR-0013).
- Agents probe each connected peer (4 MiB, lowest priority, on connect and every 15 min, only while sharing;
  holders rate-limit to one probe per peer per 2 min) and report measured links in heartbeats.
- Placement and migration use measured links: a device holding the checkpoint pays no transfer, others pay
  for the best measured link from a holder (`link_measured` in every score); re-grants count the checkpoint
  size. The rebalancer's transfer cost states its basis (replica, measured link, or fallback).
- e2e `12-links.mjs` (probes reach the control plane); `10-auto-migration.mjs` honours `REPLICAS`.

### Added — Phases 10–11 (temperature-aware balancing, automatic migration)
- Heartbeats carry a per-subsystem health digest (state, since, metric, critical threshold, seconds-to-critical)
  and a CPU slowdown factor; the agent sends one immediately when the health engine asks for a migration evaluation.
- Scheduler: thermal headroom per device (CPU + granted GPU). < 10 °C to critical is a hard filter; a graded
  penalty up to 0.5 below 25 °C makes the cooler of two otherwise equal devices win.
- Control plane rebalancer: sustained THROTTLING, predicted critical (< 120 s) and low battery move checkpointable
  work through the same path as manual migrations. Guards: HEALTHY destination for performance moves, 3
  confirmations, 10-minute per-job cooldown, one migration per device, hourly budget, gain > 1.25 × cost.
  Decision log (`rebalance_decisions`, `GET /v1/rooms/{id}/rebalance`) records why work moved and why it did not.
- `nc-migration::policy`: trigger detection, rate-based remaining-work estimate, cost model with safety override,
  anti-thrashing guards (pure, unit-tested).
- Agent drain: owner revocation (10 s) and CRITICAL (5 s, only if the last checkpoint was measured faster) save
  and pause checkpointable workloads before stopping them, so the job resumes elsewhere without losing that work.
- Desktop Migration page: AUTOMATIC/MANUAL tag, the cost model behind each automatic move, rebalancer decision log.
- Control plane flags: `--no-rebalance`, `--rebalance-interval-s`, `--throttle-sustain-s`, `--migration-cooldown-s`,
  `--migration-budget-min-per-hour`.
- Agent sends a heartbeat as soon as its overall health changes, so placement and the rebalancer see current state.
- e2e scenarios `10-auto-migration.mjs` and `11-drain.mjs` (revocation and CRITICAL drains); `train.py` pacing via
  `TRAIN_STEP_SLEEP_S` (does not change computed values).

### Changed
- Manual and automatic migrations share `start_migration`; starting now fails cleanly if the job changed state.
- "No eligible device" explanations name each device and why it was filtered.

### Fixed
- Flaky lease test read the live `waiting_reason` instead of the durable execution record.

### Added — Phases 7–8 (checkpoints, live migration)
- `nc-cas`: content-addressed store (FastCDC, BLAKE3, zstd, atomic writes, verified reads, path-safe restore).
- `nc-migration`: 13-state migration state machine, rollback rules, migration cost model.
- Control plane: checkpoint registration fenced by epoch, replication to other room devices, device command
  channel (checkpoint / prepare-restore / resume / abort / replicate), migration coordinator with epoch-CAS
  ownership transfer and automatic rollback, restore sources for re-granted jobs, migration timeout sweeper.
- Agent: control-file checkpoint requests with `checkpoint_ready` handshake, CAS ingest, peer-to-peer checkpoint
  transfer over QUIC (dedup + resume), held migration destinations, periodic checkpoints.
- Python SDK: `ncompute.checkpoint.Checkpointer` and `ncompute.torch` (full training-state save/restore);
  `ncompute/worker-pytorch:2.5-cpu` image.
- Desktop: Migration page (migrate running jobs; 13-step timeline; checkpoint/transfer/restore/interruption metrics).
- Verified: migrated and failed-over PyTorch runs finish **bitwise identical** to an uninterrupted run.

### Fixed
- Checkpoint requests no longer use SIGUSR1 (killed workloads before/after handler installation: exit 138).
- Devices that just lost a lease are not re-granted work until they heartbeat again.
- Restore prefers the newest checkpoint with a reachable holder.

### Added — Phases 3–4 (sandboxed remote execution, leases, scheduling)
- `nc-executor`: hardened Docker sandbox (non-root, read-only root, cap-drop ALL, no-new-privileges,
  NanoCpus/memory-without-swap/PID limits, tini init, no network by default, workspace-only mounts),
  owner-scoped container labels, OOM detection, usage sampling, `##NC` line protocol.
- `nc-scheduler`: hard filters with reasons, ECT scoring with thermal/load/reliability/sensor penalties,
  LOCAL/REMOTE/pin semantics, WARM admission (checkpointable or ≤ 10 min), placement p95 0.013 ms at 64 devices.
- Control plane: jobs, execution leases with epoch fencing (CAS grant, renew, complete, reject), lease reaper,
  long-poll assignments with a `valid` set for fast fencing, retries with OOM exclusion, decision log.
- Agent: local admission (owner policy wins), lease renewal with local monotonic deadline (self-fencing),
  lease file for the in-sandbox supervisor (ADR-0011), emergency stop / revocation / CRITICAL health now stop
  containers, crash reconciliation.
- Python SDK `ncompute` (progress, result, `ncompute.supervise`) and `ncompute/worker-python:3.12-cpu` image.
- Desktop: Workloads page (submit, live jobs, executions per epoch, scheduler explanation, logs, result).

### Fixed
- WARM admission now matches the documented rule (checkpointable **or** short), in scheduler and agent.
- A re-granted job no longer shows the previous execution's progress.

### Added — Phase 2 (secure peer networking)
- `nc-proto`: generated `ncompute.v1` types; length-delimited framing with a pre-allocation size limit.
- `nc-transport`: QUIC (Quinn) fabric with mutual TLS 1.3 and pinned SPKI fingerprints, one connection per peer
  pair, prioritized channel streams, heartbeat datagrams, network monitor (RTT percentiles, jitter, QUIC path
  RTT/loss/cwnd, throughput, reconnects).
- Control plane returns the authorized peer set (devices sharing a room, online, not revoked) in heartbeat
  responses; agents pin exactly that set, so removal or revocation tears down live connections.
- Agent: `--quic-bind`, candidate advertisement, `/v1/peers`, `/v1/peers/{id}/ping`, remove device from room.
- Desktop: measured peer links on Dashboard and Performance (with ping probe).

### Added — Phase 0 (foundations)
- Modular Rust + npm monorepo; CI (Linux + Windows, Postgres service, cargo-deny, desktop, Python).
- Architecture documents 00–08, ADR-0001…0010, threat model, test strategy, capability matrix, roadmap.
- Peer data-plane protobuf contract `proto/ncompute/v1/peer.proto`.

### Added — Phase 1 (desktop, control plane, agent, real telemetry)
- `nc-core`: domain model (ids, epochs, hardware/telemetry, health, five-layer resources, sharing policy, jobs).
- `nc-telemetry`: real hardware discovery and sampling: sysinfo, NVML (no CUDA toolkit), Windows PDH
  (processor performance, performance limit, ACPI thermal zones), Win32 power status, Linux hwmon/
  thermal_throttle/cpufreq/RAPL/power_supply. Fault-injection overrides are labelled SIMULATED.
- `nc-health`: hardware health engine with hardware-derived thresholds, owner caps, hysteresis,
  trend prediction, and admission control.
- `nc-resources`: five-layer capacity view and a reservation ledger (property-tested).
- `nc-identity`: ECDSA P-256 device identity, SPKI fingerprints, challenge signatures.
- `nc-agent`: telemetry thread, local API (loopback, token, Host check), SQLite state, sharing
  policy, emergency stop, control-plane sign-in/registration/heartbeat.
- `nc-control-plane`: accounts (Argon2id), hashed session/device tokens, device registration and
  challenge auth, revocation, compute rooms and invites, hash-chained append-only audit log.
- Desktop app (Tauri 2 + React + Tailwind): Dashboard, Hardware, Devices, Compute rooms, Resource
  sharing, Performance, Security. Workloads and Migration are clearly marked as not yet available.
