#!/usr/bin/python3 -I
"""Installed production helper. Only fixed operations and data-only releases."""
import fcntl
import hashlib
import json
import os
from pathlib import Path
import pwd
import re
import secrets
import shutil
import sys
from urllib.parse import urlsplit

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import release
import staging as st
from staging import preview, RUN
from preview import admission

NS = admission.PROD
HOST = "patrykstyla.com"
STATE = Path("/var/lib/sakiot-k3s-production")
MEDIA = Path("/var/lib/sakiot/data")
DEPLOY = MEDIA.parent / "deploy"
BUNDLES = Path("/var/lib/sakiot-production-bundles")
LEGACY = Path("/etc/nginx/sites-available/default.conf")
SITE = Path("/etc/nginx/sites-enabled/default.conf")
ROUTE = LEGACY.with_name("sakiot-production-k3s.conf")
WEB = "sakiot-web.service"
BOTS = "sakiot-fbi-agent@*.service"
MARKER = admission.ACTIVE


def query(sql):
    return RUN(["runuser", "-u", "postgres", "--", "psql", "-XqAt", "-v", "ON_ERROR_STOP=1",
                "-d", "sakiot_rouvas"], "BEGIN READ ONLY; SET LOCAL ROLE sakiot; "
               "SET LOCAL statement_timeout='5s';\n" + sql + ";\nCOMMIT;", sensitive=True)


def quiet():
    if query("""SELECT NOT EXISTS (SELECT FROM live_voice_owners)
        AND NOT EXISTS (SELECT FROM voice_session_leases WHERE heartbeat_at>now()-interval '120 seconds')
        AND NOT EXISTS (SELECT FROM recording_sessions WHERE state='active')""") != "t":
        raise RuntimeError("postpone production handoff until all calls have ended")


def ledger():
    return st.ledger(query)


def configuration():
    raw = RUN(["systemd-run", "--quiet", "--pipe", "--wait", "--collect", "--service-type=exec",
               "--uid=sakiot", "-p", "EnvironmentFile=/etc/sakiot/production.env",
               "/usr/bin/env", "-0"], sensitive=True)
    return dict(item.split("=", 1) for item in raw.split("\0") if "=" in item)


def settings(env):
    url = urlsplit(env["DATABASE_URL"])
    origin = "https://" + HOST
    if (url.scheme not in ("postgres", "postgresql") or url.username != "sakiot" or not url.password
            or url.hostname not in ("localhost", "127.0.0.1", "::1") or url.port not in (None, 5432)
            or url.path != "/sakiot_rouvas" or url.query or url.fragment
            or env.get("SAKIOT_DATA_DIR") != str(MEDIA) or env.get("PORT") != "8900"
            or env.get("DB_MAX_CONNECTIONS", "20") != "20"
            or env.get("CORS_ALLOWED_ORIGIN", "").rstrip("/") != origin
            or env.get("DISCORD_REDIRECT_URI") != origin + "/api/discord_login"):
        raise RuntimeError("unexpected production database, media or origin settings")
    database = f"postgres://sakiot:{url.password}@{preview.GATEWAY}/sakiot_rouvas"
    shared = dict(DATABASE_URL=database, SAKIOT_MEDIA_ARCHIVE_ENABLED=env["SAKIOT_MEDIA_ARCHIVE_ENABLED"],
                  FBI_AGENT_REGISTRY_SECRET=env["FBI_AGENT_REGISTRY_SECRET"], CORS_ALLOWED_ORIGIN=origin)
    if st.archive_enabled(env):
        shared.update({k: env[k] for k in st.ARCHIVE})
    web = dict(shared)
    web.update({k: env[k] for k in ("DISCORD_CLIENT_ID", "DISCORD_CLIENT_SECRET", "DISCORD_REDIRECT_URI",
                                     "JWT_ACCESS_SECRET", "JWT_REFRESH_SECRET")})
    web.update({k: env[k] for k in (*st.OPTIONAL, "OAUTH_ALLOWED_OPENER_ORIGINS",
                                     "OAUTH_ALLOWED_OPENER_HOST_SUFFIXES") if env.get(k)})
    bot = dict(shared)
    for key in ("DISCORD_TOKEN", "APPLICATION_ID"):
        if env.get(key + "_RELEASE", env[key]) != env[key]:
            raise RuntimeError("conflicting production Discord settings")
        bot[key] = bot[key + "_RELEASE"] = env[key]
    if not all(web.values()) or not all(bot.values()):
        raise RuntimeError("empty production setting")
    return {"web": web, "bot": bot, "migrate": {
        "DATABASE_URL": database + "?options=-c%20lock_timeout%3D5s"}}


