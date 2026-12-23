#!/usr/bin/python3 -I
"""Installed staging entry point. Only fixed Actions verbs, no shell or cluster input."""
import base64
import fcntl
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import pwd
import re
import secrets
import shutil
import sys
import time
from urllib.parse import urlsplit

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "preview"))
import manifest
import preview
import resources as r

NS = "sakiot-staging"
HOST = "staging.patrykstyla.com"
MEDIA = Path("/var/lib/sakiot-staging/data")
DEPLOY = MEDIA.parent / "deploy"
STATE = Path("/var/lib/sakiot-k3s-staging")
BUNDLES = Path("/var/lib/sakiot-staging-bundles")
MARKER = Path("/etc/sakiot/staging-k3s.active")
SITE = Path("/etc/nginx/sites-enabled") / HOST
LEGACY = Path("/etc/nginx/sites-available") / HOST
ROUTE = LEGACY.with_name(HOST + "-k3s")
WEB = "sakiot-staging-web.service"
LABEL = "sakiot.io/primary-staging"
APPS = ("frontend", "web", "bot")
# Additive migrations reviewed against older releases, by version and SHA-384.
EXPANSIONS = HERE.parent / "production/expansions.json"
SETTINGS = Path("/etc/sakiot")
ARCHIVE = tuple("SAKIOT_MEDIA_S3_" + key for key in
                ("ENDPOINT", "REGION", "BUCKET", "ACCESS_KEY_ID", "SECRET_ACCESS_KEY"))
OPTIONAL = ("SAKIOT_MEDIA_LOCAL_RETENTION_DAYS", "SAKIOT_MEDIA_LOCAL_CACHE_MAX_BYTES",
            "SAKIOT_MEDIA_LOCAL_PRUNE_ENABLED", "SAKIOT_RECORDING_PERMANENT_DELETE_ENABLED",
            "SAKIOT_SERVER_TIMING_HEADER")
# Settings no pod gets: the backup scripts read the first group, and the
# systemd fallback's deploy engine the second.
HOST_ONLY = frozenset("""
    AGE_KEY_FILE AGE_RECIPIENT B2_BACKUP_REMOTE BACKUP_DATABASE_URL BACKUP_DIR HEALTHCHECK_URL
    HOURLY_RETENTION_DAYS NIGHTLY_RETENTION_DAYS PREMIGRATE_RETENTION_DAYS RCLONE_CONFIG SAKIOT_SKIP_DB_BACKUP

    SAKIOT_BOT_UNIT_PREFIX SAKIOT_CACHE_DIR SAKIOT_CARGO_TARGET_DIR SAKIOT_CURRENT_ROOT
    SAKIOT_DEPLOY_STATE_DIR SAKIOT_FRONTEND_ROOT SAKIOT_KEEP_RELEASES SAKIOT_PRODUCTION_ENV_FILE
    SAKIOT_PROMOTION_ROOT SAKIOT_RELEASE_ROOT SAKIOT_REPOSITORY_URL SAKIOT_ROLLBACK_FORCE_REBUILD
    SAKIOT_SYSTEMCTL_USE_SUDO SAKIOT_TEST_DATABASE_URL SAKIOT_WEB_HEALTH_URL SAKIOT_WEB_REGISTRY_URL
    SAKIOT_WEB_UNIT VITE_API_URL
""".split())
RUN = preview.run


def query(sql, *, capacity=False):
    role = "" if capacity else "SET LOCAL ROLE sakiot_staging; "
    return RUN(["runuser", "-u", "postgres", "--", "psql", "-XqAt", "-v", "ON_ERROR_STOP=1",
                "-d", "sakiot_staging"], "BEGIN READ ONLY; " + role + "SET LOCAL statement_timeout='5s';\n"
               + sql + ";\nCOMMIT;", sensitive=True)


def quiet():
    # Check both legacy and pod owners, including joining calls and synthetic sessions.
    if query("""SELECT NOT EXISTS (SELECT FROM live_voice_owners)
        AND NOT EXISTS (SELECT FROM voice_session_leases WHERE heartbeat_at>now()-interval '120 seconds')
        AND NOT EXISTS (SELECT FROM recording_sessions WHERE state='active')""") != "t":
        raise RuntimeError("active staging voice work, postpone handoff")


def ledger(reader=None):
    rows = (reader or query)("SELECT version,encode(checksum,'hex'),success FROM _sqlx_migrations ORDER BY version")
    result = {}
    for row in rows.splitlines():
        version, checksum, ok = row.split("|")
        if ok != "t":
            raise RuntimeError("failed migration, repair before proceeding")
        result[version.zfill(14)] = checksum
    return result


def migration_needed(current, expected):
    if current == expected:
        return False
    if not current or sorted(current.items()) != sorted(expected.items())[:len(current)]:
        raise RuntimeError("refusing a changed, missing or out-of-order migration")
    return True


def reversible(current, target):
    # True when a release built for target can run on the current schema. Every
    # later migration must be listed as additive in the reviewed expansions.
    if current == target:
        return True
    if not target or sorted(current.items())[:len(target)] != sorted(target.items()):
        return False
    approved = json.loads(EXPANSIONS.read_text())
    return all(approved.get(v) == h for v, h in current.items() if v not in target)


def units(pattern):
    lines = RUN(["systemctl", "list-units", "--no-legend", "--plain",
                 "--state=active,activating,deactivating", pattern])
    return [row.split()[0] for row in lines.splitlines()]


def budget(bots, extra_web=False):
    # One preview, production, one simulator-enabled web, up to four bot
    # generations. During bootstrap one extra web has its simulator disabled.
    if not 1 <= bots <= 4:
        raise RuntimeError("wait for a staging bot to finish draining")
    staging = 16 + 5 * bots + (12 if extra_web else 0)
    return 29 + staging + 12, staging


