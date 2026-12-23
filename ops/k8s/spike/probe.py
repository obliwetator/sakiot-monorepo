"""Phase 0 probe, run in a restricted pod. Prints one line per check.

Checks what Sakiot's pods will need: DNS and HTTPS to Discord, a UDP round
trip through the pod network's NAT (Discord voice is UDP), PostgreSQL and a
Docker-published port on the Docker gateway, the API server through its
Service, and a volume shared with a second pod.
"""

import json
import os
import socket
import struct
import time
import urllib.request

STUN_COOKIE = 0x2112A442


def dns():
    return socket.gethostbyname("discord.com")


def discord_gateway():
    # Discord refuses urllib's default User-Agent; bots send this form.
    request = urllib.request.Request(
        "https://discord.com/api/v10/gateway",
        headers={"User-Agent": "DiscordBot (k3s-spike, 1)"},
    )
    with urllib.request.urlopen(request, timeout=10) as response:
        return json.load(response)["url"]


def stun():
    """RFC 5389 binding request; the reply names the address Discord would see."""
    request = struct.pack("!HHI12s", 0x0001, 0, STUN_COOKIE, os.urandom(12))
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.settimeout(5)
        sock.sendto(request, ("stun.cloudflare.com", 3478))
        data, _ = sock.recvfrom(2048)
    length = struct.unpack("!H", data[2:4])[0]
    position = 20
    while position < 20 + length:
        kind, size = struct.unpack("!HH", data[position : position + 4])
        value = data[position + 4 : position + 4 + size]
        if kind == 0x0020:  # XOR-MAPPED-ADDRESS
            port = struct.unpack("!H", value[2:4])[0] ^ (STUN_COOKIE >> 16)
            address = struct.unpack("!I", value[4:8])[0] ^ STUN_COOKIE
            return f"mapped to {socket.inet_ntoa(struct.pack('!I', address))}:{port}"
        position += 4 + size + (-size % 4)
    raise RuntimeError("no XOR-MAPPED-ADDRESS in the reply")


def postgres():
    """A startup message for a role that does not exist. The reply shows the
    connection got through, and which source address PostgreSQL saw."""
    parameters = b"user\0k3s_spike\0database\0k3s_spike\0\0"
    body = struct.pack("!I", 196608) + parameters
    with socket.create_connection(("172.18.0.1", 5432), timeout=5) as sock:
        sock.sendall(struct.pack("!I", len(body) + 4) + body)
        reply = sock.recv(4096)
    if reply[:1] != b"E":
        return f"reply type {reply[:1]!r}"
    fields = reply[5:].split(b"\0")
    return "; ".join(field[1:].decode() for field in fields if field[:1] == b"M")


def docker_published_port():
    with urllib.request.urlopen("http://172.18.0.1:18080/", timeout=5) as response:
        return f"HTTP {response.status}"


def api_server():
    with socket.create_connection(("10.43.0.1", 443), timeout=5):
        return "connected to 10.43.0.1:443"


def host_ports_refused():
    """The k3s guard drops pods' connections to host ports outside its
    allowlist: node-exporter on the Docker gateway, SSH on the node address."""
    blocked = []
    for host, port in (("172.18.0.1", 9100), (os.environ["HOST_IP"], 22)):
        try:
            sock = socket.create_connection((host, port), timeout=3)
        except OSError as error:
            blocked.append(f"{host}:{port} {type(error).__name__}")
            continue
        sock.close()
        raise RuntimeError(f"reached {host}:{port}; the guard is not working")
    return "blocked " + ", ".join(blocked)


def shared_volume():
    me = socket.gethostname()
    path = os.path.join("/data", me)
    with open(path, "w", encoding="utf-8") as handle:
        handle.write("written by a restricted pod\n")
    info = os.stat(path)
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        names = sorted(os.listdir("/data"))
        if len(names) >= 2:
            break
        time.sleep(1)
    return f"wrote {path} as uid {info.st_uid} gid {info.st_gid}; directory holds {names}"


CHECKS = [
    ("pod address", lambda: socket.gethostbyname(socket.gethostname())),
    ("dns discord.com", dns),
    ("https discord gateway", discord_gateway),
    ("udp stun round trip", stun),
    ("postgres on 172.18.0.1:5432", postgres),
    ("docker-published port 172.18.0.1:18080", docker_published_port),
    ("api server service", api_server),
    ("other host ports refused", host_ports_refused),
    ("shared volume", shared_volume),
]

for name, check in CHECKS:
    try:
        print(f"ok   {name}: {check()}", flush=True)
    except Exception as error:  # noqa: BLE001, every failure is a result to report
        print(f"FAIL {name}: {type(error).__name__}: {error}", flush=True)