def capacity(**plan):
    if int((preview.CONFIG / "slots").read_text()) != 1:
        raise RuntimeError("review preview reservation")
    return admission.admit(RUN, preview.sql, preview.STATE, NS, wait=60, **plan)


class Production(st.Staging):
    ns, host, port = NS, HOST, 8900
    label = "sakiot.io/primary-production"
    environment = "production"
    directory = HERE
    rolling = True
    dev_status = ("401", "404")
    config_revision = ""
    # A rollback proceeds without metrics, everything else requires them.
    monitored = True

    @property
    def state(self):
        return STATE

    def database(self, sql):
        return query(sql)

    def storage(self, name, node):
        obj = st.volume(name, node)
        obj["metadata"] = dict(name="sakiot-primary-production-" + name, labels={self.label: "yes"})
        obj["spec"]["claimRef"]["namespace"] = NS
        obj["spec"]["local"]["path"] = str(MEDIA if name == "media" else BUNDLES)
        return obj

    def job(self, action, data, attempt):
        obj = super().job(action, data, attempt)
        obj["spec"]["template"]["spec"]["priorityClassName"] = "sakiot-production"
        return obj

    def deployment(self, name, data):
        obj = super().deployment(name, data)
        spec = obj["spec"]["template"]["spec"]
        # Burstable pods are the first processes the kernel kills when the host
        # runs out of memory. This class gives the recorder -997 instead, and
        # exempts it from kubelet eviction. Web may die first, it restarts
        # without losing audio.
        spec["priorityClassName"] = "system-node-critical" if name == "bot" else "sakiot-production"
        if name == "frontend":
            return obj
        c = spec["containers"][0]
        c["workingDir"] = str(MEDIA)
        for mount in c["volumeMounts"]:
            if mount["name"] == "media":
                mount["mountPath"] = str(MEDIA)
        c["resources"] = dict(requests=dict(cpu="500m", memory="512Mi"))
        if name == "bot":
            # Its score would let a leak take the rest of the host down first.
            # The cap ends one in the bot's own container, which restarts and
            # resumes its calls within seconds. It normally uses under 50 MB.
            c["resources"]["limits"] = dict(memory="1Gi")
        env = dict(SAKIOT_DATA_DIR=str(MEDIA), OTEL_RESOURCE_ATTRIBUTES="deployment.environment=production")
        if name == "web":
            env.update(PORT="8900", DB_MAX_CONNECTIONS="20", SAKIOT_LOADTEST_ENABLED="false")
            c["ports"][0]["containerPort"] = 8900
            for probe in ("readinessProbe", "livenessProbe"):
                c[probe]["httpGet"]["port"] = 8900
        for e in c["env"]:
            if e["name"] in env:
                e["value"] = env[e["name"]]
        return obj

    def changed(self, name, data):
        old = self.app("get", "deployment", name, "--ignore-not-found", "-o", "json")
        return not old or not st.same_component(json.loads(old), self.desired(name, data))

    def overlap(self, name, data):
        pods = self.pods(name)
        # A failed surge can leave the healthy incumbent alongside a failed
        # candidate. Rolling back to that ReplicaSet needs no third process.
        if not self.changed(name, data):
            return max(1, len(pods))
        if len(pods) < 2:
            return len(pods) + 1
        desired = self.desired(name, data)["spec"]["template"]["spec"]["containers"][0]
        for pod in pods:
            meta = pod["metadata"]
            c = pod["spec"]["containers"][0]
            if (not meta.get("deletionTimestamp") and c["image"] == self.image(data, name)
                    and meta.get("annotations", {}).get("sakiot.io/config") == data["config"][name]
                    and c.get("env") == desired["env"]):
                return max(1, len(pods))
        return len(pods) + 1

    def apply_component(self, name, data):
        if name in ("web", "bot"):
            capacity(**{name + "s": self.overlap(name, data)})
        self.app("apply", obj=self.desired(name, data))
        if name == "bot":
            st.wait_for(lambda: self.bot_ready(data), "production bot failed admission", 620)
        else:
            self.app("rollout", "status", f"deployment/{name}", "--timeout=320s")
            self.verify(name, data)

    def check_route(self, data):
        preview.WebStack.check_route(self, data)
        address = self.kube("get", "service", "web", "-o", "jsonpath={.spec.clusterIP}")
        if self.http(address, 8900, "api/loadtest/live").rsplit("\n", 1)[-1] not in self.dev_status:
            raise RuntimeError("unexpected production simulator response")

    def verify_all(self, data):
        if not st.reversible(ledger(), data["migrations"]) or not self.bot_ready(data):
            raise RuntimeError("production schema or bot admission failed")
        for name in ("web", "frontend"):
            self.verify(name, data)
        if self.changed("web", data) or self.changed("bot", data):
            raise RuntimeError("production service template mismatch")
        self.check_route(data)

        def exported():
            try:
                self.metrics(data)
                return True
            except RuntimeError:
                return False
        try:
            st.wait_for(exported, "production application metrics missing", 180)
        except RuntimeError as exc:
            if self.monitored:
                raise
            print("warning:", exc, file=sys.stderr)

    def migrate(self, data, attempt):
        current = ledger()
        if st.migration_needed(current, data["migrations"]):
            # Unknown or destructive migrations remain forbidden while the
            # old systemd binaries and live drainers must remain compatible.
            approved = json.loads(st.EXPANSIONS.read_text())
            if any(approved.get(v) != h for v, h in data["migrations"].items() if v not in current):
                raise RuntimeError("unreviewed migration, require an additive compatibility review")
            RUN(["runuser", "-u", "sakiot", "--", "env", "SAKIOT_ENV_FILE=/etc/sakiot/production.env",
                 str(HERE.parents[1] / "backup/backup.sh"), "pre-migrate"], sensitive=True)
            self.task("migrate", data, attempt)
        if ledger() != data["migrations"]:
            raise RuntimeError("production migration verification failed")

    def rollout_primary(self, data, attempt, first, migrate=True):
        self.task("stage", data, attempt)
        if migrate:
            self.migrate(data, attempt)
        self.apply_component("frontend", data)
        if first:
            quiet()
            capacity(bots=2)
            self.apply_component("bot", data)
            quiet()
            RUN(["systemctl", "disable", "--now", legacy_unit()])
            quiet()
            if not self.bot_ready(data):
                raise RuntimeError("new bot lost eligibility")
            capacity(webs=2)
        # Finish a web surge before starting a second bot pool. Old calls
        # continue to use their original owners, including terminating pods.
        self.apply_component("web", data)
        if first:
            quiet()
            st.switch_site(ROUTE, SITE, LEGACY, ROUTE, HERE)
            self.check_route(data)
            RUN(["systemctl", "disable", "--now", WEB])
        else:
            self.apply_component("bot", data)
        self.verify_all(data)
        self.task("commit", data, attempt)