def admit(bots, extra_web=False):
    total, staging = budget(bots, extra_web)
    if preview.admission.ACTIVE.exists():
        if extra_web:
            raise RuntimeError("restore production to systemd before staging handoff")
        return preview.admission.admit(RUN, preview.sql, preview.STATE, NS, bots=bots, wait=60)
    if (int((preview.CONFIG / "slots").read_text()) != 1
            or int((preview.CONFIG / "other-pools").read_text()) != 62
            or len(units("sakiot-fbi-agent@*.service")) != 1):
        raise RuntimeError("review preview/production connection reservations")
    if query(f"""SELECT current_setting('max_connections')::int
        - current_setting('superuser_reserved_connections')::int
        - coalesce(current_setting('reserved_connections',true)::int,0) - 20
        >= greatest({total},count(*)+5)
        AND (SELECT rolconnlimit=-1 OR rolconnlimit>={staging} FROM pg_roles WHERE rolname='sakiot_staging')
        AND (SELECT datconnlimit=-1 OR datconnlimit>={staging} FROM pg_database WHERE datname='sakiot_staging')
        FROM pg_catalog.pg_stat_activity WHERE backend_type='client backend'""", capacity=True) != "t":
        raise RuntimeError("insufficient connection headroom")


def configuration():
    # Use systemd's own EnvironmentFile parser. Never execute the file as root.
    raw = RUN(["systemd-run", "--quiet", "--pipe", "--wait", "--collect", "--service-type=exec",
               "--uid=sakiot-staging", "-p", "EnvironmentFile=/etc/sakiot/staging.env",
               "-p", "EnvironmentFile=/var/lib/sakiot-staging-shadow/web-pool.env",
               "/usr/bin/env", "-0"], sensitive=True)
    return dict(item.split("=", 1) for item in raw.split("\0") if "=" in item)


def assignments(path):
    # Names only, never values. An empty setting counts as unset.
    found = re.findall(r"^([A-Z][A-Z0-9_]*)=(.*)$", path.read_text(), re.M)
    return {name for name, value in found if value.strip().strip("'\"")}


def missing_settings(environment):
    # The uncommented lines of the example are required.
    example = HERE.parents[1] / (environment + ".env.example")
    return sorted(assignments(example) - assignments(SETTINGS / (environment + ".env")))


def undelivered(names, values, deployments):
    """Settings that reach no pod: neither copied into a Secret nor set in a template."""
    fixed = {e["name"] for d in deployments for c in d["spec"]["template"]["spec"]["containers"]
             for e in c.get("env", [])}
    return sorted(set(names) - HOST_ONLY - fixed - set().union(*values.values()))


def load_settings(stack, build):
    """Read an environment's settings, and refuse or report the ones that would get lost."""
    environment = stack.environment
    missing = missing_settings(environment)
    if missing:
        raise RuntimeError(f"set {', '.join(missing)} in /etc/sakiot/{environment}.env, "
                           f"ops/{environment}.env.example requires it")
    values = build()
    blank = dict(images=dict.fromkeys(manifest.COMPONENTS, ""), revisions=dict.fromkeys(manifest.COMPONENTS, ""),
                 config=dict.fromkeys(manifest.COMPONENTS, ""))
    lost = undelivered(assignments(SETTINGS / (environment + ".env")), values,
                       [stack.deployment(name, blank) for name in ("web", "bot")])
    if lost:
        print(f"::warning::{environment}.env sets {', '.join(lost)}, which no pod gets. "
              "Name it in the deploy helper, or remove it.", file=sys.stderr)
    return values


def warn_next_release():
    # Staging shows on the push what would stop the next production release.
    missing = missing_settings("production")
    if missing:
        print(f"::warning::production.env lacks {', '.join(missing)}. "
              "Releasing this commit fails until it is set.", file=sys.stderr)


def archive_enabled(env):
    return env["SAKIOT_MEDIA_ARCHIVE_ENABLED"].strip().lower() in ("1", "true", "yes", "on")


def web_settings(env):
    url = urlsplit(env["DATABASE_URL"])
    if (url.scheme not in ("postgres", "postgresql") or url.username != "sakiot_staging"
            or not url.password or url.hostname not in ("localhost", "127.0.0.1", "::1")
            or url.port not in (None, 5432) or url.path != "/sakiot_staging" or url.query or url.fragment
            or env.get("SAKIOT_DATA_DIR") != str(MEDIA) or env.get("PORT") != "8901"
            or env.get("DB_MAX_CONNECTIONS") != "8"):
        raise RuntimeError("unexpected staging database, media, port or pool settings")
    required = ["DEV_ACCOUNT_ID", "DEV_LOGIN_SECRET", "JWT_ACCESS_SECRET", "JWT_REFRESH_SECRET",
                "SAKIOT_MEDIA_ARCHIVE_ENABLED"]
    if archive_enabled(env):
        required.extend(ARCHIVE)
    if not all(env.get(k) for k in required):
        raise RuntimeError("missing staging web settings")
    values = {key: env[key] for key in [*required, *OPTIONAL] if key in env}
    values["DATABASE_URL"] = f"postgres://sakiot_staging:{url.password}@{preview.GATEWAY}/sakiot_staging"
    return values


