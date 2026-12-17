#!/usr/bin/python3 -I
"""Staging rehearsal only. No migrations, bot, preview application secrets or database lifecycle."""
import base64
import fcntl
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import pwd
import secrets
import shutil
import sys
from urllib.parse import urlsplit

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "preview"))
import preview
import resources as r

NS = "staging-shadow"
HOST = "staging-k3s.patrykstyla.com"
MEDIA = Path("/var/lib/sakiot-staging/data")
DEPLOY = MEDIA.parent / "deploy"
STATE = Path("/var/lib/sakiot-staging-shadow")
PV = "sakiot-staging-media"
LABEL = "sakiot.io/staging-shadow"
REGISTRY = "ghcr.io/obliwetator/sakiot-monorepo/sakiot-"
ARCHIVE = tuple("SAKIOT_MEDIA_S3_" + key for key in
                ("ENDPOINT", "REGION", "BUCKET", "ACCESS_KEY_ID", "SECRET_ACCESS_KEY"))
OPTIONAL = ("SAKIOT_MEDIA_LOCAL_RETENTION_DAYS", "SAKIOT_MEDIA_LOCAL_CACHE_MAX_BYTES",
            "SAKIOT_MEDIA_LOCAL_PRUNE_ENABLED", "SAKIOT_RECORDING_PERMANENT_DELETE_ENABLED",
            "SAKIOT_SERVER_TIMING_HEADER")


def archive_enabled(env):
    return env["SAKIOT_MEDIA_ARCHIVE_ENABLED"].strip().lower() in ("1", "true", "yes", "on")


def settings(env, gateway):
    """Copy only staging web settings. Never source an env file as root."""
    url = urlsplit(env["DATABASE_URL"])
    if (url.scheme not in ("postgres", "postgresql") or url.username != "sakiot_staging"
            or not url.password or url.hostname not in ("localhost", "127.0.0.1", "::1")
            or url.port not in (None, 5432) or url.path != "/sakiot_staging" or url.query or url.fragment
            or env.get("SAKIOT_DATA_DIR") != str(MEDIA) or env.get("PORT") != "8901"):
        raise RuntimeError("unexpected primary staging configuration")
    if env.get("DB_MAX_CONNECTIONS") != "8":
        raise RuntimeError("systemd staging must be running with DB_MAX_CONNECTIONS=8")
    required = ["DEV_ACCOUNT_ID", "DEV_LOGIN_SECRET", "JWT_ACCESS_SECRET", "JWT_REFRESH_SECRET",
                "SAKIOT_MEDIA_ARCHIVE_ENABLED"]
    if archive_enabled(env):
        required.extend(ARCHIVE)
    if not all(env.get(k) for k in required):
        raise RuntimeError("missing staging web settings")
    values = {key: env[key] for key in [*required, *OPTIONAL] if key in env}
    values["DATABASE_URL"] = f"postgres://sakiot_staging:{url.password}@{gateway}/sakiot_staging"
    return values


def primary():
    account = pwd.getpwnam("sakiot-staging")
    uid, gid = account.pw_uid, account.pw_gid
    info = MEDIA.stat()
    if (not uid or not gid or MEDIA.resolve() != MEDIA or (info.st_uid, info.st_gid) != (uid, gid)
            or not (MEDIA / "voice_recordings").is_dir() or not any((MEDIA / "voice_recordings").iterdir())
            or shutil.disk_usage(MEDIA).free < 10 * 1024**3):
        raise RuntimeError("unexpected or empty staging media path, ownership or disk space")
    pid = preview.run(["systemctl", "show", "-p", "MainPID", "--value", "sakiot-staging-web"])
    proc = Path("/proc") / pid
    if not pid.isdecimal() or pid == "0" or proc.stat().st_uid != uid or (proc / "cwd").resolve() != MEDIA:
        raise RuntimeError("staging web process unavailable")
    env = dict(line.split("=", 1) for line in (proc / "environ").read_text().split("\0") if "=" in line)
    return uid, gid, settings(env, preview.GATEWAY)


def check_ledger(release):
    # Execute as the staging role with read-only transactions, including on retries.
    ledger = preview.run(["runuser", "-u", "postgres", "--", "psql", "-XqAt",
                          "-v", "ON_ERROR_STOP=1", "-d", "sakiot_staging"], """
        BEGIN READ ONLY;
        SET LOCAL ROLE sakiot_staging;
        SET LOCAL statement_timeout='5s';
        SELECT version, encode(checksum,'hex'), success FROM public._sqlx_migrations ORDER BY version;
        COMMIT;
    """)
    expected = sorted(f"{int(v)}|{checksum}|t" for v, checksum in release["migrations"].items())
    if sorted(ledger.splitlines()) != expected:
        raise RuntimeError("schema differs from verified candidate, only systemd may migrate staging")


