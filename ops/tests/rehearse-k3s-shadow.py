"""Two real web processes against disposable storage and PostgreSQL. Never use a host cluster."""
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "ops/k8s/shadow"))
import candidate
import shadow
from shadow import preview, r

NODE = "rancher/k3s@sha256:80bfd663457d6bab8f12c97a6023bd681ceca2a3e9de8279e995665a33a2b956"
EDGE = "nginx@sha256:1881968aff6f7cdcc4b888c00a11f4ce241ad7ec957e0cb4a9e19e93a3ff87ea"
NAME = "sakiot-shadow-" + secrets.token_hex(5)
DB, PROXY, PRIMARY = (NAME + suffix for suffix in ("-db", "-edge", "-primary"))
TLS = "/etc/letsencrypt/live/sakiot-staging-shadow"
MEDIA = str(shadow.MEDIA)
PSQL = ["psql", "-U", "postgres", "-XAtq", "-v", "ON_ERROR_STOP=1"]
run = preview.run


def docker(*args, data=None):
    return run(["docker", *map(str, args)], data)


def local(args, data=None, sensitive=False):
    if args[0] == "runuser":
        cmd = [DB, "psql", "-U", "postgres", *args[5:]]
    elif args[0] == "kubectl":
        cmd = [NAME, *["/k8s/shadow/base" if a == str(shadow.HERE / "base") else a for a in args]]
    elif args[0] == "curl":
        cmd = [PROXY, "curl", "--cacert", TLS + "/fullchain.pem", *args[1:]]
    elif args[0] == "systemctl":
        return "sakiot-fbi-agent@prod.service active\nsakiot-staging-fbi-agent@stage.service active"
    else:
        raise AssertionError(args[0])
    return run(["docker", "exec", "-i", *cmd], data, sensitive)


def sql(statement):
    return docker("exec", "-i", DB, *PSQL, "-d", "sakiot_staging", data=statement)


def address(name):
    return docker("inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", name)


def wait_ready(*args):
    for _ in range(80):
        check = subprocess.run(["docker", "exec", *args], capture_output=True)
        if check.returncode == 0:
            return
        time.sleep(1)
    raise RuntimeError("readiness timeout: " + args[0])