def split_settings(env):
    web = web_settings(env)
    for key in ("DISCORD_CLIENT_ID", "DISCORD_CLIENT_SECRET", "FBI_AGENT_REGISTRY_SECRET",
                "DISCORD_REDIRECT_URI", "CORS_ALLOWED_ORIGIN"):
        web[key] = env[key]
    for key in ("OAUTH_ALLOWED_OPENER_ORIGINS", "OAUTH_ALLOWED_OPENER_HOST_SUFFIXES", "SAKIOT_API_DOCS"):
        if env.get(key):
            web[key] = env[key]
    if (web["CORS_ALLOWED_ORIGIN"].rstrip("/") != "https://" + HOST
            or web["DISCORD_REDIRECT_URI"] != "https://" + HOST + "/api/discord_login"):
        raise ValueError("unexpected staging origins")
    bot = {k: env[k] for k in ("DISCORD_TOKEN", "APPLICATION_ID",
                               "FBI_AGENT_REGISTRY_SECRET", "CORS_ALLOWED_ORIGIN")}
    # Bot images up to 1.17.x read the profile-named pair. Keep it until the
    # rollback floor passes them.
    bot.update(DISCORD_TOKEN_RELEASE=bot["DISCORD_TOKEN"], APPLICATION_ID_RELEASE=bot["APPLICATION_ID"])
    bot.update(DATABASE_URL=web["DATABASE_URL"], SAKIOT_MEDIA_ARCHIVE_ENABLED=web["SAKIOT_MEDIA_ARCHIVE_ENABLED"])
    if archive_enabled(web):
        bot.update({k: web[k] for k in ARCHIVE})
    if not all(bot.values()) or not all(web.values()):
        raise ValueError("missing staging credentials")
    return {"web": web, "bot": bot, "migrate": {"DATABASE_URL": web["DATABASE_URL"]}}


def switch(target):
    switch_site(target, SITE, LEGACY, ROUTE, HERE)


def switch_site(target, site, legacy, route, directory):
    old = site.readlink()
    if old not in (legacy, route) or target not in (legacy, route):
        raise RuntimeError("unmanaged nginx link")
    if target == route and old == legacy:
        # Keep the enabled site independent of deploy-engine refreshes.
        copy = route.with_suffix(".tmp-" + secrets.token_hex(8))
        copy.write_bytes((directory / "nginx.conf").read_bytes())
        copy.replace(route)
    def replace(path):
        link = site.parent / (".sakiot-" + secrets.token_hex(8))
        link.symlink_to(path)
        link.replace(site)
    replace(target)
    try:
        RUN(["nginx", "-t"])
        RUN(["systemctl", "reload", "nginx"])
    except Exception:
        replace(old)
        RUN(["nginx", "-t"])
        RUN(["systemctl", "reload", "nginx"])
        raise


def digest(data):
    return hashlib.sha256(json.dumps(data, sort_keys=True).encode()).hexdigest()


def read(name):
    path = STATE / name
    return json.loads(path.read_text()) if path.exists() else None


def legacy_unit():
    unit = (DEPLOY / "current-bot.unit").read_text().strip()
    if not re.fullmatch(r"sakiot-staging-fbi-agent@staging-[a-zA-Z0-9-]+\.service", unit):
        raise RuntimeError("unrecognized legacy staging unit")
    return unit


def wait_for(check, message, seconds=150):
    deadline = time.monotonic() + seconds
    while not check():
        if time.monotonic() >= deadline:
            raise RuntimeError(message)
        time.sleep(3)


def collector_address():
    info = preview.run(["docker", "inspect", "-f",
                        '{{json (index .NetworkSettings.Ports "4317/tcp")}}'
                        '{{range .NetworkSettings.Networks}} {{.IPAddress}}{{end}}', "otel-collector"])
    bindings, value = info.split()
    if {"HostIp": preview.GATEWAY, "HostPort": "4317"} not in (json.loads(bindings) or []):
        raise RuntimeError("publish OTLP gRPC on the private Docker gateway before deploying")
    if ipaddress.ip_address(value) not in ipaddress.ip_network("172.18.0.0/16"):
        raise RuntimeError("unexpected collector network")
    return value


def collector(action):
    # Monitoring must never block a rollback. The installed policy stays.
    try:
        return collector_address()
    except (RuntimeError, ValueError):
        if action != "rollback":
            raise
        print("warning: collector unavailable, keeping its installed network policy", file=sys.stderr)
        return None


def volume(name, node):
    media = name == "media"
    return dict(apiVersion="v1", kind="PersistentVolume",
                metadata=dict(name="sakiot-primary-staging-" + name, labels={LABEL: "yes"}),
                spec=dict(capacity=dict(storage="4Gi" if media else "1Gi"), accessModes=["ReadWriteOnce"],
                          storageClassName="", persistentVolumeReclaimPolicy="Retain",
                          claimRef=dict(namespace=NS, name=name), local=dict(path=str(MEDIA if media else BUNDLES)),
                          nodeAffinity=dict(required=dict(nodeSelectorTerms=[dict(matchExpressions=[
                              dict(key="kubernetes.io/hostname", operator="In", values=[node])])]))))


