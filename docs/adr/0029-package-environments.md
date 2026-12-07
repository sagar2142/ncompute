# ADR-0029: Package environments

- Status: accepted
- Date: 2026-12-07
- Owners: control plane, agent, SDK, desktop

## Context
Jobs run in fixed images (Python 3.12, PyTorch, Node.js 26) without network access. A job that
imports `pandas` or `requests`, or a Node.js project with a `package.json`, could not run unless
its author vendored every dependency into the project folder. Turning on network access for
workloads (`allow_network`) would let each job download its packages itself, but then every job
on every computer downloads them again, and the owner has to allow general web access to run
anyone's code with it.

The group already moves immutable data between its computers: objects (Phase 12) are published
by a job, stored content-addressed, fetched peer-to-peer from their holders and mounted
read-only, and placement prefers computers that already hold them.

## Decision
- **Spec.** `JobSpec.packages` is `{ kind: python | node, manifest, lock? }`: Python
  requirements (requirements.txt lines) or a Node.js `package.json` (with an optional
  `package-lock.json`). Only packages from the public registries are accepted: no option lines
  (`-r`, `-e`, `--index-url`, ...), URLs, Git, file, link or workspace references. Python lines
  may carry `--hash=` options (pip-compile). Node.js packages need the Node.js image.
- **One environment per group, image and packages.** The key is BLAKE3 over the kind, the image
  and the canonical packages (Python requirements without comments, sorted, without duplicates;
  `package.json` and lock as given). `environments` (migration 0018) keeps one row per group and
  key, pointing at the job that installs it.
- **Installing.** When a job with packages is submitted (or placed and its environment is
  missing), the control plane creates an installing job in the same group, submitted as the same
  member, at the same priority: the job's image, 1 core, 1 GiB, `spec.installs = kind`. It runs
  `pip install --target` (or `npm install`/`npm ci --omit=dev --ignore-scripts --no-bin-links`)
  and publishes the result as its object `env`. The Node.js image leaves npm out, so the job
  fetches one pinned npm release from the registry and checks it against its published SHA-512
  before running it; the image (and its pinned id in `images.lock.json`) is unchanged. It appears in the job history like any job, with
  its log. Users cannot submit `installs` themselves.
- **Who installs.** A new owner permission, `workloads.allow_package_installs` (off by default:
  it uses the computer's connection), lets a computer run installing jobs; nothing else does
  (an agent from before this change never reports it, and would run the install without
  network). Their network goes through the egress proxy with only the registries' hosts
  allowed: `pypi.org`, `files.pythonhosted.org` and `registry.npmjs.org`. A computer has one
  proxy, recreated when its allow-list changes, so the list depends on the owner's settings,
  not the job: when the owner also allows network workloads to some hosts, the proxy allows
  those plus the registries; to any host, any host.
- **Using it.** A job with packages is placed only once its environment's object exists with a
  holder. Its computer fetches it like an object input (peer-to-peer, verified, multi-source) and
  materializes it at `/nc/in/env` (Python, prepended to `PYTHONPATH`; a `sitecustomize.py` in the
  environment makes Python read its `.pth` files) or `/nc/in/node_modules` (Node.js, found from
  `/nc/in/project` and `/nc/in` by both `require` and `import`; also on `NODE_PATH`). The
  computer then registers as a holder (`POST /v1/objects/{id}/held`), so placement prefers it
  next time and other computers can fetch from it.
- **Failure.** If the install fails, the jobs waiting for it fail with its error and the
  installing job's ID. The next job submitted with the same packages installs again. While the
  install waits (for example, no computer allows package installs), the waiting jobs say so.
- **Retention.** An environment used in the last 14 days keeps its object, whatever the object
  retention otherwise says. After that the object is released and the next job installs it
  again. Holders follow the usual storage cap (oldest copies evicted first).
- **Interfaces.** Job editor: a Packages card (a list, or the project folder's
  `requirements.txt` / `package.json`). `ncompute run` uses the folder's file by default
  (`--packages`, `--requirements`, `--no-packages`); `%%ncompute --packages` and
  `--requirements`; `@ncompute.remote(packages=[...])`. The job view shows the environment
  (packages, ready or installing, size, copies).

## Security
- Installing runs package code (Python build backends for source distributions; `npm` lifecycle
  scripts are skipped) in the same sandbox as any job: non-root, read-only root, no capabilities,
  its own network reaching only the registry through the filtering proxy. It holds no other data
  than the package list.
- The jobs that use an environment still run without network. They get the environment
  read-only.
- The permission is separate from `allow_network`, so an owner can contribute installs without
  allowing workloads general web access, and it is off until the owner turns it on.
- A group member can make a computer that allows installs download any public package. That is
  the trust a group already places in members, whose code runs on its computers.
- The environment is an object of the group: only the group's computers can fetch it or register
  as its holders.

## Consequences
- The packages are installed once per group and image, not once per job or computer; the bytes
  travel between the group's computers, not from the internet each time.
- An environment is built for one image and for the processor architecture of the computer that
  installed it. A group that mixes x86-64 and ARM computers can get wheels that do not load on the
  other architecture: not handled yet.
- Packages that need a compiler or system libraries (a source distribution with C code) fail to
  install: the images have no build tools. Wheels and pure-Python packages work.
- `npm` packages that need their install scripts (some native modules) do not work; pure
  JavaScript packages and those shipping prebuilt binaries as optional dependencies do.
- Scripts installed into `bin/` are not on `PATH`; run them as `python -m tool`.
