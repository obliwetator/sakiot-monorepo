"""Disposable staging deployment. No host kubectl, Discord, or real credentials."""
import json
import os
from pathlib import Path
from unittest.mock import patch
import secrets
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "k8s/staging"))
import staging as st
from staging import manifest, preview, r

NODE = "rancher/k3s@sha256:80bfd663457d6bab8f12c97a6023bd681ceca2a3e9de8279e995665a33a2b956"
EDGE = "nginx@sha256:1881968aff6f7cdcc4b888c00a11f4ce241ad7ec957e0cb4a9e19e93a3ff87ea"
NAME = "sakiot-staging-" + secrets.token_hex(5)
DB, PROXY = NAME + "-db", NAME + "-edge"
PSQL = ["psql", "-U", "postgres", "-XAtq", "-v", "ON_ERROR_STOP=1"]
run = preview.run
TLS = "/etc/letsencrypt/live/" + st.HOST


def docker(*args, data=None):
    return run(["docker", *map(str, args)], data)


def address(name):
    return docker("inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", name)


def wait_ready(*args):
    for _ in range(80):
        if subprocess.run(["docker", "exec", *args], capture_output=True, check=False).returncode == 0:
            return
        time.sleep(1)
    raise RuntimeError("readiness timeout: " + args[0])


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


def database_drill(stack, release, configs):
    # A failed Job must stay failed. Repair the cause and start a distinct
    # attempt against the same database, with no partial schema to undo.
    wrong = stack.configs({"migrate": {"DATABASE_URL":
        f"postgres://sakiot_staging:wrong@{preview.GATEWAY}/sakiot_staging"}})
    try:
        stack.task("migrate", dict(release, config=wrong), "bad-auth")
    except RuntimeError as exc:
        if "migrate-bad-auth failed" not in str(exc):
            raise
    else:
        raise AssertionError("migration with invalid credentials succeeded")
    failed = json.loads(stack.kube("get", "job", "migrate-bad-auth", "-o", "json"))
    assert failed["status"]["failed"] == 1 and failed["spec"]["backoffLimit"] == 0
    assert st.query("SELECT to_regclass('public._sqlx_migrations') IS NULL") == "t"
    stack.task("migrate", dict(release, config=configs), "first")
    assert st.ledger() == release["migrations"]
    # Exercise the actual PostgreSQL tools, entirely inside the transient DB.
    docker("exec", DB, "sh", "-ec", """
        pg_dump -U postgres -Fc -f /tmp/trial.dump sakiot_staging
        createdb -U postgres -O sakiot_staging restored
        pg_restore -U postgres --exit-on-error -d restored /tmp/trial.dump
    """)
    rows = docker("exec", DB, *PSQL, "-d", "restored", "-c",
                  "SELECT lpad(version::text,14,'0'),encode(checksum,'hex') FROM _sqlx_migrations WHERE success")
    assert dict(row.split("|") for row in rows.splitlines()) == release["migrations"]
    print("Failed SQLx Job, explicit retry and restore of the full ledger passed")


def long_call(stack, media, release):
    owner = stack.current("bot")["metadata"]["name"]
    hold = media / ("hold-" + owner)
    hold.touch()
    docker("exec", "-i", DB, *PSQL, "-d", "sakiot_staging", data=f"""
        INSERT INTO voice_session_leases (guild_id, channel_id, owner_instance_id, state)
        SELECT 42, 10, instance_id, 'active' FROM bot_instances
        WHERE pod_name='{owner}' AND accepting_work;
    """)
    route = """SELECT owner_instance_id, grpc_address, started_at FROM live_voice_owners
               JOIN voice_session_leases USING (guild_id, owner_instance_id) WHERE guild_id=42"""
    original = st.query(route)
    assert original
    web = stack.current("web")["metadata"]["uid"]
    frontend = stack.current("frontend")["metadata"]["uid"]
    for i in ("4", "5", "6"):
        changed = dict(release, sha=i*40, revisions=dict(release["revisions"], bot=i*40))
        st.operate(stack, "deploy", changed)
        st.wait_for(lambda: len(stack.pods("bot")) == 2, "idle predecessor still running", 50)
        draining = [p for p in stack.pods("bot") if p["metadata"].get("deletionTimestamp")]
        assert [p["metadata"]["name"] for p in draining] == [owner]
        for pod in stack.pods("bot"):
            resources = pod["spec"]["containers"][0]["resources"]
            assert resources["requests"] == {"cpu": "200m", "memory": "256Mi"}
            assert resources["limits"] == {"memory": "768Mi"}
        assert stack.current("web")["metadata"]["uid"] == web
        assert stack.current("frontend")["metadata"]["uid"] == frontend
        assert st.query(route) == original
        assert st.query("SELECT count(*) FROM eligible_bot_instances") == "1"

    # Interrupt a config-only update after it has replaced the web process.
    # Recovery must reuse that process and keep the original call address.
    bot = stack.current("bot")["metadata"]["uid"]
    env = dict(st.configuration(), SAKIOT_API_DOCS="false")
    verified = st.read("verified")
    with patch.object(st, "configuration", return_value=env):
        with patch.object(stack, "verify_all", side_effect=InterruptedError):
            try:
                st.operate(stack, "deploy", changed)
            except InterruptedError:
                pass
            else:
                raise AssertionError("interruption point never reached")
        assert st.read("pending") and st.read("verified") == verified
        replaced = stack.current("web")["metadata"]["uid"]
        assert replaced != web
        st.operate(stack, "deploy", changed)
        assert not st.read("pending") and st.read("verified") != verified
        assert stack.current("web")["metadata"]["uid"] == replaced
        assert stack.current("frontend")["metadata"]["uid"] == frontend
        assert stack.current("bot")["metadata"]["uid"] == bot
        assert st.query(route) == original
    st.operate(stack, "rollback")
    assert stack.current("bot")["metadata"]["uid"] == bot
    assert st.query(route) == original
    hold.unlink()
    st.wait_for(lambda: len(stack.pods("bot")) == 1, "owner did not terminate", 50)
    st.quiet()
    print("Long call retained its lease and jam target through three updates, web interruption, retry and rollback")