class Staging(preview.WebStack):
    ns = NS
    host = HOST
    surge = False
    environment = "staging"
    directory = HERE
    label = LABEL
    port = 8901
    # Set by main() from the account that owns the media, and the collector.
    uid: int
    gid: int
    collector: str | None
    config_revision: str

    @property
    def state(self):
        return STATE

    def database(self, sql):
        return query(sql)

    def storage(self, name, node):
        return volume(name, node)

    standby = False
    rolling = False

    def image(self, release, name):
        if name not in manifest.COMPONENTS:
            raise ValueError("invalid staging component")
        return manifest.REGISTRY + "/sakiot-" + name + "@" + release["images"][name]

    def job(self, action, release, attempt):
        if action in ("stage", "commit"):
            obj = r.job(action, release, attempt)
            spec = obj["spec"]["template"]["spec"]
            spec.pop("priorityClassName")
            # Keep replaced assets for 30 days.
            spec["containers"][0]["command"].append("30")
            if action == "stage":
                spec["initContainers"][0]["image"] = self.image(release, "frontend")
            return obj
        if action != "migrate":
            raise ValueError("unknown staging job")
        main = r.container("sqlx", self.image(release, "migrate"),
                           envFrom=[dict(secretRef=dict(name=release["config"]["migrate"]))],
                           command=["/usr/local/bin/sqlx", "migrate", "run", "--source", "/migrations"])
        template = r.template("migrate", main, [], database=True)
        template["spec"].pop("priorityClassName")
        template["spec"]["restartPolicy"] = "Never"
        return dict(apiVersion="batch/v1", kind="Job", metadata=dict(name="migrate-" + attempt),
                    spec=dict(template=template, backoffLimit=0, activeDeadlineSeconds=300,
                              ttlSecondsAfterFinished=86400))

    def deployment(self, name, release):
        if name in ("frontend", "web"):
            obj = r.deployment(name, release, "unused")
            pod = obj["spec"]["template"]["spec"]
            pod.pop("priorityClassName")
            c = pod["containers"][0]
            c["image"] = self.image(release, name)
            if name == "frontend":
                return obj
            # A local PV with fsGroup can trigger recursive permission changes.
            pod["securityContext"].pop("fsGroup")
            pod["securityContext"].update(runAsUser=self.uid, runAsGroup=self.gid)
            c["resources"] = dict(requests=dict(cpu="150m", memory="384Mi"),
                                  limits=dict(cpu="1", memory="1024Mi"))
            c["ports"][0]["containerPort"] = 8901
            for probe in ("readinessProbe", "livenessProbe"):
                c[probe]["httpGet"]["port"] = 8901
            c["volumeMounts"] = [v for v in c["volumeMounts"] if v["name"] != "media"]
            r.mount(c, "media", str(MEDIA))
            c["command"] = ["sh", "-ec", "umask 0007; exec /usr/local/bin/web_server"]
            if not self.rolling:
                obj["spec"]["strategy"] = dict(type="Recreate", rollingUpdate=None)
            env = dict(PORT="8901", HOST="0.0.0.0", DB_MAX_CONNECTIONS="8",
                       SAKIOT_LOADTEST_ENABLED="false" if self.standby else "true")
        elif name == "bot":
            c = r.container("bot", self.image(release, name),
                            ports=[dict(name="grpc", containerPort=50051)],
                            readinessProbe=dict(grpc=dict(port=50051), timeoutSeconds=3,
                                                periodSeconds=5, failureThreshold=2))
            c["resources"] = dict(requests=dict(cpu="200m", memory="256Mi"),
                                  limits=dict(memory="768Mi"))
            r.mount(c, "media", str(MEDIA))
            pod = r.template(name, c, [r.pvc("media")], database=True)
            pod["spec"].pop("priorityClassName")
            pod["spec"]["securityContext"].pop("fsGroup")
            pod["spec"]["securityContext"].update(runAsUser=self.uid, runAsGroup=self.gid)
            pod["spec"]["terminationGracePeriodSeconds"] = 86400
            obj = dict(apiVersion="apps/v1", kind="Deployment", metadata=dict(name=name),
                       spec=dict(replicas=1, revisionHistoryLimit=4, progressDeadlineSeconds=600,
                                 minReadySeconds=10, selector=dict(matchLabels=dict(app=name)),
                                 strategy=dict(type="RollingUpdate", rollingUpdate=dict(maxSurge=1, maxUnavailable=0)),
                                 template=pod))
            c["command"] = ["sh", "-ec", "umask 0007; exec /usr/local/bin/fbi_agent"]
            env = dict(BOT_RUNTIME="k3s", IMAGE_REVISION=release["revisions"]["bot"],
                       GRPC_ADDR="0.0.0.0:50051", DRAIN_TIMEOUT_SECONDS="84600")
        else:
            raise ValueError("unknown deployment")
        c["workingDir"] = str(MEDIA)
        env.update(RELEASE_ID=release["revisions"][name], SAKIOT_DATA_DIR=str(MEDIA),
                   OTEL_RESOURCE_ATTRIBUTES="deployment.environment=staging",
                   OTEL_EXPORTER_OTLP_ENDPOINT=f"http://{preview.GATEWAY}:4317")
        c["env"] = [dict(name=k, value=v) for k, v in env.items()]
        if name == "bot":
            for key, path in (("POD_IP", "status.podIP"), ("POD_NAME", "metadata.name"), ("POD_UID", "metadata.uid")):
                c["env"].append(dict(name=key, valueFrom=dict(fieldRef=dict(apiVersion="v1", fieldPath=path))))
        c["envFrom"] = [dict(secretRef=dict(name=release["config"][name]))]
        obj["spec"]["template"]["metadata"]["annotations"] = {"sakiot.io/config": release["config"][name]}
        return obj

    def desired(self, name, release):
        # A recorded release is restored exactly as it ran. An installed
        # renderer that changed since then cannot alter or block it.
        return release.get("deployments", {}).get(name) or self.deployment(name, release)

    def owned(self):
        result = self.kube("get", "namespace", self.ns, "-o", "json", "--ignore-not-found")
        if not result:
            return False
        meta = json.loads(result)["metadata"]
        if meta.get("labels", {}).get(self.label) != "yes" or meta.get("deletionTimestamp"):
            raise RuntimeError("unmanaged primary namespace")
        return True

    def bootstrap(self):
        if not self.owned():
            self.kube("create", obj=dict(apiVersion="v1", kind="Namespace", metadata=dict(
                name=self.ns, labels={self.label: "yes", "pod-security.kubernetes.io/enforce": "restricted"})))
        nodes = json.loads(self.kube("get", "nodes", "-o", "json"))["items"]
        if len(nodes) != 1:
            raise RuntimeError("expected one local PV node")
        for name in ("media", "bundles"):
            desired = self.storage(name, nodes[0]["metadata"]["labels"]["kubernetes.io/hostname"])
            pv = desired["metadata"]["name"]
            existing = self.kube("get", "pv", pv, "-o", "json", "--ignore-not-found")
            if existing:
                live = json.loads(existing)
                spec = live["spec"]
                if (live["metadata"].get("labels", {}).get(self.label) != "yes"
                        or any(spec["claimRef"][k] != v for k, v in desired["spec"]["claimRef"].items())
                        or any(spec.get(k, "") != desired["spec"][k] for k in
                               ("local", "nodeAffinity", "storageClassName", "persistentVolumeReclaimPolicy"))):
                    raise RuntimeError("unexpected primary PV")
            else:
                self.kube("create", obj=desired)
        self.kube("apply", "-k", str(self.directory / "base"))
        for name in ("media", "bundles"):
            self.kube("wait", "pvc/" + name, "--for=jsonpath={.status.phase}=Bound", "--timeout=60s")
            bound = self.kube("get", "pvc", name, "-o", "jsonpath={.spec.volumeName}")
            if bound != "sakiot-primary-" + self.environment + "-" + name:
                raise RuntimeError("unexpected primary PVC")
        if self.collector:
            self.kube("apply", obj=self.collector_policy())
        self.kube("apply", obj=dict(apiVersion="v1", kind="ConfigMap", metadata=dict(name="publisher"),
                                    data={"assets.py": (preview.HERE / "assets.py").read_text()}))
        auth = json.loads((preview.CONFIG / "docker.json").read_text())["auths"]["ghcr.io"]["auth"]
        self.kube("apply", "--server-side", obj=dict(apiVersion="v1", kind="Secret", metadata=dict(name="ghcr"),
                  type="kubernetes.io/dockerconfigjson", data={".dockerconfigjson": base64.b64encode(
                      json.dumps({"auths": {"ghcr.io": {"auth": auth}}}).encode()).decode()}))

    def collector_policy(self):
        # Docker DNAT rewrites the private published address to the collector.
        # Allow exactly those two destinations regardless of policy hook order.
        if not self.collector:
            raise RuntimeError("unknown collector address")
        peers = [{"ipBlock": {"cidr": ip + "/32"}} for ip in (preview.GATEWAY, self.collector)]
        apps = dict(matchExpressions=[dict(key="app", operator="In", values=["web", "bot"])])
        return dict(apiVersion="networking.k8s.io/v1", kind="NetworkPolicy", metadata=dict(name="collector"),
                    spec=dict(podSelector=apps, policyTypes=["Egress"],
                              egress=[{"to": peers, "ports": [{"protocol": "TCP", "port": 4317}]}]))

    def configs(self, values):
        # Reference immutable, component-scoped credentials. A keyed digest
        # avoids publishing an offline verifier for any individual setting.
        import hmac
        key = (self.state / "config-key").read_bytes()
        if len(key) != 32:
            raise RuntimeError("invalid primary config key")
        refs = {}
        for name, fields in values.items():
            data = {k: base64.b64encode(v.encode()).decode() for k, v in fields.items()}
            tag = hmac.digest(key, json.dumps(data, sort_keys=True).encode(), "sha256").hex()[:32]
            refs[name] = name + "-" + tag
            self.kube("apply", "--server-side", obj=dict(apiVersion="v1", kind="Secret", immutable=True,
                      metadata=dict(name=refs[name]), type="Opaque", data=data))
        return refs

    def pods(self, name):
        items = json.loads(self.app("get", "pods", "-l", "app=" + name, "-o", "json"))["items"]
        return [p for p in items if p.get("status", {}).get("phase") not in ("Failed", "Succeeded")]

    def current(self, name):
        pods = [p for p in self.pods(name) if not p["metadata"].get("deletionTimestamp")]
        if len(pods) != 1:
            raise RuntimeError("expected one current " + name)
        return pods[0]

    def bot_ready(self, release):
        # Terminating pods can keep calls for a day. Never wait for those
        # pods to exit, and never credit them with the replacement's readiness.
        dep = json.loads(self.app("get", "deployment", "bot", "-o", "json"))
        status = dep.get("status", {})
        if (status.get("observedGeneration") != dep["metadata"]["generation"]
                or status.get("availableReplicas") != 1 or status.get("updatedReplicas") != 1
                or status.get("replicas") != 1):
            return False
        pods = [p for p in self.pods("bot") if not p["metadata"].get("deletionTimestamp")]
        if len(pods) != 1:
            return False
        pod = pods[0]
        meta = pod["metadata"]
        containers = pod["status"].get("containerStatuses", [])
        if not containers or not containers[0]["ready"]:
            return False
        if (containers[0]["imageID"].split("@")[-1] != release["images"]["bot"]
                or pod["spec"]["containers"][0]["image"] != self.image(release, "bot")
                or meta["annotations"]["sakiot.io/config"] != release["config"]["bot"]):
            return False
        address = ipaddress.IPv4Address(pod["status"]["podIP"])
        uid, name = meta["uid"], meta["name"]
        rev = release["revisions"]["bot"]
        if not re.fullmatch("[a-f0-9-]{36}", uid) or not re.fullmatch("bot-[a-z0-9-]+", name):
            raise RuntimeError("invalid bot identity")
        return self.database(f"""SELECT count(*)=1 FROM eligible_bot_instances e JOIN bot_instances b USING(instance_id)
            WHERE b.accepting_work AND b.instance_id LIKE '{uid}-%' AND b.pod_name='{name}'
              AND b.grpc_address='{address}:50051' AND b.image_revision='{rev}' AND b.release_id='{rev}'
              AND b.heartbeat_at>now()-interval '30 seconds'""") == "t"

    def apply_component(self, name, release):
        # The first handoff changes the web template between its two stages.
        obj = self.deployment(name, release) if self.standby or self.rolling else self.desired(name, release)
        if name == "bot":
            existing = self.app("get", "deployment", name, "--ignore-not-found", "-o", "json")
            changed = not existing or not same_component(json.loads(existing), obj)
            admit(max(1, len(self.pods("bot")) + int(changed)))
        self.app("apply", obj=obj)
        if name == "bot":
            wait_for(lambda: self.bot_ready(release), "bot failed to become eligible", 620)
        else:
            self.app("rollout", "status", f"deployment/{name}", "--timeout=320s")
            self.verify(name, release)

    def verify_all(self, release):
        if not reversible(ledger(), release["migrations"]) or not self.bot_ready(release):
            raise RuntimeError("staging schema or bot verification failed")
        for name in ("web", "frontend"):
            self.verify(name, release)
            pod = self.current(name)
            if name == "web":
                c = pod["spec"]["containers"][0]
                if (c["envFrom"][0]["secretRef"]["name"] != release["config"]["web"]
                        or not any(e["name"] == "SAKIOT_LOADTEST_ENABLED" and e.get("value") == "true"
                                   for e in c["env"])):
                    raise RuntimeError("web configuration mismatch")
        preview.WebStack.check_route(self, release)
        # Main staging owns the simulator. Its API must exist and require auth.
        address = self.kube("get", "service", "web", "-o", "jsonpath={.spec.clusterIP}")
        if not self.http(address, 8900, "api/loadtest/live").endswith("\n403"):
            raise RuntimeError("staging simulator missing or unprotected")

    def metrics(self, release):
        # Manual check after the collector has had time to export. Use the
        # current process identities, even when a rollback reused a revision.
        web = self.current("web")["metadata"]["name"]
        bot = self.current("bot")["metadata"]["uid"]
        for name, metric, label, prefix in (
            ("web", 'web_server_build_info{exported_job="web_server",service_port="' + str(self.port) + '"',
             "service_instance_id", web + ":"),
            ("bot", 'bot_up{exported_job="fbi-agent"', "instance_id", bot + "-"),
        ):
            selector = (metric + ',job="otel-collector",deployment_environment="' + self.environment + '",release_id="'
                        + release["revisions"][name] + '"}')
            result = json.loads(RUN(["curl", "-fsSG", "--max-time", "8", "--noproxy", "*",
                                     "http://127.0.0.1:9090/api/v1/query", "--data-urlencode", "query=" + selector]))
            if not any(row["metric"].get(label, "").startswith(prefix) and float(row["value"][1]) == 1
                       for row in result["data"]["result"]):
                raise RuntimeError("missing current " + name + " metric, check collector or retry in two minutes")

    def evidence(self, release):
        self.metrics(release)
        web = self.current("web")["metadata"]["name"]
        if archive_enabled(configuration()):
            result = RUN(["kubectl", "-n", NS, "exec", web, "-c", "web", "--",
                          "/usr/local/bin/web_server", "media", "probe"], sensitive=True)
            if result != "archive HEAD and Ogg range verified":
                raise RuntimeError("staging archive probe failed")
            print("B2 HEAD and Ogg range verified", file=sys.stderr)
        print("Current web and bot metrics verified", file=sys.stderr)

    def migrate(self, release, attempt):
        if migration_needed(ledger(), release["migrations"]):
            if configuration().get("SAKIOT_SKIP_DB_BACKUP") != "1":
                # Only the Job may migrate. The combined legacy script would
                # run SQLx a second time on the host.
                RUN(["runuser", "-u", "sakiot", "--", "env", "SAKIOT_ENV_FILE=/etc/sakiot/staging.env",
                     str(HERE.parents[1] / "backup/backup.sh"), "pre-migrate"], sensitive=True)
            self.task("migrate", release, attempt)
        if ledger() != release["migrations"]:
            raise RuntimeError("SQLx ledger verification failed")

    def rollout_primary(self, release, attempt, first, migrate=True):
        self.task("stage", release, attempt)
        if migrate:
            self.migrate(release, attempt)
        self.apply_component("frontend", release)
        self.apply_component("bot", release)
        if first:
            quiet()
            # SIGTERM closes admission then waits for in-flight joins and
            # recordings. Never force a timed-out process to exit.
            RUN(["systemctl", "disable", "--now", legacy_unit()])
            quiet()
            if not self.bot_ready(release):
                raise RuntimeError("replacement bot lost admission")
            admit(1, extra_web=True)
            self.standby = True
            self.apply_component("web", release)
            quiet()
            switch(ROUTE)
            preview.WebStack.check_route(self, release)
            RUN(["systemctl", "disable", "--now", WEB])
            self.standby = False
            self.rolling = True
        self.apply_component("web", release)
        self.verify_all(release)
        self.task("commit", release, attempt)

    def fallback(self):
        previous = read("legacy")
        if (not previous or not reversible(ledger(), previous["migrations"]) or previous["unit"] != legacy_unit()
                or previous["sha"] != (DEPLOY / "current.sha").read_text().strip()
                or previous["nginx"] != hashlib.sha256(LEGACY.read_bytes()).hexdigest()):
            raise RuntimeError("legacy release, schema or vhost changed, keep staging locked")
        quiet()
        if self.owned():
            if any(not preview.job_result(job) for job in json.loads(
                    self.kube("get", "jobs", "-o", "json"))["items"]):
                raise RuntimeError("wait for unfinished staging jobs")
            admit(len(self.pods("bot")) + 1)
        grpc = (DEPLOY / "current-bot.grpc").read_text().strip()
        if grpc != previous["grpc"] or not re.fullmatch(r"127\.0\.0\.1:[0-9]{1,5}", grpc):
            raise RuntimeError("invalid legacy bot address")
        RUN(["systemctl", "enable", "--now", previous["unit"]])
        revision = legacy_revision(previous["unit"])
        wait_for(lambda: query(f"""SELECT count(*)=1 FROM eligible_bot_instances e
              JOIN bot_instances b USING(instance_id) WHERE b.grpc_address='{grpc}'
              AND b.release_id='{revision}' AND b.accepting_work
              AND b.heartbeat_at>now()-interval '30 seconds' AND b.pod_name IS NULL""") == "t",
                 "legacy bot not admitted", 240)
        quiet()
        if self.owned():
            self.kube("delete", "deployment", "web", "--ignore-not-found",
                      "--cascade=foreground", "--timeout=150s")
        RUN(["systemctl", "enable", "--now", WEB])
        wait_for(lambda: legacy_web_ready(previous), "legacy staging web failed")
        quiet()
        switch(LEGACY)
        preview.WebStack.check_route(self, {"revisions": {"frontend": previous["frontend"]}})
        if self.owned():
            self.kube("delete", "deployment", "bot", "frontend", "--ignore-not-found",
                      "--cascade=foreground", "--timeout=180s")
            wait_for(lambda: not self.pods("bot") and not self.pods("web"), "staging drains still active")
        MARKER.unlink()
        print("Restored the verified staging systemd release")


