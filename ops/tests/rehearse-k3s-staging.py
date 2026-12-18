"""Disposable staging deployment. No host kubectl, Discord, or real credentials."""
import json
import os
from pathlib import Path
from unittest.mock import patch
import runpy
import secrets
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "k8s/staging"))
import staging as st
from staging import manifest, preview, r

# Share pinned images and random disposable container names with Phase 4.
lab = runpy.run_path(str(Path(__file__).with_name("rehearse-k3s-shadow.py")))
NODE, EDGE, NAME, DB, PROXY = (lab[k] for k in ("NODE", "EDGE", "NAME", "DB", "PROXY"))
docker, address, wait_ready = (lab[k] for k in ("docker", "address", "wait_ready"))
run = preview.run
TLS = "/etc/letsencrypt/live/" + st.HOST


def local(args, data=None, sensitive=False):
    if args[0] == "kubectl":
        cmd = [NAME, *["/k8s/staging/base" if a == str(st.HERE / "base") else a for a in args]]
    elif args[0] == "runuser":
        cmd = [DB, "psql", "-U", "postgres", *args[5:]]
    elif args[0] == "curl":
        cmd = [PROXY, "curl", "--cacert", TLS + "/fullchain.pem", *args[1:]]
    elif args[0] == "systemctl" and args[1] == "list-units":
        return "sakiot-fbi-agent@fake.service" if args[-1].startswith("sakiot-fbi") else ""
    elif args[:3] == ["systemctl", "disable", "--now"] and args[3] in ("legacy", st.WEB):
        return ""
    else:
        raise AssertionError(args[0])
    return run(["docker", "exec", "-i", *cmd], data, sensitive)


# Replace just the Discord process and probe. The actual Deployment controller
# handles availability, SIGTERM and overlap. Each fake publishes a distinct
# heartbeat in the disposable database and waits for its own "call" to end.
BOT = """
set -eu
id="$POD_UID-test"
sql() { psql "$DATABASE_URL" -Xq -v ON_ERROR_STOP=1 -c "$1"; }
finish() {
    sql "UPDATE bot_instances SET state='draining', accepting_work=false WHERE instance_id='$id'"
    while test -f "$SAKIOT_DATA_DIR/hold-$POD_NAME"; do
        sql "UPDATE bot_instances SET heartbeat_at=now() WHERE instance_id='$id';
             UPDATE voice_session_leases SET heartbeat_at=now() WHERE owner_instance_id='$id'"
        sleep 2
    done
    sql "DELETE FROM voice_session_leases WHERE owner_instance_id='$id'"
    sql "UPDATE bot_instances SET state='stopped' WHERE instance_id='$id'"
    exit 0
}
trap finish TERM INT  # postgres image uses SIGINT as its stop signal
sql "INSERT INTO bot_instances(instance_id, role, state, grpc_address, accepting_work, activated_at,
     release_id, pod_name, image_revision) VALUES ('$id','active','active','$POD_IP:50051',true,
     now(),'$RELEASE_ID','$POD_NAME','$IMAGE_REVISION')"
touch /tmp/ready
while :; do
    sql "UPDATE bot_instances SET heartbeat_at=now() WHERE instance_id='$id'"
    sleep 2
done
"""


class Trial(st.Staging):
    uid, gid = os.getuid(), os.getgid()
    config_revision = ""

    def image(self, release, name):
        return r.POSTGRES if name == "bot" else super().image(release, name)

    def deployment(self, name, release):
        obj = super().deployment(name, release)
        if name == "bot":
            c = obj["spec"]["template"]["spec"]["containers"][0]
            c["command"] = ["sh", "-ec", BOT]
            c["readinessProbe"] = {"exec": {"command": ["test", "-f", "/tmp/ready"]}, "periodSeconds": 2}
        return obj


