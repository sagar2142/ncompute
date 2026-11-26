"""Decision logic of the egress proxy (no network needed). Run: pytest deploy/docker/egress-proxy"""

import asyncio
import os
import sys

sys.path.insert(0, os.path.dirname(__file__))

import nc_egress as e  # noqa: E402

PORTS = {80, 443}


def test_private_loopback_link_local_and_metadata_are_refused():
    for a in ["10.1.2.3", "192.168.1.1", "172.16.0.5", "127.0.0.1", "169.254.169.254",
              "100.64.0.1", "0.0.0.0", "::1", "fe80::1", "fd00::1", "::ffff:192.168.1.1",
              "224.0.0.1"]:
        assert not e.address_allowed(a), a
    for a in ["1.1.1.1", "151.101.0.223", "2606:4700:4700::1111"]:
        assert e.address_allowed(a), a


def test_any_non_public_answer_refuses_the_whole_name():
    ok, reason, _ = e.decide("rebind.example", 443, ["1.1.1.1", "10.0.0.1"], [], PORTS)
    assert not ok and "non-public" in reason
    ok, _, addr = e.decide("pypi.org", 443, ["151.101.0.223"], [], PORTS)
    assert ok and addr == "151.101.0.223"


def test_ports_and_allow_list():
    assert not e.decide("pypi.org", 22, ["151.101.0.223"], [], PORTS)[0]
    allow = e.parse_allow("pypi.org, *.pythonhosted.org,")
    assert allow == ["pypi.org", "*.pythonhosted.org"]
    assert e.host_allowed("PyPI.org.", allow)
    assert e.host_allowed("files.pythonhosted.org", allow)
    assert not e.host_allowed("pythonhosted.org", allow)
    assert not e.host_allowed("evilpypi.org", allow)
    assert not e.host_allowed("pypi.org.evil.com", allow)
    ok, reason, _ = e.decide("example.com", 443, ["93.184.215.14"], allow, PORTS)
    assert not ok and "allow-list" in reason
    assert e.host_allowed("anything.example", [])


def test_target_parsing():
    assert e.split_host_port("pypi.org:443", 443) == ("pypi.org", 443)
    assert e.split_host_port("[2606:4700::1]:8443", 443) == ("2606:4700::1", 8443)
    assert e.split_host_port("pypi.org", 443) == ("pypi.org", 443)


def test_literal_addresses_skip_dns():
    assert asyncio.run(e.resolve("10.0.0.1", 443)) == ["10.0.0.1"]
    assert asyncio.run(e.resolve("::1", 443)) == ["::1"]


def test_refuses_over_a_real_socket():
    async def run():
        proxy = e.Proxy([], PORTS, 8)
        server = await asyncio.start_server(proxy.handle, "127.0.0.1", 0)
        port = server.sockets[0].getsockname()[1]
        async with server:
            r, w = await asyncio.open_connection("127.0.0.1", port)
            w.write(b"CONNECT 169.254.169.254:80 HTTP/1.1\r\nHost: x\r\n\r\n")
            await w.drain()
            reply = await r.read()
            w.close()
            r, w = await asyncio.open_connection("127.0.0.1", port)
            w.write(b"GET http://127.0.0.1/ HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            await w.drain()
            reply2 = await r.read()
            w.close()
            return reply, reply2

    reply, reply2 = asyncio.run(run())
    assert reply.startswith(b"HTTP/1.1 403") and b"non-public" in reply
    assert reply2.startswith(b"HTTP/1.1 403")


def test_invalid_http_port_returns_bad_request():
    async def run():
        proxy = e.Proxy([], PORTS, 8)
        server = await asyncio.start_server(proxy.handle, "127.0.0.1", 0)
        async with server:
            r, w = await asyncio.open_connection("127.0.0.1", server.sockets[0].getsockname()[1])
            try:
                w.write(b"GET http://example.com:invalid/ HTTP/1.1\r\nHost: example.com\r\n\r\n")
                await w.drain()
                return await asyncio.wait_for(r.read(), 2)
            finally:
                w.close()

    assert asyncio.run(run()).startswith(b"HTTP/1.1 400")