def same_component(current, desired):
    # kubectl's last applied template excludes API defaults. A command, volume
    # or probe change also creates a new ReplicaSet and needs a spare slot.
    applied = current["metadata"].get("annotations", {}).get("kubectl.kubernetes.io/last-applied-configuration")
    if not applied or json.loads(applied)["spec"]["template"] != desired["spec"]["template"]:
        return False
    before = current["spec"]["template"]
    after = desired["spec"]["template"]
    return (before["metadata"].get("annotations", {}).get("sakiot.io/config")
            == after["metadata"]["annotations"]["sakiot.io/config"]
            and before["spec"]["containers"][0]["image"] == after["spec"]["containers"][0]["image"]
            and before["spec"]["containers"][0].get("env") == after["spec"]["containers"][0].get("env"))


def legacy_web_ready(legacy):
    try:
        raw = RUN(["curl", "-sS", "--max-time", "5", "http://127.0.0.1:8901/healthz"])
        data = json.loads(raw)
        return (data["release_id"] == legacy["web"] and data["database"] == "ready"
                and data["failed_workers"] == [])
    except (RuntimeError, KeyError, ValueError):
        return False


def legacy_revision(unit):
    return unit.split("@")[1].removesuffix(".service")


def legacy_process():
    # The running unit must own the media directory and use the small pool that
    # the connection budget counts on.
    account = pwd.getpwnam("sakiot-staging")
    uid, gid = account.pw_uid, account.pw_gid
    info = MEDIA.stat()
    if (not uid or not gid or MEDIA.resolve() != MEDIA or (info.st_uid, info.st_gid) != (uid, gid)
            or not (MEDIA / "voice_recordings").is_dir() or not any((MEDIA / "voice_recordings").iterdir())
            or shutil.disk_usage(MEDIA).free < 10 * 1024**3):
        raise RuntimeError("unexpected or empty staging media path, ownership or disk space")
    pid = RUN(["systemctl", "show", "-p", "MainPID", "--value", WEB])
    proc = Path("/proc") / pid
    if not pid.isdecimal() or pid == "0" or proc.stat().st_uid != uid or (proc / "cwd").resolve() != MEDIA:
        raise RuntimeError("staging web process unavailable")
    web_settings(dict(line.split("=", 1) for line in (proc / "environ").read_text().split("\0") if "=" in line))


