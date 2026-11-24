# ADR-0015: Workload egress through a filtering proxy on an internal network

- Status: accepted
- Date: 2026-11-22
- Owners: security, execution

## Context
Workloads run with no network by default. An owner may allow network access
(`workloads.allow_network`), for example to install packages or download a dataset. Until now
such a workload got Docker's default bridge: full outbound access, including the owner's LAN
(router admin pages, NAS, printers), the host itself and cloud metadata addresses
(threat T3). Most devices run Docker Desktop on Windows, where the engine lives in the WSL2 VM
and the agent cannot program a host firewall for container traffic.

## Decision
- A workload with network access gets **its own internal Docker network** (no gateway). Jobs
  never share one, so workloads cannot reach each other.
- The agent runs one **egress proxy** container per device (`ncompute/egress-proxy`, a small
  standard-library Python server, `deploy/docker/egress-proxy`). It sits on the default bridge
  and is attached to every job network as `nc-egress`. The workload gets `HTTP(S)_PROXY`
  pointing at it.
- The proxy allows `CONNECT` and absolute-form HTTP only, on ports 80 and 443. It resolves the
  name itself, **refuses if any address is not globally routable** (private, loopback,
  link-local including 169.254.169.254, CGNAT, multicast, IPv6 ULA), and connects to the checked
  address, so DNS rebinding cannot slip in between check and use. With an owner allow-list
  (`workloads.egress_allow`: `example.com`, `*.example.com`), other names are refused before
  resolution. Every decision is logged.
- The proxy itself is hardened like a workload: non-root, read-only root, all capabilities
  dropped, no-new-privileges, CPU/memory/PID limits. A changed allow-list recreates it and
  re-attaches it to live job networks.
- An agent without the proxy image refuses network jobs at admission (the job is placed
  elsewhere).

## Consequences
- Non-HTTP protocols (raw TCP, UDP, SSH, git over SSH) do not work from workloads. HTTP(S)
  covers pip, conda, Hugging Face and most dataset downloads.
- The owner's LAN and the host are unreachable from workloads even with network allowed.
- One extra container per device once a network job has run (128 MiB memory limit).
- A workload ignoring the proxy variables simply has no network.

## Alternatives considered
- **iptables/nftables rules in the engine VM:** not reachable from a Windows agent on Docker
  Desktop, and fragile across Docker Desktop updates.
- **A third-party proxy image (Squid, tinyproxy):** larger supply-chain surface and harder to
  get the post-resolution address check right; the logic needed here is about 200 lines.