def capacity():
    # 29 production + 21 primary staging + 12 shadow (8 + listener + 3 child).
    # The preview helper already reserves 62. Reserve its full slot here too.
    floor = int((preview.CONFIG / "other-pools").read_text())
    if floor < 62 or int((preview.CONFIG / "slots").read_text()) != 1:
        raise RuntimeError("recalculate combined budgets before changing preview settings")
    bots = preview.run(["systemctl", "list-units", "--no-legend", "--plain", "--state=active,activating,deactivating",
                        "sakiot-fbi-agent@*.service", "sakiot-staging-fbi-agent@*.service"])
    units = bots.splitlines()
    if len(units) != 2 or not all(any(line.startswith(prefix) for line in units) for prefix in
                                  ("sakiot-fbi-agent@", "sakiot-staging-fbi-agent@")):
        raise RuntimeError("wait for exactly one systemd bot per environment")
    ok = preview.sql(f"""SELECT current_setting('max_connections')::int
        - current_setting('superuser_reserved_connections')::int
        - coalesce(current_setting('reserved_connections',true)::int,0) - 20
        >= greatest({floor + 12}, count(*) + 12)
        AND (SELECT rolconnlimit = -1 OR rolconnlimit >= 33 FROM pg_roles WHERE rolname='sakiot_staging')
        AND (SELECT datconnlimit = -1 OR datconnlimit >= 33 FROM pg_database WHERE datname='sakiot_staging')
        FROM pg_stat_activity WHERE backend_type='client backend'""")
    if ok != "t":
        raise RuntimeError("insufficient staging connection budget")


def collector_address():
    info = preview.run(["docker", "inspect", "-f",
                        '{{json (index .NetworkSettings.Ports "4317/tcp")}}'
                        '{{range .NetworkSettings.Networks}} {{.IPAddress}}{{end}}', "otel-collector"])
    bindings, value = info.split()
    if {"HostIp": preview.GATEWAY, "HostPort": "4317"} not in (json.loads(bindings) or []):
        raise RuntimeError("publish OTLP gRPC on the private Docker gateway before deploying the shadow")
    if ipaddress.ip_address(value) not in ipaddress.ip_network("172.18.0.0/16"):
        raise RuntimeError("unexpected collector network")
    return value


def verify_metrics(release, pod):
    # service.port 8902 keeps rehearsal gauges out of primary dashboards.
    # Include the pod identity so an earlier run at the same revision cannot pass.
    selector = ('web_server_build_info{job="otel-collector",exported_job="web_server",'
                'deployment_environment="staging",service_port="8902",release_id="'
                + release["revisions"]["web"] + '"}')
    data = json.loads(preview.run(["curl", "-fsSG", "--max-time", "8", "--noproxy", "*",
                                   "http://127.0.0.1:9090/api/v1/query", "--data-urlencode",
                                   "query=" + selector]))
    if not any(row["metric"].get("service_instance_id", "").startswith(pod + ":")
               and float(row["value"][1]) == 1 for row in data["data"]["result"]):
        raise RuntimeError("no build metric for this pod yet, check collector routing and retry after two minutes")
    print("Prometheus sees the active shadow web release")


def verify_archive(values, pod):
    if not archive_enabled(values):
        print("Archive disabled, skipping remote read")
        return
    # Keep SDK diagnostics, object keys and pod environment out of CI logs.
    result = preview.run(["kubectl", "-n", NS, "exec", pod, "-c", "web", "--",
                          "/usr/local/bin/web_server", "media", "probe"], sensitive=True)
    if result != "archive HEAD and Ogg range verified":
        raise RuntimeError("unexpected archive probe result")
    print("Shadow verified B2 metadata and the four-byte Ogg header")


def volume(node):
    return dict(apiVersion="v1", kind="PersistentVolume", metadata=dict(name=PV, labels={LABEL: "yes"}),
                spec=dict(capacity=dict(storage="4Gi"), accessModes=["ReadWriteOnce"],
                          storageClassName="", persistentVolumeReclaimPolicy="Retain",
                          claimRef=dict(namespace=NS, name="media"), local=dict(path=str(MEDIA)),
                          nodeAffinity=dict(required=dict(nodeSelectorTerms=[dict(matchExpressions=[
                              dict(key="kubernetes.io/hostname", operator="In", values=[node])])]))))