def initial_state(release):
    quiet()
    if (not SITE.is_symlink() or SITE.readlink() != LEGACY
            or (DEPLOY / "current.sha").read_text().strip() != release["sha"]
            or ledger() != release["migrations"]):
        raise RuntimeError("match the verified systemd release and ledger first")
    unit = legacy_unit()
    grpc = (DEPLOY / "current-bot.grpc").read_text().strip()
    if not re.fullmatch(r"127\.0\.0\.1:[0-9]{1,5}", grpc):
        raise RuntimeError("invalid legacy bot address")
    if units("sakiot-staging-fbi-agent@*.service") != [unit] or units(WEB) != [WEB]:
        raise RuntimeError("expected one systemd staging bot and web")
    if query(f"""SELECT count(*)=1 AND bool_and(b.pod_name IS NULL AND b.accepting_work
             AND b.grpc_address='{grpc}' AND b.release_id='{legacy_revision(unit)}'
             AND b.heartbeat_at>now()-interval '30 seconds') FROM eligible_bot_instances e
             JOIN bot_instances b USING(instance_id)""") != "t":
        raise RuntimeError("expected one healthy staging incumbent")
    legacy_process()
    frontend = json.loads(RUN(["curl", "-fsS", "--max-time", "8", "--resolve", HOST + ":443:127.0.0.1",
                               "https://" + HOST + "/version.json"]))["commitSha"]
    if not re.fullmatch("[0-9a-f]{40}", frontend):
        raise RuntimeError("legacy frontend revision unavailable")
    web = json.loads(RUN(["curl", "-sS", "--max-time", "5", "http://127.0.0.1:8901/healthz"]))["release_id"]
    info = dict(unit=unit, grpc=grpc, web=web, frontend=frontend, sha=release["sha"], migrations=release["migrations"],
                nginx=hashlib.sha256(LEGACY.read_bytes()).hexdigest())
    if not legacy_web_ready(info):
        raise RuntimeError("unhealthy legacy web")
    return info