def read(name):
    path = STATE / name
    return json.loads(path.read_text()) if path.is_file() else None


def record(key):
    if not key or not re.fullmatch("[0-9a-f]{64}", key):
        raise RuntimeError("no verified production record")
    item = read(key)
    if not item or st.digest(item) != key:
        raise RuntimeError("corrupt production record")
    release.validate(item["release"], historical=True)
    return item


def promote(item):
    key = st.digest(item)
    preview.save(STATE / key, item)
    preview.save(STATE / "verified", key)
    (STATE / "pending").unlink(missing_ok=True)


def staged():
    if not st.MARKER.exists() or st.read("pending") or st.SITE.readlink() != st.ROUTE:
        raise RuntimeError("require completed k3s staging deployment")
    key = st.read("verified")
    value = st.receipt(key)
    data = st.live(value)
    stack = st.Staging()
    stack.verify_all(data)
    stack.metrics(data)
    return key, value["release"]


def legacy_unit():
    unit = (DEPLOY / "current-bot.unit").read_text().strip()
    if not re.fullmatch(r"sakiot-fbi-agent@v[0-9]+\.[0-9]+\.[0-9]+-[a-zA-Z0-9-]+\.service", unit):
        raise RuntimeError("unexpected legacy bot unit")
    return unit


def legacy_info():
    grpc = (DEPLOY / "current-bot.grpc").read_text().strip()
    if not re.fullmatch(r"127\.0\.0\.1:[0-9]{1,5}", grpc):
        raise RuntimeError("unexpected legacy gRPC endpoint")
    return dict(unit=legacy_unit(), grpc=grpc, sha=(DEPLOY / "current.sha").read_text().strip(),
                nginx=hashlib.sha256(LEGACY.read_bytes()).hexdigest())


def legacy_bot(info):
    revision = st.legacy_revision(info["unit"])
    return query(f"""SELECT count(*)=1 FROM eligible_bot_instances e JOIN bot_instances b USING(instance_id)
        WHERE b.grpc_address='{info["grpc"]}' AND b.release_id='{revision}' AND b.accepting_work
        AND b.heartbeat_at>now()-interval '30 seconds' AND b.pod_name IS NULL""") == "t"