def exercise(tmp, release):
    st.STATE = preview.CONFIG = tmp
    st.MARKER = tmp / "active"
    st.MARKER.touch()
    st.LEGACY = tmp / "legacy"
    st.LEGACY.touch()
    st.SITE = tmp / "site"
    st.ROUTE = st.HERE / "nginx.conf"
    st.SITE.symlink_to(st.ROUTE)
    for file, content in (("slots", "1"), ("other-pools", "62"), ("docker.json",
                           json.dumps({"auths": {"ghcr.io": {"auth": "eDp5"}}}))):
        (tmp / file).write_text(content)
    (tmp / "config-key").write_bytes(secrets.token_bytes(32))
    media = tmp / "media"
    media.mkdir()
    (media / "voice_recordings").mkdir()
    (tmp / "tls").mkdir()
    run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
         "-keyout", str(tmp / "tls/privkey.pem"), "-out", str(tmp / "tls/fullchain.pem"),
         "-subj", "/CN=" + st.HOST, "-addext", "subjectAltName=DNS:" + st.HOST])
    docker("run", "-d", "--network", NAME, "--name", DB, "-e", "POSTGRES_PASSWORD=local", r.POSTGRES)
    docker("run", "-d", "--privileged", "--network", NAME, "--name", NAME,
           "--tmpfs", "/run", "--tmpfs", "/var/run", "-v", f"{media}:{st.MEDIA}",
           NODE, "server", "--disable", "traefik", "--disable", "servicelb", "--disable", "metrics-server")
    docker("run", "-d", "--network", "container:" + NAME, "--name", PROXY, "-v", f"{tmp}/tls:{TLS}:ro",
           "-v", f"{st.ROUTE}:/etc/nginx/conf.d/default.conf:ro", EDGE)
    docker("cp", st.HERE.parent, NAME + ":/k8s")
    preview.GATEWAY = address(DB)
    docker("exec", NAME, "mkdir", "-p", st.BUNDLES)
    docker("exec", NAME, "chown", "10001:10001", st.BUNDLES)
    docker("exec", NAME, "sed", "-i", "s/172.18.0.1/" + preview.GATEWAY + "/", "/k8s/preview/base/isolation.yaml")
    wait_ready(DB, "pg_isready", "-h", "127.0.0.1", "-U", "postgres", "-q")
    docker("exec", "-i", DB, *lab["PSQL"], "-d", "postgres", data="""
        CREATE ROLE sakiot_staging LOGIN PASSWORD 'local';
        CREATE DATABASE sakiot_staging OWNER sakiot_staging;
    """)
    wait_ready(NAME, "kubectl", "wait", "node", "--all", "--for=condition=Ready", "--timeout=5s")
    preview.run = st.RUN = local
    stack = Trial()
    stack.collector = preview.GATEWAY
    st.configuration = lambda: dict(DATABASE_URL="postgres://sakiot_staging:local@127.0.0.1/sakiot_staging",
        SAKIOT_DATA_DIR=str(st.MEDIA), SAKIOT_MEDIA_ARCHIVE_ENABLED="0", PORT="8901", DB_MAX_CONNECTIONS="8",
        JWT_ACCESS_SECRET="access", JWT_REFRESH_SECRET="refresh", DEV_LOGIN_SECRET="test", DEV_ACCOUNT_ID="9",
        CORS_ALLOWED_ORIGIN="https://" + st.HOST, DISCORD_REDIRECT_URI="https://" + st.HOST + "/api/discord_login",
        OAUTH_ALLOWED_OPENER_ORIGINS="https://" + st.HOST, DISCORD_CLIENT_ID="0", DISCORD_CLIENT_SECRET="unused",
        DISCORD_TOKEN_RELEASE="unused", APPLICATION_ID_RELEASE="1", FBI_AGENT_REGISTRY_SECRET="local")
    print("Pulling verified components into isolated k3s")
    for ref in (stack.image(release, n) for n in ("migrate", "web", "frontend")):
        docker("exec", NAME, "ctr", "images", "pull", ref)
    stack.bootstrap()
    configs = stack.configs(st.split_settings(st.configuration()))
    print("Migrating fresh disposable PostgreSQL through SQLx Job")
    stack.task("migrate", dict(release, config=configs), "first")
    assert st.ledger() == release["migrations"]
    st.quiet()
    # The first handoff's legacy systemd operations are tested separately.
    st.preview.save(tmp / "pending", st.render_record(release, configs, None))
    with patch.object(st, "switch"), patch.object(st, "legacy_unit", return_value="legacy"):
        stack.rollout_primary(dict(release, config=configs), "first", True)
    stack.rolling = False
    st.promote(st.read("pending"))
    st.operate(stack, "verify", release["sha"])
    web = stack.current("web")["metadata"]["uid"]
    frontend = stack.current("frontend")["metadata"]["uid"]
    print("Testing three simultaneous terminations and independent updates")
    held = []
    for i in range(3):
        owner = stack.current("bot")["metadata"]["name"]
        docker("exec", "-i", DB, *lab["PSQL"], "-d", "sakiot_staging", data=f"""
            INSERT INTO voice_session_leases (guild_id, channel_id, owner_instance_id, state)
            SELECT {i+1}, 10, instance_id, 'active' FROM bot_instances
            WHERE pod_name='{owner}' AND accepting_work;
        """)
        (media / ("hold-" + owner)).touch()
        held.append(owner)
        new = dict(release, sha=str(i + 1)*40, revisions=dict(release["revisions"], bot=str(i + 1)*40))
        st.operate(stack, "deploy", new)
        assert stack.current("web")["metadata"]["uid"] == web
        assert stack.current("frontend")["metadata"]["uid"] == frontend
        print("Replacement admitted", i + 1, "drainers", st.query("SELECT count(*) FROM bot_instances WHERE state='draining'"))
        assert len(stack.pods("bot")) == i + 2
        st.wait_for(lambda: st.query("SELECT count(*) FROM bot_instances WHERE state='draining'") == str(i + 1),
                    "missing draining heartbeat", 15)
        assert st.query("SELECT count(*) FROM live_voice_owners") == str(i + 1)
        assert st.query("SELECT count(*) FROM eligible_bot_instances") == "1"
    # A metadata-only patch at capacity must not request a fifth bot.
    stack.apply_component("bot", dict(new, config=configs))
    assert "cpu" not in stack.current("bot")["spec"]["containers"][0]["resources"]["limits"]
    for pod in reversed(held):
        (media / ("hold-" + pod)).unlink()
        st.wait_for(lambda: all(p["metadata"]["name"] != pod for p in stack.pods("bot")), "drain stayed alive", 50)
    restored = st.operate(stack, "rollback")
    st.quiet()
    assert restored["release"]["sha"] == "2"*40
    print("Migration, TLS, release verification, three drains and rollback passed")


if __name__ == "__main__":
    if os.getuid() == 0 or len(sys.argv) != 2:
        sys.exit("as an unprivileged user pass a verified catalog.json")
    data = json.loads(Path(sys.argv[1]).read_text())
    release = manifest.select(data, data["environments"]["staging"]["revision"], "1")
    release["images"]["bot"] = r.POSTGRES.split("@")[1]
    with tempfile.TemporaryDirectory() as tmp:
        docker("network", "create", NAME)
        try:
            exercise(Path(tmp), release)
        except Exception:
            subprocess.run(["docker", "exec", NAME, "kubectl", "-n", st.NS, "get", "pods,jobs"])
            raise
        finally:
            subprocess.run(["docker", "rm", "-f", PROXY, NAME, DB], stdout=subprocess.DEVNULL)
            docker("network", "rm", NAME)