def seed_assets(bundles=BUNDLES, host=HOST):
    # The existing immutable asset directory is readable by the bundle UID.
    # Publish and retire it like a normal bundle, retaining it for 30 days.
    RUN(["setpriv", "--reuid=10001", "--regid=10001", "--clear-groups", "--no-new-privs",
         "python3", "-IB", "-c", """
from pathlib import Path
import sys
sys.path.insert(0, sys.argv[1])
from assets import publish
root = Path(sys.argv[2])
publish(root, sys.argv[3], Path(sys.argv[4]), retention=30*86400)
publish(root, sys.argv[3], retention=30*86400)
""", str(preview.HERE), str(bundles), "legacy-" + secrets.token_hex(12), "/var/www/" + host + "/assets"])


def promote(pending):
    # Immutable record first, atomic pointer last. A retry after either
    # write can finish without losing its predecessor.
    key = digest(pending)
    preview.save(STATE / key, pending)
    preview.save(STATE / "verified", key)
    (STATE / "pending").unlink()
    return key


def receipt(key):
    if not key or not re.fullmatch("[0-9a-f]{64}", key):
        raise RuntimeError("no verified staging release")
    item = read(key)
    if not item or digest(item) != key:
        raise RuntimeError("invalid staging record")
    manifest.validate(item["release"], historical=True)
    return item


