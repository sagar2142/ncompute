"""Egress proxy for Ncompute workloads (threat model T3).

Workloads that the owner allows on the network do not get a route out. They sit on an
internal Docker network whose only other member is this proxy, and reach the outside only
through it (HTTP_PROXY / HTTPS_PROXY point here). The proxy:

- accepts `CONNECT host:port` (HTTPS and other TLS) and absolute-form plain HTTP requests;
- allows only ports in NC_EGRESS_PORTS (default 80,443);
- if NC_EGRESS_ALLOW lists destinations, allows only those host names
  (`example.com` exactly, `*.example.com` for its subdomains);
- resolves the name itself and refuses if **any** address is not globally routable
  (private, loopback, link-local and cloud metadata 169.254.169.254, CGNAT, multicast,
  IPv6 ULA ...), then connects to the checked address, so a DNS answer cannot change between
  check and use (no rebinding);
- logs every decision as one JSON line.

Raw TCP/UDP and DNS to the outside are impossible: the workload network is internal.
Standard library only.
"""

from __future__ import annotations

import asyncio
import ipaddress
import json
import os
import socket
import sys
import time
from urllib.parse import urlsplit

MAX_HEAD = 16 * 1024
HEAD_TIMEOUT_S = 30
CONNECT_TIMEOUT_S = 15
IDLE_TIMEOUT_S = 300


def parse_allow(raw: str) -> list[str]:
    return [p.strip().lower().rstrip(".") for p in raw.split(",") if p.strip()]


def parse_ports(raw: str) -> set[int]:
    return {int(p) for p in raw.split(",") if p.strip()}


def host_allowed(host: str, allow: list[str]) -> bool:
    """Empty allow list: any host name (addresses are still checked)."""
    if not allow:
        return True
    h = host.lower().rstrip(".")
    for p in allow:
        if p.startswith("*."):
            suffix = p[1:]  # ".example.com"
            if h.endswith(suffix) and len(h) > len(suffix):
                return True
        elif h == p:
            return True
    return False


def address_allowed(addr: str) -> bool:
    a = ipaddress.ip_address(addr.split("%", 1)[0])
    if isinstance(a, ipaddress.IPv6Address) and a.ipv4_mapped is not None:
        a = a.ipv4_mapped
    return a.is_global and not a.is_multicast


def decide(host: str, port: int, addrs: list[str], allow: list[str], ports: set[int]):
    """(allowed, reason, address to connect to)."""
    if port not in ports:
        return False, f"port {port} is not allowed", None
    if not host_allowed(host, allow):
        return False, "destination is not on the device owner's allow-list", None
    if not addrs:
        return False, "destination does not resolve", None
    for a in addrs:
        if not address_allowed(a):
            return False, f"destination resolves to a non-public address ({a})", None
    return True, "ok", addrs[0]


def split_host_port(target: str, default_port: int) -> tuple[str, int]:
    if target.startswith("["):  # [v6]:port
        host, bracket, rest = target[1:].partition("]")
        if not bracket or (rest and not rest.startswith(":")):
            raise ValueError("invalid IPv6 authority")
        port = int(rest[1:]) if rest else default_port
        return host, port
    if target.count(":") == 1:
        host, port = target.rsplit(":", 1)
        return host, int(port)
    return target, default_port


async def resolve(host: str, port: int) -> list[str]:
    try:
        return [str(ipaddress.ip_address(host))]
    except ValueError:
        pass
    loop = asyncio.get_running_loop()
    try:
        infos = await loop.getaddrinfo(host, port, type=socket.SOCK_STREAM)
    except OSError:
        return []
    out: list[str] = []
    for info in infos:
        a = info[4][0]
        if a not in out:
            out.append(a)
    return out


def log(**kv) -> None:
    kv["at"] = round(time.time(), 3)
    sys.stdout.write(json.dumps(kv) + "\n")
    sys.stdout.flush()


async def pipe(r: asyncio.StreamReader, w: asyncio.StreamWriter) -> None:
    try:
        while True:
            data = await asyncio.wait_for(r.read(65536), IDLE_TIMEOUT_S)
            if not data:
                break
            w.write(data)
            await w.drain()
    except (asyncio.TimeoutError, ConnectionError, OSError):
        pass
    finally:
        try:
            w.close()
        except OSError:
            pass


