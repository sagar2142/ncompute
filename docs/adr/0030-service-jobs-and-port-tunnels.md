# ADR-0030: Service jobs and port tunnels

- Status: accepted
- Date: 2026-12-10
- Owners: control plane, agent, executor, SDK, desktop

## Context
Every job so far ran to completion: it read its inputs, wrote outputs and a result, and ended.
Several things members want from a group do not fit that shape. JupyterLab on the computer
with the GPU, a chat model that everyone in the group can call, or a small web app or API a
member is building all keep running and need to be reached while they run.

Workloads have no network interface besides loopback, or only a route to the egress proxy
(ADR-0004, ADR-0015). The agent publishes no ports, and computers in a group reach each other
only over the peer fabric: QUIC with pinned mutual TLS between registered devices (ADR-0006,
ADR-0016). Publishing container ports on the LAN, or giving workloads inbound network access,
would undo both properties.

## Decision
- **Spec.** `JobSpec.service = { port, share }`. The workload listens on `127.0.0.1:<port>`
  inside its sandbox. The port must be 1024–65535. `share` is `me` (the default: only devices
  of the account that submitted the job) or `group` (devices of every member who may run jobs;
  viewers excluded). A service runs until it is stopped, cancelled or exits. It runs as one
  job: it cannot be split, batched or swept, and it does not install packages. Notebooks and
  models save no checkpoints, so they are never paused to make room (ADR-0028).
- **Relay inside the sandbox.** For each connection, the agent that runs the job starts a small
  relay with `docker exec`: Python's standard library in isolated mode (`python3 -I`), as the
  sandbox user, under the job's limits, working directory `/`. It connects to the port on the
  sandbox's loopback and copies bytes between that socket and its stdin and stdout. It first
  writes one status line: `OK`, or `ERR <reason>` if nothing listens yet. Nothing is published
  and the sandbox's network is unchanged.
- **Tunnel.** A member's agent opens a forward: it listens on a port of its own loopback
  (`POST /v1/jobs/{id}/service/open`). Each accepted connection becomes a stream on the peer
  fabric's `CHANNEL_TUNNEL` to the device that holds the job's lease. It goes straight into
  the sandbox when this device runs the job. The forward follows the job if it moves, and
  closes when the job ends. Closing it also cuts the connections already open (since 2026-12-15:
  a program that kept its connection could go on using a closed address). An agent keeps a
  bounded number of forwards.
- **Access.** The serving agent asks the group host for every new stream:
  `GET /v1/jobs/{id}/service/peers/{device}`. The host answers allowed, with the port, only
  for a device that is not revoked, belongs to an account allowed by `share`, and asks about a
  running service. The agent reuses an allowed answer for 30 s and a denied one for 5 s. An open
  connection is checked again every 31 s, just after the cached answer expires. When access has
  ended (the member left, the device was removed, the job moved or ended), the connection is
  cut and audited as `service.cut`.
- **Stop and keep files.** `POST /v1/jobs/{id}/stop` marks a running service as stopping. The
  holder learns it from its next lease renewal (fenced like every renewal), sends SIGTERM and
  SIGKILL after 30 s, and reports the exit as a success. Outputs are collected and objects
  published, as for a job that finished: a notebook's files, or a downloaded model. A service
  that has not started is cancelled. If its agent does not act within 90 s (an older agent, or
  a computer that went away), the host cancels it.
- **Readiness.** `GET /v1/jobs/{id}/service` on the member's agent reports whether the port
  accepts connections (a relay probe), so the CLI, the app and the VS Code extension open the
  browser only once it does.
- **Built on it.** `ncompute notebook` (JupyterLab with a fresh token, `share: me`),
  `ncompute model` (an OpenAI-compatible server for a model the group downloaded once,
  `share: group` by default) and `ncompute run --serve PORT` for anything else.

## Security
- A member can reach only the declared port of a service job, inside that job's sandbox. The
  serving device exposes nothing else, and the workload still has no network of its own.
- The traffic is carried on the peer fabric, so it is encrypted and authenticated between
  registered devices. The forwards listen on loopback only.
- Any process on the member's computer can connect to a forward's loopback port while it is
  open. Services that hold data (a notebook) carry their own token. The model API has no key:
  anyone in the group with `share: group` may use it, and that is the point of sharing it.
- The serving agent checks access with the group host, not with the requesting device, so a
  device cannot claim access it was not given. Withdrawn access ends open connections within
  about a minute.

## Consequences
- Long-running, interactive work is possible without changing the network model: no inbound
  ports, no workload network.
- Every connection costs one `docker exec` and a Python process in the sandbox. That is fine for
  notebooks, model APIs and development servers. It is not meant for thousands of short
  connections a second.
- Services hold their computer's capacity until stopped. The app and the CLI show them as
  running and offer **Stop and keep files**.

## Alternatives considered
- **Publishing container ports on the LAN.** Exposes the workload to the whole network,
  outside the group's identity and access checks.
- **A network namespace route into the sandbox.** Would give workloads a network interface and
  needs privileges per platform. The `docker exec` relay works with every container engine and
  runtime the agent supports.
- **Access decided by the requesting agent.** A modified agent could claim any access. The
  serving side asks the group host instead.