def render_record(release, configs, prior, deployments):
    return dict(release=release, config=configs, previous=prior, deployments=deployments)


def live(item):
    # Records made before deployments were saved have none.
    return dict(item["release"], config=item["config"], deployments=item.get("deployments", {}))


def restorable(item, current):
    # Without saved deployments only the renderer that made the record can
    # reproduce it.
    if not item.get("deployments"):
        manifest.validate(item["release"])
    if not reversible(current, item["release"]["migrations"]):
        raise RuntimeError("rollback crosses a migration not reviewed as additive, fix forward")
    return item


def operate(stack, action, release=None):
    first = action == "cutover"
    if first == MARKER.exists():
        raise RuntimeError("wrong staging migration owner")
    if action == "fallback":
        stack.fallback()
        return
    pending = read("pending")
    key = read("verified")
    if first:
        info = initial_state(release)
        admit(2)
        if stack.owned() and (any(stack.pods(name) for name in ("bot", "web", "frontend"))
                or any(not preview.job_result(job)
                       for job in json.loads(stack.kube("get", "jobs", "-o", "json"))["items"])):
            raise RuntimeError("staging workloads already running")
        seed_assets()
        preview.save(STATE / "legacy", info)
        MARKER.touch(exist_ok=False)
        pending, key = None, None
        for name in ("verified", "pending"):
            (STATE / name).unlink(missing_ok=True)
    elif SITE.readlink() != ROUTE or units(WEB) or units("sakiot-staging-fbi-agent@*.service"):
        raise RuntimeError("incomplete handoff, use fallback")
    if action == "verify":
        if pending:
            raise RuntimeError("unfinished staging deployment")
        item = receipt(key)
        if release and item["release"]["sha"] != release:
            raise RuntimeError("different release installed")
        stack.verify_all(live(item))
        return item

    if not first and not key:
        raise RuntimeError("initial handoff incomplete, use fallback")
    if action == "rollback":
        # Abandon a failed pending release by restoring the verified one.
        target = restorable(receipt(key if pending and digest(pending) != key else receipt(key)["previous"]), ledger())
        release = target["release"]
    elif pending and pending["release"] != release:
        # A new CI candidate may repair a deployment whose migration already
        # landed. Only accept the identical new ledger in that case.
        current = ledger()
        if (current == receipt(key)["release"]["migrations"] or current != release["migrations"]
                or current != pending["release"]["migrations"]):
            raise RuntimeError("retry pending deployment or explicitly roll back")
        pending = None
    if not first and not stack.owned():
        raise RuntimeError("missing staging namespace")
    if not first:
        admit(max(1, len(stack.pods("bot"))))
        if any(not preview.job_result(job) for job in json.loads(stack.kube("get", "jobs", "-o", "json"))["items"]):
            raise RuntimeError("wait for the interrupted job before retrying")
    stack.bootstrap()
    if action == "rollback":
        configs = target["config"]
        for ref in configs.values():
            stack.kube("get", "secret", ref, "-o", "name")
    else:
        configs = stack.configs(load_settings(stack, lambda: split_settings(configuration())))
        warn_next_release()
    if pending and action != "rollback" and pending["config"] != configs:
        raise RuntimeError("pending configuration changed")
    deployments = target.get("deployments") if action == "rollback" else None
    if not deployments:
        rendered = dict(release, config=configs)
        deployments = {name: stack.deployment(name, rendered) for name in APPS}
    item = render_record(release, configs, key, deployments)
    if key and receipt(key)["release"] == release and receipt(key)["config"] == configs:
        item = receipt(key)
    preview.save(STATE / "pending", item)
    stack.rollout_primary(live(item), secrets.token_hex(8), first, migrate=action != "rollback")
    promote(item)
    return item


def main():
    if os.geteuid() or len(sys.argv) != 2 or sys.argv[1] not in ("cutover", "deploy", "verify", "rollback", "fallback"):
        raise ValueError("invalid staging action")
    os.chdir("/")
    os.umask(0o077)
    action = sys.argv[1]
    data = sys.stdin.buffer.read(131073)
    if len(data) > 131072:
        raise ValueError("manifest too large")
    release = None
    if action in ("cutover", "deploy"):
        release = manifest.validate(json.loads(data))
    elif action == "verify":
        release = data.decode().strip()
        if release and not re.fullmatch("[0-9a-f]{40}", release):
            raise ValueError("invalid verification target")
    elif data:
        raise ValueError("unexpected input")
    stack = Staging()
    account = pwd.getpwnam("sakiot-staging")
    stack.uid, stack.gid = account.pw_uid, account.pw_gid
    stack.config_revision = ""
    if (not stack.uid or not stack.gid or MEDIA.resolve() != MEDIA or not any((MEDIA / "voice_recordings").iterdir())
            or (MEDIA.stat().st_uid, MEDIA.stat().st_gid) != (stack.uid, stack.gid)
            or BUNDLES.resolve() != BUNDLES or BUNDLES.stat().st_uid != 10001):
        raise RuntimeError("unsafe staging storage")
    with (DEPLOY / "deploy.lock").open() as engine, (preview.STATE / "lock").open("a") as shared:
        fcntl.flock(engine, fcntl.LOCK_EX)
        fcntl.flock(shared, fcntl.LOCK_EX)
        if action != "fallback":
            if action != "rollback" and shutil.disk_usage(MEDIA).free < 10 * 1024**3:
                raise RuntimeError("insufficient staging disk space")
            stack.collector = collector(action)
        if action in ("fallback", "cutover") and preview.admission.ACTIVE.exists():
            raise RuntimeError("production depends on verified k3s staging")
        item = operate(stack, action, release)
        if action == "verify":
            stack.evidence(item["release"])
        if item:
            print(json.dumps(item, sort_keys=True))


if __name__ == "__main__":
    main()