async def refuse(w: asyncio.StreamWriter, code: int, reason: str) -> None:
    status = {400: "Bad Request", 403: "Forbidden", 502: "Bad Gateway", 503: "Service Unavailable"}[code]
    body = (reason + "\n").encode()
    w.write(
        f"HTTP/1.1 {code} {status}\r\nContent-Type: text/plain\r\n"
        f"Content-Length: {len(body)}\r\nConnection: close\r\n\r\n".encode() + body
    )
    try:
        await w.drain()
    finally:
        w.close()


class Proxy:
    def __init__(self, allow: list[str], ports: set[int], max_conn: int):
        self.allow = allow
        self.ports = ports
        self.slots = asyncio.Semaphore(max_conn)

    async def handle(self, r: asyncio.StreamReader, w: asyncio.StreamWriter) -> None:
        if self.slots.locked():
            await refuse(w, 503, "too many connections")
            return
        async with self.slots:
            try:
                await self._handle(r, w)
            except (ConnectionError, OSError, asyncio.TimeoutError):
                pass
            finally:
                w.close()

    async def _handle(self, r: asyncio.StreamReader, w: asyncio.StreamWriter) -> None:
        try:
            head = await asyncio.wait_for(r.readuntil(b"\r\n\r\n"), HEAD_TIMEOUT_S)
        except (asyncio.IncompleteReadError, asyncio.LimitOverrunError):
            await refuse(w, 400, "malformed request")
            return
        lines = head.decode("latin-1").split("\r\n")
        try:
            method, target, version = lines[0].split(" ", 2)
        except ValueError:
            await refuse(w, 400, "malformed request line")
            return
        if method.upper() == "CONNECT":
            try:
                host, port = split_host_port(target, 443)
            except ValueError:
                await refuse(w, 400, "bad CONNECT target")
                return
            rest_head = b""
        else:
            try:
                u = urlsplit(target)
                host = u.hostname
                explicit_port = u.port
                port = explicit_port if explicit_port is not None else 80
            except ValueError:
                await refuse(w, 400, "invalid destination URL")
                return
            if u.scheme != "http" or not host or u.username is not None or u.password is not None:
                await refuse(w, 400, "only absolute http:// URLs or CONNECT are proxied")
                return
            path = (u.path or "/") + (f"?{u.query}" if u.query else "")
            headers = [
                h for h in lines[1:]
                if h and not h.lower().startswith(("proxy-", "connection:", "keep-alive:"))
            ]
            rest_head = (
                "\r\n".join([f"{method} {path} {version}", *headers, "Connection: close"])
                + "\r\n\r\n"
            ).encode("latin-1")

        addrs = await asyncio.wait_for(resolve(host, port), CONNECT_TIMEOUT_S)
        ok, reason, addr = decide(host, port, addrs, self.allow, self.ports)
        log(event="egress", method=method.upper(), host=host, port=port, allowed=ok, reason=reason)
        if not ok:
            await refuse(w, 403, reason)
            return
        try:
            ur, uw = await asyncio.wait_for(asyncio.open_connection(addr, port), CONNECT_TIMEOUT_S)
        except (OSError, asyncio.TimeoutError) as e:
            await refuse(w, 502, f"cannot reach {host}:{port}: {e}")
            return
        try:
            if rest_head:
                uw.write(rest_head)
                await uw.drain()
            else:
                w.write(b"HTTP/1.1 200 Connection established\r\n\r\n")
                await w.drain()
            await asyncio.gather(pipe(r, uw), pipe(ur, w))
        finally:
            uw.close()


async def main() -> None:
    allow = parse_allow(os.environ.get("NC_EGRESS_ALLOW", ""))
    ports = parse_ports(os.environ.get("NC_EGRESS_PORTS", "80,443"))
    port = int(os.environ.get("NC_EGRESS_PORT", "3128"))
    proxy = Proxy(allow, ports, int(os.environ.get("NC_EGRESS_MAX_CONN", "256")))
    server = await asyncio.start_server(proxy.handle, "0.0.0.0", port, limit=MAX_HEAD)
    log(event="listening", port=port, allow=allow, ports=sorted(ports))
    async with server:
        await server.serve_forever()


if __name__ == "__main__":
    asyncio.run(main())