def prepare(tmp, release, other):
    media = tmp / "media"
    media.mkdir()
    (media / "voice_recordings").mkdir()
    (media / "voice_recordings/marker").write_text("primary")
    (tmp / "tls").mkdir()
    run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
         "-keyout", str(tmp / "tls/privkey.pem"), "-out", str(tmp / "tls/fullchain.pem"),
         "-subj", "/CN=" + shadow.HOST, "-addext", "subjectAltName=DNS:" + shadow.HOST])
    docker("run", "-d", "--network", NAME, "--name", DB, "-e", "POSTGRES_PASSWORD=local", r.POSTGRES)
    docker("run", "-d", "--privileged", "--network", NAME, "--name", NAME,
           "--tmpfs", "/run", "--tmpfs", "/var/run", "-v", f"{media}:{MEDIA}",
           NODE, "server", "--disable", "traefik", "--disable", "servicelb", "--disable", "metrics-server")
    docker("run", "-d", "--network", "container:" + NAME, "--name", PROXY, "-v", f"{tmp}/tls:{TLS}:ro",
           "-v", f"{shadow.HERE}/nginx.conf:/etc/nginx/conf.d/default.conf:ro", EDGE)
    docker("cp", shadow.HERE.parent, NAME + ":/k8s")
    gateway = address(DB)
    docker("exec", NAME, "sed", "-i", "s/172.18.0.1/" + gateway + "/", "/k8s/preview/base/isolation.yaml")
    wait_ready(DB, "pg_isready", "-h", "127.0.0.1", "-U", "postgres", "-q")
    # Docker NAT rewrites the pod source IP to the disposable node IP.
    rules = (preview.HERE / "install-hba.sh").read_text() + (shadow.HERE / "install-hba.sh").read_text() * 2
    docker("exec", "-i", DB, "sh", "-es", data=(
        'umask 077\nconf=/tmp\n'
        'pg() { psql -U postgres -XqAt -d postgres -v ON_ERROR_STOP=1 -c "$1"; }\n'
        + rules.replace("10.42.0.0/16", address(NAME) + "/32")))
    docker("exec", "-i", DB, *PSQL, "-d", "postgres", data="""
        CREATE ROLE sakiot_staging LOGIN PASSWORD 'local';
        CREATE DATABASE sakiot_staging OWNER sakiot_staging;
    """)
    env = dict(DATABASE_URL="postgres://sakiot_staging:local@127.0.0.1/sakiot_staging",
               SAKIOT_DATA_DIR=MEDIA, SAKIOT_MEDIA_ARCHIVE_ENABLED="0", PORT="8901", DB_MAX_CONNECTIONS="8",
               JWT_ACCESS_SECRET="access", JWT_REFRESH_SECRET="refresh", DEV_LOGIN_SECRET="test",
               # Owner of synthetic guild 1 in web-server/src/loadtest/ids.rs.
               DEV_ACCOUNT_ID=str(8_000_000_000_000_000_000 + 10**12 + 10**6))
    settings = shadow.settings(env, gateway)
    docker("run", "--rm", "--network", NAME, "-e", "DATABASE_URL=" + settings["DATABASE_URL"],
           shadow.REGISTRY + "migrate@" + release["images"]["migrate"])
    # Hold all four leases so an hour-old queued job stays queued on both workers.
    sql("""INSERT INTO media_jobs (id,kind,user_id,idempotency_key,resource_key,request,state,
           attempt_token,lease_expires_at,created_at)
           SELECT n::text,'session_download',n,n::text,n::text,'{}',
               CASE WHEN n<5 THEN 'running' ELSE 'queued' END,
               CASE WHEN n<5 THEN n::text END, CASE WHEN n<5 THEN now()+interval '1 hour' END,
               now()-interval '2 hours' FROM generate_series(1,5) n;""")
    web = shadow.REGISTRY + "web@" + release["images"]["web"]
    primary = dict(settings, HOST="0.0.0.0", PORT="8901", DISCORD_CLIENT_ID="0", DISCORD_CLIENT_SECRET="test",
                   DB_MAX_CONNECTIONS="8", SAKIOT_DATA_DIR=MEDIA)
    docker("run", "-d", "--name", PRIMARY, "--network", NAME, "-v", f"{media}:{MEDIA}",
           "--user", f"{os.getuid()}:{os.getgid()}", "--workdir", MEDIA,
           *[x for k, v in primary.items() for x in ("-e", k + "=" + v)], web)
    wait_ready(PROXY, "curl", "-fsS", f"http://{address(PRIMARY)}:8901/readyz")
    wait_ready(NAME, "kubectl", "wait", "node", "--all", "--for=condition=Ready", "--timeout=5s")
    for ref in (web, *(shadow.REGISTRY + "frontend@" + item["images"]["frontend"] for item in (release, other))):
        docker("exec", NAME, "ctr", "images", "pull", ref)
    return settings


def start_voice(tmp):
    # Supply one short Ogg source per variant instead of generating hours of history.
    folder = tmp / "media/.loadtest/sources-v3"
    folder.mkdir(parents=True)
    tone = MEDIA + "/.loadtest/sources-v3/test.ogg"
    docker("exec", PRIMARY, "ffmpeg", "-loglevel", "error", "-f", "lavfi", "-i", "sine=frequency=330",
           "-t", "300", "-ac", "2", "-ar", "48000", "-c:a", "libopus", "-page_duration", "500000", tone)
    sources = [dict(path=tone, minutes=5, duration_ms=300000, variant=i, bytes=(folder / "test.ogg").stat().st_size)
               for i in range(3)]
    (folder / "manifest.json").write_text(json.dumps(dict(recordings=sources, clips=[])))
    url = f"http://{address(PRIMARY)}:8901/api/loadtest/"

    def request(path, body=None):
        args = ["curl", "-fsS", "-H", "X-Dev-Login-Secret: test", url + path]
        if body:
            args += ["-H", "Content-Type: application/json", "-d", json.dumps(body)]
        return json.loads(local(args))

    request("fixtures/1", dict(history_days=0, members=10))
    for _ in range(30):
        status = request("fixtures/1")["state"]
        if status == "ready":
            break
        assert status == "seeding", status
        time.sleep(1)
    else:
        raise RuntimeError("fixture did not become ready")
    request("live", dict(participants=1, duration_seconds=295, elapsed_seconds=20, join_spread_seconds=0))
    for _ in range(30):
        calls = request("live")
        if calls and calls[0]["participants"][0]["audio_file_id"]:
            return calls[0], calls[0]["participants"][0]
        time.sleep(1)
    raise RuntimeError("simulated recorder did not start")