def legacy_web(info):
    try:
        body = json.loads(RUN(["curl", "-sS", "--max-time", "5", "http://127.0.0.1:8900/healthz"]))
        return body["database"] == "ready" and body["failed_workers"] == [] and body["release_id"] == info["web"]
    except (RuntimeError, KeyError, ValueError):
        return False


def initial(stack, data):
    quiet()
    info = legacy_info()
    if (SITE.readlink() != LEGACY or st.units(WEB) != [WEB] or st.units(BOTS) != [info["unit"]]
            or info["sha"] != data["sha"] or ledger() != data["migrations"] or not legacy_bot(info)):
        raise RuntimeError("require matching compatible systemd production release, schema and bot")
    if stack.owned() and any(stack.pods(n) for n in ("web", "frontend", "bot")):
        raise RuntimeError("production pods already present")
    info["migrations"] = data["migrations"]
    info["frontend"] = json.loads(RUN(["curl", "-fsS", "--max-time", "8", "--resolve", HOST + ":443:127.0.0.1",
                                     "https://" + HOST + "/version.json"]))["commitSha"]
    info["web"] = json.loads(RUN(["curl", "-sS", "--max-time", "5", "http://127.0.0.1:8900/healthz"]))["release_id"]
    if not legacy_web(info) or not re.fullmatch("[a-f0-9]{40}", info["frontend"]):
        raise RuntimeError("unhealthy systemd origin")
    capacity(webs=2)
    return info


def fallback(stack):
    info = read("legacy")
    if (not info or any(info.get(k) != v for k, v in legacy_info().items())
            or not st.reversible(ledger(), info["migrations"])):
        raise RuntimeError("saved systemd release, vhost or schema changed")
    quiet()
    owned = stack.owned()
    if owned and stack.pods("web"):
        capacity(webs=2)
    capacity(bots=1 + (len(stack.pods("bot")) if owned else 0))
    RUN(["systemctl", "enable", "--now", info["unit"]])
    st.wait_for(lambda: legacy_bot(info), "legacy bot failed admission", 240)
    quiet()
    if owned:
        # End the idle k3s bot first to free its pool before the web overlap.
        stack.kube("delete", "deployment", "bot", "--ignore-not-found", "--cascade=foreground", "--timeout=180s")
        st.wait_for(lambda: not stack.pods("bot"), "production drains still active")
    quiet()
    capacity(webs=1 + (len(stack.pods("web")) if owned else 0))
    RUN(["systemctl", "enable", "--now", WEB])
    st.wait_for(lambda: legacy_web(info), "legacy web failed")
    quiet()
    st.switch_site(LEGACY, SITE, LEGACY, ROUTE, HERE)
    preview.WebStack.check_route(stack, {"revisions": {"frontend": info["frontend"]}})
    if owned:
        stack.kube("delete", "deployment", "web", "frontend", "--ignore-not-found",
                   "--cascade=foreground", "--timeout=180s")
    MARKER.unlink()
    print("Restored production systemd ownership")


def rollback_target(key, pending, sha):
    # Walk the local immutable history, never accept a tag-supplied image or config.
    seen = set()
    if not pending or st.digest(pending) == key:
        key = record(key)["previous"]
    while key and key not in seen:
        seen.add(key)
        item = record(key)
        if item["release"]["sha"] == sha:
            if not item.get("deployments"):
                release.validate(item["release"])
            if not st.reversible(ledger(), item["release"]["migrations"]):
                raise RuntimeError("rollback crosses a schema change not reviewed as additive, fix forward")
            return item
        key = item["previous"]
    raise RuntimeError("no matching prior verified production release")