def rollback_after_upgrade(stack, release, tmp):
    # An engine refresh changes the templates, a release adds a migration and
    # the collector stops. The previous release must still come back exactly.
    before = st.receipt(st.read("verified"))
    env = {e["name"] for e in stack.current("bot")["spec"]["containers"][0]["env"]}
    web = stack.current("web")["metadata"]["uid"]
    render = stack.deployment

    def newer(name, data):
        obj = render(name, data)
        if name == "bot":
            obj["spec"]["template"]["spec"]["containers"][0]["env"].append(dict(name="NEW_SETTING", value="1"))
        return obj

    with patch.object(manifest, "templates", return_value="f"*64), patch.object(stack, "deployment", newer):
        st.operate(stack, "deploy", dict(release, sha="7"*40, templates="f"*64,
                                         revisions=dict(release["revisions"], bot="7"*40)))
        changed = {e["name"] for e in stack.current("bot")["spec"]["containers"][0]["env"]}
        assert changed - env == {"NEW_SETTING"}
        docker("exec", "-i", DB, *PSQL, "-d", "sakiot_staging", data="""
            INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
            VALUES (20991231000000, 'later', true, decode(repeat('ab', 48), 'hex'), 1);
        """)
        policy = stack.kube("get", "networkpolicy", "collector", "-o", "jsonpath={.spec}")
        stack.collector = None
        try:
            st.operate(stack, "rollback")
        except RuntimeError as exc:
            assert "not reviewed" in str(exc)
        else:
            raise AssertionError("rollback crossed an unreviewed migration")
        approved = tmp / "expansions.json"
        approved.write_text(json.dumps({"20991231000000": "ab"*48}))
        with patch.object(st, "EXPANSIONS", approved):
            restored = st.operate(stack, "rollback")
            st.operate(stack, "verify", restored["release"]["sha"])
    assert restored["release"] == before["release"] and restored["deployments"] == before["deployments"]
    assert {e["name"] for e in stack.current("bot")["spec"]["containers"][0]["env"]} == env
    assert stack.current("web")["metadata"]["uid"] == web
    assert stack.kube("get", "networkpolicy", "collector", "-o", "jsonpath={.spec}") == policy
    print("Rollback restored the saved deployment across a renderer change, a reviewed migration and a lost collector")


def check_voice_policy(stack):
    policies = {p["metadata"]["name"]: p["spec"] for p in
                json.loads(stack.kube("get", "networkpolicies", "-o", "json"))["items"]}
    voice = policies["discord-voice"]
    assert voice["podSelector"] == {"matchLabels": {"app": "bot"}}
    assert voice["policyTypes"] == ["Egress"]
    rule, = voice["egress"]
    shared = policies["discord-and-archive"]["egress"]
    https, = [r for r in shared if {"protocol": "TCP", "port": 443} in r["ports"]]
    assert rule["to"] == https["to"]
    assert rule["to"][0]["ipBlock"]["cidr"] == "0.0.0.0/0"
    assert "10.0.0.0/8" in rule["to"][0]["ipBlock"]["except"]
    assert {(p["protocol"], p["port"], p.get("endPort")) for p in rule["ports"]} == {
        ("TCP", port, None) for port in (2053, 2083, 2087, 2096, 8443)
    } | {("UDP", 1024, 65535)}