def exercise(tmp, release, other):
    shadow.DEPLOY = shadow.STATE = preview.CONFIG = tmp
    (tmp / "slots").write_text("1")
    (tmp / "other-pools").write_text("62")
    (tmp / "docker.json").write_text(json.dumps({"auths": {"ghcr.io": {"auth": "eDp5"}}}))
    (tmp / "current.sha").write_text(release["sha"])
    print("Starting disposable primary and k3s")
    settings = prepare(tmp, release, other)
    preview.run = local
    shadow.primary = lambda: (os.getuid(), os.getgid(), settings)
    shadow.collector_address = lambda: address(DB)
    stack = shadow.Shadow()
    if len(sys.argv) == 4:
        # Before publishing Phase 4, run the locally built dev-login binary in
        # the verified web image with the build machine's dynamic loader.
        runtime = tmp / "media/test-runtime"
        runtime.mkdir()
        shutil.copy(sys.argv[3], runtime / "web_server")
        for lib in ("ld-linux-x86-64.so.2", "libm.so.6", "libc.so.6", "libgcc_s.so.1"):
            shutil.copy("/lib/x86_64-linux-gnu/" + lib, runtime / lib)
        original = stack.deployment

        def deployment(name, data):
            obj = original(name, data)
            if name == "web":
                obj["spec"]["template"]["spec"]["containers"][0]["command"] = [
                    "sh", "-ec", "umask 0007; cd test-runtime; exec ./ld-linux-x86-64.so.2 --library-path . ./web_server"]
            return obj
        stack.deployment = deployment

    def edge(path, *args):
        return local(["curl", "-sS", "--max-time", "10", "--resolve", shadow.HOST + ":443:127.0.0.1",
                      *args, "https://" + shadow.HOST + path])

    def health(port, ip, path):
        return local(["curl", "-sS", "-o", "/dev/null", "-w", "%{http_code}", f"http://{ip}:{port}/{path}"])

    def asset():
        import re
        index = edge("/", "-f")
        path = re.search(r'/assets/[^"]+?\.js', index)[0]
        assert edge(path, "--range", "0-12", "-o", "/dev/null", "-w", "%{http_code}") == "206"
        return path, edge(path, "-f")

    def uid():
        return stack.kube("get", "pod", "-l", "app=web", "-o", "jsonpath={.items[0].metadata.uid}")

    print("Deploying shadow with aged media queue")
    stack.operate("deploy", release)
    # No host collector on a disposable node. Verify the real probe separately on the VPS.
    with patch.object(shadow, "verify_metrics") as metrics:
        stack.operate("check")
        metrics.assert_called_once()
    web = stack.kube("get", "service", "web", "-o", "jsonpath={.spec.clusterIP}")
    for port, ip in ((8901, address(PRIMARY)), (8900, web)):
        assert health(port, ip, "healthz") == "503" and health(port, ip, "readyz") == "200"
    assert edge("/api/dev_login", "-c", "/tmp/cookies", "-H", "X-Dev-Login-Secret: test", "-o", "/dev/null", "-w", "%{http_code}") == "200"
    assert edge("/api/realtime", "-o", "/dev/null", "-w", "%{http_code}") == "401"
    stack.kube("exec", "deploy/web", "--", "sh", "-ec",
               "test $(cat voice_recordings/marker) = primary; echo shadow >voice_recordings/reply")
    assert docker("exec", PRIMARY, "cat", MEDIA + "/voice_recordings/reply") == "shadow"
    def websocket():
        # The upgraded connection stays open until curl times out. Read only the headers.
        result = subprocess.run(["docker", "exec", PROXY, "curl", "-s", "--http1.1", "--max-time", "2",
                                 "--cacert", TLS + "/fullchain.pem", "--resolve", shadow.HOST + ":443:127.0.0.1",
                                 "-b", "/tmp/cookies", "-D", "-", "-o", "/dev/null",
                                 "-H", "Origin: https://" + shadow.HOST, "-H", "Connection: Upgrade",
                                 "-H", "Upgrade: websocket", "-H", "Sec-WebSocket-Version: 13",
                                 "-H", "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==",
                                 "https://" + shadow.HOST + "/api/realtime"], capture_output=True)
        assert result.stdout.startswith(b"HTTP/1.1 101 "), result.stdout.splitlines()[:1]

    websocket()
    print("Reading primary simulated call through shadow HLS and waveform routes")
    call, speaker = start_voice(tmp)
    stream = "/api/audio/sessions/{recording_session_id}/live/{audio_file_id}/".format(**speaker)
    waveform = "/api/audio/waveform/{guild_id}/{channel_id}/{year}/{month}/{file_name}".format(**call, **speaker)
    peaks = tmp / "media/waveform_data" / (speaker["file_name"] + ".peaks")
    peaks.parent.mkdir(exist_ok=True)
    # A partial last frame must never stop a concurrent waveform reader.
    peaks.write_bytes(b"SKPK\x01\0\0\0" + b"\xf0\x10" * 500 + b"\xf0")
    def read(path):
        return edge(path, "-b", "/tmp/cookies", "-f")
    playlist = read(stream + "playlist.m3u8")
    assert "#EXTINF" in playlist and "#EXT-X-ENDLIST" not in playlist
    segment = next(line for line in playlist.splitlines() if line.endswith(".m4s"))
    assert edge(stream + segment, "-b", "/tmp/cookies", "-o", "/dev/null", "-w", "%{http_code}") == "200"
    frames = json.loads(read(waveform))["data"]
    before = uid()
    old, content = asset()
    sql("DELETE FROM media_jobs")
    print("Switching frontend alone and checking retained chunks")
    mixed = dict(release, images=dict(release["images"], frontend=other["images"]["frontend"]),
                 revisions=dict(release["revisions"], frontend=other["revisions"]["frontend"]))
    stack.operate("deploy", mixed)
    websocket()
    assert read(stream + "playlist.m3u8") != playlist
    with peaks.open("ab") as writer:
        writer.write(b"\x10" + b"\xf0\x10" * 500)
    assert len(json.loads(read(waveform))["data"]) > len(frames)
    new, new_content = asset()
    assert uid() == before and old != new and edge(old, "-f") == content
    stack.operate("deploy", release)
    assert uid() == before and edge(new, "-f") == new_content
    assert health(8900, web, "healthz") == "200"
    stack.operate("park")
    stack.operate("park")
    assert not stack.kube("get", "deployment", "-o", "name")
    assert stack.kube("get", "pvc", "media", "-o", "jsonpath={.status.phase}") == "Bound"
    assert health(8901, address(PRIMARY), "healthz") == "200"
    shadow.check_ledger(release)
    print("Worker overlap, queue recovery, media, HTTPS, mixed bundles and park passed")


if __name__ == "__main__":
    if len(sys.argv) not in (3, 4) or not os.getuid():
        sys.exit("as a non-root user pass two verified catalogs and optionally a local web_server binary")

    def load(path):
        data = json.loads(Path(path).read_text())
        return candidate.select(data, data["environments"]["staging"]["revision"])

    with tempfile.TemporaryDirectory() as tmp:
        docker("network", "create", NAME)
        try:
            exercise(Path(tmp), load(sys.argv[1]), load(sys.argv[2]))
        except Exception:
            subprocess.run(["docker", "exec", NAME, "kubectl", "-n", shadow.NS, "get", "events",
                            "--sort-by=.lastTimestamp"])
            subprocess.run(["docker", "exec", NAME, "kubectl", "-n", shadow.NS, "logs", "deployment/web", "--tail=8"])
            raise
        finally:
            subprocess.run(["docker", "rm", "-fv", PROXY, PRIMARY, NAME, DB], stdout=subprocess.DEVNULL)
            docker("network", "rm", NAME)