class Shadow(preview.WebStack):
    ns = NS
    host = HOST
    surge = False

    def image(self, release, name):
        if name not in ("frontend", "web"):
            raise ValueError("unexpected shadow image")
        return REGISTRY + name + "@" + release["images"][name]

    def job(self, action, release, attempt):
        if action not in ("stage", "commit"):
            raise ValueError("only asset Jobs are allowed")
        obj = r.job(action, release, attempt)
        spec = obj["spec"]["template"]["spec"]
        spec.pop("priorityClassName")
        spec["containers"][0]["command"].append("30")
        if action == "stage":
            spec["initContainers"][0]["image"] = self.image(release, "frontend")
        return obj

    def deployment(self, name, release):
        obj = r.deployment(name, release, "unused")
        spec = obj["spec"]["template"]["spec"]
        spec.pop("priorityClassName")
        c = spec["containers"][0]
        c["image"] = self.image(release, name)
        if name == "web":
            # A local PV with fsGroup can trigger recursive permission changes.
            spec["securityContext"].pop("fsGroup")
            spec["securityContext"].update(runAsUser=self.uid, runAsGroup=self.gid)
            c["resources"] = dict(requests=dict(cpu="150m", memory="384Mi"),
                                  limits=dict(cpu="1", memory="1024Mi"))
            c["ports"][0]["containerPort"] = 8902
            for probe in ("readinessProbe", "livenessProbe"):
                c[probe]["httpGet"]["port"] = 8902
            c["workingDir"] = str(MEDIA)
            c["command"] = ["sh", "-ec", "umask 0007; exec /usr/local/bin/web_server"]
            c["volumeMounts"] = [v for v in c["volumeMounts"] if v["name"] != "media"]
            r.mount(c, "media", str(MEDIA))
            origin = "https://" + HOST
            env = dict(HOST="0.0.0.0", PORT="8902", DB_MAX_CONNECTIONS="8",
                       RELEASE_ID=release["revisions"]["web"], SAKIOT_DATA_DIR=str(MEDIA),
                       SAKIOT_LOADTEST_ENABLED="false", DISCORD_CLIENT_ID="0", DISCORD_CLIENT_SECRET="unused",
                       CORS_ALLOWED_ORIGIN=origin, OAUTH_ALLOWED_OPENER_ORIGINS=origin,
                       DISCORD_REDIRECT_URI=origin + "/api/discord_login",
                       OTEL_RESOURCE_ATTRIBUTES="deployment.environment=staging",
                       OTEL_EXPORTER_OTLP_ENDPOINT=f"http://{preview.GATEWAY}:4317")
            c["env"] = [dict(name=k, value=v) for k, v in env.items()]
            c["envFrom"] = [dict(secretRef=dict(name="web"))]
            obj["spec"]["template"]["metadata"]["annotations"] = {"sakiot.io/config": self.config_revision}
        return obj

    def owned(self):
        ns = self.kube("get", "namespace", NS, "-o", "json", "--ignore-not-found")
        if not ns:
            return False
        meta = json.loads(ns)["metadata"]
        if meta.get("labels", {}).get(LABEL) != "yes" or meta.get("deletionTimestamp"):
            raise RuntimeError("refusing unmanaged or terminating namespace")
        return True

    def storage(self):
        nodes = json.loads(self.kube("get", "nodes", "-o", "json"))["items"]
        if len(nodes) != 1:
            raise RuntimeError("expected the single staging node")
        desired = volume(nodes[0]["metadata"]["labels"]["kubernetes.io/hostname"])
        existing = self.kube("get", "pv", PV, "-o", "json", "--ignore-not-found")
        if not existing:
            self.kube("create", obj=desired)
        else:
            pv = json.loads(existing)
            spec = pv["spec"]
            if (pv["metadata"].get("labels", {}).get(LABEL) != "yes"
                    or spec.get("storageClassName", "") != ""
                    or any(spec[k] != desired["spec"][k] for k in
                           ("local", "nodeAffinity", "persistentVolumeReclaimPolicy"))
                    or any(spec["claimRef"][k] != v for k, v in desired["spec"]["claimRef"].items())):
                raise RuntimeError("unexpected staging media PV")
        self.kube("apply", "-k", str(HERE / "base"))
        self.kube("wait", "pvc/media", "--for=jsonpath={.status.phase}=Bound", "--timeout=60s")
        claim = json.loads(self.kube("get", "pvc", "media", "-o", "json"))
        if claim["spec"]["volumeName"] != PV:
            raise RuntimeError("unexpected media binding")

    def collector_policy(self):
        # Docker DNAT rewrites the private published address to the collector.
        # Allow exactly those two destinations regardless of policy hook order.
        peers = [{"ipBlock": {"cidr": ip + "/32"}} for ip in (preview.GATEWAY, self.collector)]
        return dict(apiVersion="networking.k8s.io/v1", kind="NetworkPolicy",
                  metadata=dict(name="collector"), spec=dict(podSelector=dict(matchLabels=dict(app="web")),
                  policyTypes=["Egress"], egress=[{"to": peers, "ports": [{"protocol": "TCP", "port": 4317}]}]))

    def bootstrap(self, values):
        if not self.owned():
            self.kube("create", obj=dict(apiVersion="v1", kind="Namespace", metadata=dict(
                name=NS, labels={LABEL: "yes", "pod-security.kubernetes.io/enforce": "restricted"})))
        self.storage()
        self.kube("apply", obj=self.collector_policy())
        self.kube("apply", obj=dict(apiVersion="v1", kind="ConfigMap", metadata=dict(name="publisher"),
                                    data={"assets.py": (preview.HERE / "assets.py").read_text()}))
        self.config_revision = hashlib.sha256(json.dumps(values, sort_keys=True).encode()).hexdigest()
        auth = json.loads((preview.CONFIG / "docker.json").read_text())["auths"]["ghcr.io"]["auth"]
        for name, data in {"web": values, "ghcr": {
                ".dockerconfigjson": json.dumps({"auths": {"ghcr.io": {"auth": auth}}})}}.items():
            self.kube("apply", "--server-side", obj=dict(
                apiVersion="v1", kind="Secret", metadata=dict(name=name),
                type="kubernetes.io/dockerconfigjson" if name == "ghcr" else "Opaque",
                data={k: base64.b64encode(v.encode()).decode() for k, v in data.items()}))

    def park(self):
        if self.owned():
            self.kube("delete", "deployment", "web", "frontend", "--ignore-not-found",
                      "--cascade=foreground", "--timeout=180s")
            self.kube("delete", "secret", "web", "ghcr", "--ignore-not-found")
        (STATE / "active").unlink(missing_ok=True)
        print("Shadow parked. Staging media, database and retained assets are unchanged.")

    def check_route(self, release):
        super().check_route(release)
        address = self.kube("get", "service", "web", "-o", "jsonpath={.spec.clusterIP}")
        if not self.http(address, r.PORTS["web"], "api/loadtest/live").endswith("\n404"):
            raise RuntimeError("shadow must not run the synthetic recorder")
        # Keep log contents on the host. Startup messages can rotate away.
        if not self.kube("logs", "deployment/web", "--tail=10"):
            raise RuntimeError("no logs from the shadow web pod")

    def operate(self, action, release=None):
        if action == "park":
            self.park()
            return
        if action == "check":
            if not (STATE / "active").exists():
                raise RuntimeError("shadow is parked")
            release = json.loads((STATE / "active").read_text())
            if not (STATE / "verified").exists() or json.loads((STATE / "verified").read_text()) != release:
                raise RuntimeError("incomplete deployment, repeat deploy or park")
        r.validate(release)
        if (DEPLOY / "current.sha").read_text().strip() != release["sha"]:
            raise RuntimeError("candidate must match the installed staging commit")
        self.uid, self.gid, values = primary()
        self.collector = collector_address()
        check_ledger(release)
        if action == "check":
            if not self.owned():
                raise RuntimeError("shadow missing")
            for name in r.PORTS:
                self.verify(name, release)
            self.check_route(release)
            pod = self.kube("get", "pod", "-l", "app=web", "-o", "jsonpath={.items[0].metadata.name}")
            verify_metrics(release, pod)
            verify_archive(values, pod)
            return
        if action != "deploy":
            raise ValueError("unknown shadow operation")
        capacity()
        if self.owned():
            jobs = json.loads(self.kube("get", "jobs", "-o", "json"))["items"]
            if any(not preview.job_result(job) for job in jobs):
                raise RuntimeError("wait for unfinished asset Jobs before retrying")
        # Mark before mutation so a disconnect still makes the next systemd deploy park us.
        preview.save(STATE / "active", release)
        try:
            self.bootstrap(values)
            self.rollout(release, secrets.token_hex(8))
            check_ledger(release)
        except Exception:
            self.park()
            raise
        preview.save(STATE / "verified", release)


def main():
    if os.geteuid() or len(sys.argv) != 2 or sys.argv[1] not in ("deploy", "check", "park", "before-primary"):
        raise ValueError("expected deploy, check or park as root")
    os.chdir("/")
    os.umask(0o077)
    action = sys.argv[1]
    if action == "before-primary":
        if not (STATE / "active").exists():
            return
        action = "park"
    release = None
    if action == "deploy":
        data = sys.stdin.buffer.read(131073)
        if len(data) > 131072:
            raise ValueError("oversize manifest")
        release = json.loads(data)
    with (DEPLOY / "deploy.lock").open() as engine, (preview.STATE / "lock").open("a") as shared:
        fcntl.flock(engine, fcntl.LOCK_EX)
        fcntl.flock(shared, fcntl.LOCK_EX)
        Shadow().operate(action, release)
        print("Shadow operation succeeded:", action)


if __name__ == "__main__":
    main()