def exercise(tmp, release):
    st.STATE = preview.CONFIG = tmp
    preview.admission.ACTIVE = tmp / "production.active"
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
    # The settings check compares these with the examples they come from.
    st.SETTINGS = tmp
    for environment in ("staging", "production"):
        name = environment + ".env"
        (tmp / name).write_text((st.HERE.parents[1] / (name + ".example")).read_text())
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
    # The installers' access rules, the staging one twice to prove it reruns.
    # Docker NAT rewrites the pod source IP to the disposable node IP.
    rules = (preview.HERE / "install-hba.sh").read_text() + (st.HERE / "install-hba.sh").read_text() * 2
    docker("exec", "-i", DB, "sh", "-es", data=(
        'umask 077\nconf=/tmp\n'
        'pg() { psql -U postgres -XqAt -d postgres -v ON_ERROR_STOP=1 -c "$1"; }\n'
        + rules.replace("10.42.0.0/16", address(NAME) + "/32")))
    docker("exec", "-i", DB, *PSQL, "-d", "postgres", data="""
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
        DISCORD_TOKEN="unused", APPLICATION_ID="1", FBI_AGENT_REGISTRY_SECRET="local")
    print("Pulling verified components into isolated k3s")
    for ref in (stack.image(release, n) for n in ("migrate", "web", "frontend")):
        docker("exec", NAME, "ctr", "images", "pull", ref)
    stack.bootstrap()
    check_voice_policy(stack)
    configs = stack.configs(st.split_settings(st.configuration()))
    print("Migrating fresh disposable PostgreSQL through SQLx Job")
    database_drill(stack, release, configs)
    st.quiet()
    # The first handoff's legacy systemd operations are tested separately.
    rendered = {name: stack.deployment(name, dict(release, config=configs)) for name in st.APPS}
    st.preview.save(tmp / "pending", st.render_record(release, configs, None, rendered))
    with patch.object(st, "switch"), patch.object(st, "legacy_unit", return_value="legacy"):
        stack.rollout_primary(dict(release, config=configs), "first", True)
    stack.rolling = False
    st.promote(st.read("pending"))
    st.operate(stack, "verify", release["sha"])
    curl = ["curl", "-fsS", "--max-time", "8", "--resolve", st.HOST + ":443:127.0.0.1"]
    origin = "https://" + st.HOST
    assert local([*curl, "-c", "/tmp/test.cookies", "-H", "X-Dev-Login-Secret: test",
                  origin + "/api/dev_login"]) == "dev login ok"
    assert json.loads(local([*curl, "-b", "/tmp/test.cookies", origin + "/api/users/current/sessions"]))
    print("Dev login and authenticated session lookup through TLS passed")
    web = stack.current("web")["metadata"]["uid"]
    frontend = stack.current("frontend")["metadata"]["uid"]
    print("Testing three simultaneous terminations and independent updates")
    held = []
    for i in range(3):
        owner = stack.current("bot")["metadata"]["name"]
        docker("exec", "-i", DB, *PSQL, "-d", "sakiot_staging", data=f"""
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
        print("Replacement admitted", i + 1, "drainers",
              st.query("SELECT count(*) FROM bot_instances WHERE state='draining'"))
        assert len(stack.pods("bot")) == i + 2
        st.wait_for(lambda i=i: st.query("SELECT count(*) FROM bot_instances WHERE state='draining'") == str(i + 1),
                    "missing draining heartbeat", 15)
        assert st.query("SELECT count(*) FROM live_voice_owners") == str(i + 1)
        assert st.query("SELECT count(*) FROM eligible_bot_instances") == "1"
    # A metadata-only patch at capacity must not request a fifth bot.
    stack.apply_component("bot", dict(new, config=configs))
    assert "cpu" not in stack.current("bot")["spec"]["containers"][0]["resources"]["limits"]
    for pod in reversed(held):
        (media / ("hold-" + pod)).unlink()
        st.wait_for(lambda pod=pod: all(p["metadata"]["name"] != pod for p in stack.pods("bot")),
                    "drain stayed alive", 50)
    restored = st.operate(stack, "rollback")
    st.quiet()
    assert restored["release"]["sha"] == "2"*40
    print("Migration, TLS, release verification, three drains and rollback passed")
    long_call(stack, media, release)
    rollback_after_upgrade(stack, release, tmp)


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
            subprocess.run(["docker", "exec", NAME, "kubectl", "-n", st.NS, "get", "pods,jobs"], check=False)
            raise
        finally:
            subprocess.run(["docker", "rm", "-f", PROXY, NAME, DB], stdout=subprocess.DEVNULL, check=False)
            docker("network", "rm", NAME)
