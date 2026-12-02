# Runbook: running the relay (`nc-relay`)

The relay gives devices without a direct path a way to reach each other (ADR-0014). It
also answers STUN, so devices learn their public address and can try a direct path first.
It forwards **ciphertext only**: device-to-device QUIC stays mutual-TLS with pinned
certificates, and the relay holds no keys.

## Requirements

- A host with a public IP (a small VPS is enough). Usually the same host as the control
  plane.
- UDP open in the firewall: the main port (default **3478**) and a session port range.

## Start

```bash
# One secret, shared by the relay and the control plane (≥ 16 bytes, keep it out of shells' history).
export NC_RELAY_SECRET="$(openssl rand -hex 24)"

nc-relay --bind 0.0.0.0:3478 --port-range 49152-49407 --session-mbps 50 --max-sessions 1000

# Control plane: offer the relay to devices (its *public* address).
nc-control-plane --relay-addr relay.example.net:3478 ...   # NC_RELAY_SECRET from the environment
```

Open UDP 3478 and 49152–49407 (one port per active device pair). Size the range for the
number of device pairs expected to be relayed at once.

## What devices do

1. STUN to the relay on start and every 5 minutes; advertise the mapped address.
2. Try direct candidates (with hole punching).
3. After 8 s without a connection, if the owner allows relaying (This PC → Sharing → Network),
   use the relay ticket from the last heartbeat. Tickets are valid for 1 hour and renewed
   with every heartbeat.

The desktop shows each peer link as **direct** or **via relay**.

## Operating

- Logs every minute: active sessions, forwarded MB, dropped packets, STUN answers,
  rejected tickets, rate-limited requests. A rising `rejected` count means expired tickets (clock skew between
  devices and the control plane) or a wrong secret.
- Rotating the secret: set the new secret on the relay and the control plane together.
  Existing sessions keep forwarding; new allocations need tickets signed with the new
  secret (devices get them within one heartbeat).
- Capacity: each relayed pair is capped at `--session-mbps`. Excess packets are dropped and
  QUIC backs off.
- Reflection: the main port answers each source IP at most `--per-source-rps` times per second
  (default 20, burst 2×) and all sources together at most `--main-reply-rps` (default 2000).
  Devices ask every few minutes. A rising `rate_limited` count in the stats line means someone
  is flooding the port (possibly with spoofed sources); legitimate devices are unaffected.

## What the relay operator can see

Which device pairs are relayed, when, and how many bytes they move. Not what they send.

## Local test

`tests/e2e/README.md` → *Relay*: relay, control plane and two agents with `--force-relay` on
one machine.