def operate(stack, action, request):
    if action == "candidate":
        return staged()[1]
    first = action in ("cutover", "preflight")
    if first == MARKER.exists():
        raise RuntimeError("wrong production migration owner")
    if stack.owned() and any(not preview.job_result(job)
                             for job in json.loads(stack.kube("get", "jobs", "-o", "json"))["items"]):
        raise RuntimeError("wait for unfinished production jobs")
    if action == "fallback":
        return fallback(stack)
    pending, key = read("pending"), read("verified")
    if not first and (not key or SITE.readlink() != ROUTE or st.units(WEB) or st.units(BOTS)):
        raise RuntimeError("incomplete cutover, restore the systemd fallback")
    if action == "verify":
        item = record(key)
        if pending and st.digest(pending) != key:
            raise RuntimeError("finish the pending release first")
        stack.verify_all(st.live(item))
        if st.archive_enabled(configuration()):
            pod = stack.current("web")["metadata"]["name"]
            output = RUN(["kubectl", "-n", NS, "exec", pod, "-c", "web", "--",
                          "/usr/local/bin/web_server", "media", "probe"], sensitive=True)
            if output != "archive HEAD and Ogg range verified":
                raise RuntimeError("production archive probe failed")
        if pending:
            promote(item)
        return item

    deployments = None
    if action == "rollback":
        target = rollback_target(key, pending, request)
        data, configs, source = target["release"], target["config"], target["staging"]
        deployments = target.get("deployments")
        for ref in configs.values():
            stack.kube("get", "secret", ref, "-o", "name")
    else:
        source, verified = staged()
        data = release.bind(request, verified)
        values = st.load_settings(stack, lambda: settings(configuration()))
        if first:
            info = initial(stack, data)
            if action == "preflight":
                return {"sha": data["sha"], "version": data["version"], "staging": source}
            st.seed_assets(BUNDLES, HOST)
            preview.save(STATE / "legacy", info)
            # Reset pointers left by a previous completed systemd fallback.
            for name in ("verified", "pending"):
                (STATE / name).unlink(missing_ok=True)
            pending, key = None, None
            MARKER.touch(exist_ok=False)
        elif pending and pending["release"] != data:
            # After an append, a corrected build must match the new ledger exactly.
            if (ledger() == record(key)["release"]["migrations"]
                    or data["migrations"] != ledger() or data["migrations"] != pending["release"]["migrations"]):
                raise RuntimeError("retry or roll back the pending production deployment")
    if not first and not stack.owned():
        raise RuntimeError("production namespace missing")
    capacity()
    stack.bootstrap()
    if action != "rollback":
        configs = stack.configs(values)
        if pending and pending["config"] != configs:
            raise RuntimeError("pending production configuration changed")
    if not deployments:
        rendered = dict(data, config=configs)
        deployments = {name: stack.deployment(name, rendered) for name in st.APPS}
    item = dict(release=data, config=configs, staging=source, previous=key, deployments=deployments)
    if key:
        prior = record(key)
        if prior["release"] == data and prior["config"] == configs:
            item = prior
    live = st.live(item)
    # Reject oversized overlaps before touching the database or serving new assets.
    if not first:
        capacity(webs=stack.overlap("web", live))
        capacity(bots=stack.overlap("bot", live))
    preview.save(STATE / "pending", item)
    stack.rollout_primary(live, secrets.token_hex(8), first, migrate=action != "rollback")
    promote(item)
    return item


def main():
    actions = ("candidate", "preflight", "cutover", "deploy", "verify", "rollback", "fallback")
    if os.geteuid() or len(sys.argv) != 2 or sys.argv[1] not in actions:
        raise ValueError("invalid production action")
    os.umask(0o077)
    os.chdir("/")
    action = sys.argv[1]
    raw = sys.stdin.buffer.read(131073)
    if len(raw) > 131072:
        raise ValueError("oversized input")
    request = None
    if action in ("preflight", "deploy", "cutover"):
        request = release.validate(json.loads(raw))
    elif action == "rollback":
        request = raw.decode().strip()
        if not re.fullmatch("[a-f0-9]{40}", request):
            raise ValueError("invalid rollback revision")
    elif raw:
        raise ValueError("unexpected input")
    stack = Production()
    stack.monitored = action != "rollback"
    account = pwd.getpwnam("sakiot")
    stack.uid, stack.gid = account.pw_uid, account.pw_gid
    if (not stack.uid or not stack.gid or MEDIA.resolve() != MEDIA or not any((MEDIA / "voice_recordings").iterdir())
            or (MEDIA.stat().st_uid, MEDIA.stat().st_gid) != (stack.uid, stack.gid)
            or BUNDLES.resolve() != BUNDLES or BUNDLES.stat().st_uid != 10001):
        raise RuntimeError("unsafe production storage")
    with (DEPLOY / "deploy.lock").open() as engine, (preview.STATE / "lock").open("a") as shared:
        fcntl.flock(engine, fcntl.LOCK_EX)
        fcntl.flock(shared, fcntl.LOCK_EX)
        if action != "fallback":
            if action != "rollback" and shutil.disk_usage(MEDIA).free < 10 * 1024**3:
                raise RuntimeError("insufficient production disk space")
            stack.collector = st.collector(action)
        result = operate(stack, action, request)
        if result:
            print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    main()
