"""Opt-in integration test with a privileged disposable Docker node, never the VPS."""
import json
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import time
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "ops/k8s/preview"))
import preview

NODE = "rancher/k3s@sha256:80bfd663457d6bab8f12c97a6023bd681ceca2a3e9de8279e995665a33a2b956"
EDGE = "nginx@sha256:1881968aff6f7cdcc4b888c00a11f4ce241ad7ec957e0cb4a9e19e93a3ff87ea"
NAME = "sakiot-test-" + secrets.token_hex(5)
DB, PROXY = NAME + "-db", NAME + "-edge"
OWNER = "a" * 64
run = preview.run


def docker(*args, data=None):
    return run(["docker", *map(str, args)], data)


def address(container):
    return docker("inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", container)


def local(args, data=None, sensitive=False):
    # The operator's real kubectl, postgres and HTTP clients are unreachable here.
    if args[0] == "runuser":
        command = [DB, "psql", "-U", "postgres", *args[5:]]
    elif args[0] == "kubectl":
        command = [NAME, *["/base" if arg == str(preview.HERE / "base") else arg for arg in args]]
    elif args[0] == "curl":
        command = [PROXY, "curl", "--cacert", "/etc/letsencrypt/live/sakiot-previews/fullchain.pem", *args[1:]]
    else:
        raise AssertionError(args[0])
    return run(["docker", "exec", "-i", *command], data, sensitive)


def stop(*names):
    subprocess.run(["docker", "rm", "-fv", *names], stdout=subprocess.DEVNULL, check=False)


def cluster(tmp, releases):
    docker("run", "-d", "--privileged", "--network", NAME, "--name", NAME,
           "--tmpfs", "/run", "--tmpfs", "/var/run", NODE, "server", "--disable", "traefik",
           "--disable", "servicelb", "--disable", "metrics-server")
    docker("run", "-d", "--network", "container:" + NAME, "--name", PROXY,
           "-v", f"{tmp}/tls:/etc/letsencrypt/live/sakiot-previews:ro",
           "-v", f"{preview.HERE}/nginx.conf:/etc/nginx/conf.d/default.conf:ro", EDGE)
    docker("cp", preview.HERE / "base", NAME + ":/base")
    docker("exec", NAME, "sed", "-i", "s/172.18.0.1/" + address(DB) + "/", "/base/isolation.yaml")
    # Docker NAT gives PostgreSQL the node IP. On the VPS it sees the pod IP.
    hba = (preview.HERE / "install-hba.sh").read_text()
    docker("exec", "-i", DB, "sh", "-es", data=(
        'umask 077\nconf=/tmp\n'
        'pg() { psql -U postgres -XqAt -d postgres -v ON_ERROR_STOP=1 -c "$1"; }\n'
        + hba.replace("10.42.0.0/16", address(NAME) + "/32")))
    assert preview.sql("SELECT count(*) FROM pg_hba_file_rules "
                       "WHERE file_name LIKE '%/sakiot-k3s-previews.conf'") == "2"
    for _ in range(60):
        probe = subprocess.run(["docker", "exec", NAME, "kubectl", "get", "nodes"],
                               capture_output=True, check=False)
        if b" Ready " in probe.stdout:
            break
        time.sleep(2)
    else:
        raise RuntimeError("local k3s did not start")
    local(["kubectl", "apply", "-f", "-"], (preview.HERE / "priority.yaml").read_text())
    # Pull the public test catalogs' digests into the node's empty containerd store.
    for ref in {preview.r.image(r, k) for r in releases for k in r["images"]}:
        docker("exec", NAME, "ctr", "images", "pull", ref)


def exercise(tmp, current, newer):
    preview.STATE = preview.CONFIG = tmp
    preview.GATEWAY = address(DB)
    preview.r.REGISTRY = "ghcr.io/obliwetator/sakiot-monorepo/sakiot-"
    preview.run = local
    (tmp / "slots").write_text("2")
    (tmp / "other-pools").write_text("50")
    (tmp / "docker.json").write_text(json.dumps({"auths": {"ghcr.io": {"auth": "eDp5"}}}))
    (tmp / "tls").mkdir()
    run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
         "-keyout", str(tmp / "tls/privkey.pem"), "-out", str(tmp / "tls/fullchain.pem"),
         "-subj", "/CN=*.preview.patrykstyla.com", "-addext", "subjectAltName=DNS:*.preview.patrykstyla.com"])
    cluster(tmp, [current, newer])
    a, b = (preview.Slot(slot, OWNER) for slot in ("one", "two"))
    a.operate("deploy", current)
    b.operate("deploy", current)
    uid = ("get", "pod", "-l", "app=web", "-o", "jsonpath={.items[0].metadata.uid}")
    before = a.app(*uid)
    with patch.object(a, "rollout", side_effect=SystemExit("interrupt")):
        try:
            a.operate("deploy", newer)
        except SystemExit:
            pass
    a.operate("deploy", newer)
    assert before and a.app(*uid) == before
    assert len(json.loads(a.app("get", "jobs", "-o", "json"))["items"]) == 6
    a.operate("rollback")
    b.operate("remove")
    (tmp / "slots").write_text("1")
    (tmp / "other-pools").write_text("62")
    a.operate("deploy", newer)
    assert a.app("get", "deploy", "web", "-o", "jsonpath={.spec.strategy.type}") == "Recreate"
    saved = json.loads(a.path.read_text())["current"]
    a.operate("remove")
    assert not preview.sql("SELECT 1 FROM pg_database WHERE datname LIKE 'sakiot_kp_%'")
    assert not preview.sql("SELECT 1 FROM pg_roles WHERE rolname LIKE 'sakiot_kp_%'")
    stop(PROXY, NAME)
    cluster(tmp, [saved])
    a.operate("deploy", saved)
    a.operate("remove")
    print("Two slots, interrupted update, rollback, cleanup and cold restore passed")


def staging(path):
    return json.loads(Path(path).read_text())["environments"]["staging"]


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit("pass two verified catalog.json files with distinct compatible frontends")
    baseline, other = map(staging, sys.argv[1:])
    entries = {k: v for k, v in baseline["components"].items() if k != "bot"}
    current = dict(sha=baseline["revision"], images={k: v["digest"] for k, v in entries.items()},
                   revisions={k: v["revision"] for k, v in entries.items()},
                   migrations={k.split("_")[0]: v for k, v in baseline["migrations"].items()})
    ui = other["components"]["frontend"]
    assert ui["digest"] != current["images"]["frontend"]
    updated = dict(current, sha=other["revision"], images=dict(current["images"], frontend=ui["digest"]),
                   revisions=dict(current["revisions"], frontend=ui["revision"]))
    with tempfile.TemporaryDirectory() as work:
        docker("network", "create", NAME)
        try:
            docker("run", "-d", "--network", NAME, "--name", DB, "-e",
                   "POSTGRES_PASSWORD=local-only", preview.r.POSTGRES)
            for _ in range(60):
                if subprocess.run(["docker", "exec", DB, "pg_isready", "-h", "127.0.0.1", "-U", "postgres"],
                                  capture_output=True, check=False).returncode == 0:
                    break
                time.sleep(1)
            with (patch.object(preview.shutil, "disk_usage") as disk,
                  patch.object(preview.admission, "ACTIVE", Path(work) / "active")):
                disk.return_value.free = 20 * 1024**3
                exercise(Path(work), current, updated)
        finally:
            stop(PROXY, NAME, DB)
            docker("network", "rm", NAME)
