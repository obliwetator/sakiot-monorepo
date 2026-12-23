#!/usr/bin/python3 -I
"""Root-owned entry point. No branch scripts, arbitrary image names or manifests."""
import base64
import fcntl
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import resources as r
import admission

STATE = Path("/var/lib/sakiot-k3s-previews")
CONFIG = Path("/etc/sakiot/k3s-preview")
GATEWAY = "172.18.0.1"
LABEL = "sakiot.io/preview"
PREFIX = "preview-"


def run(args, data=None, sensitive=False):
    result = subprocess.run(args, input=data, text=True, capture_output=True, timeout=420, check=False)
    if result.returncode:
        if not sensitive:
            print(result.stderr[:1600], file=sys.stderr)
        raise RuntimeError(f"{args[0]} failed")
    return result.stdout.strip()


def save(path, value):
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(value))
    tmp.replace(path)


def sql(query):
    return run(["runuser", "-u", "postgres", "--", "psql", "-XqAt", "-v", "ON_ERROR_STOP=1",
                "-d", "postgres"], query, sensitive=True)


def job_result(job):
    return next((c["type"] for c in job.get("status", {}).get("conditions", [])
                 if c["status"] == "True" and c["type"] in ("Complete", "Failed")), None)


def database(name, password):
    # Only use the maintenance DB as postgres. Branch migrations and seeding
    # execute as this unprivileged login in the Job, never through this client.
    if sql(f"SELECT 1 FROM pg_roles WHERE rolname='{name}'") != "1":
        sql(f"SET password_encryption='scram-sha-256'; CREATE ROLE {name} LOGIN "
            f"CONNECTION LIMIT 24 PASSWORD '{password}'")
    if sql(f"SELECT 1 FROM pg_database WHERE datname='{name}'") != "1":
        sql(f"CREATE DATABASE {name} OWNER {name}")
    if sql(f"SELECT pg_get_userbyid(datdba) FROM pg_database WHERE datname='{name}'") != name:
        raise RuntimeError("unexpected database owner")
    sql(f"REVOKE CONNECT ON DATABASE {name} FROM PUBLIC")


def preflight(count):
    limit = int((CONFIG / "slots").read_text())
    if not 1 <= count <= limit <= 3:
        raise RuntimeError("preview slot budget exceeded")
    if shutil.disk_usage("/var/lib/rancher/k3s").free < 10 * 1024**3:
        raise RuntimeError("less than 10 GiB free")
    # Reserve 10 maintenance and 10 spare slots, plus the existing services.
    # Sum actual non-preview connections if they exceed the configured floor.
    floor = int((CONFIG / "other-pools").read_text())
    if floor < 50:
        raise RuntimeError("invalid systemd connection allowance")
    available = int(sql(f"""SELECT current_setting('max_connections')::int
        - current_setting('superuser_reserved_connections')::int
        - coalesce(current_setting('reserved_connections',true)::int,0) - 20
        - greatest({floor}, count(*) FILTER (WHERE usename !~ '^sakiot_kp_'))
        FROM pg_stat_activity WHERE backend_type='client backend'"""))
    if available < 12 * count:
        raise RuntimeError("insufficient database headroom")
    # The slot can run but an overlapping web process might not fit.
    return 12 * (count + 1) <= min(available, 36)


class WebStack:
    """Common deployment and verification. Lifecycle and data stay environment-specific."""
    ns: str
    host: str
    surge: bool
    dev_status: tuple[str, ...] = ("403",)

    def deployment(self, name, release):
        raise NotImplementedError

    def image(self, release, name):
        return r.image(release, name)

    def job(self, action, release, attempt):
        return r.job(action, release, attempt)

    def kube(self, *args, scoped=False, obj=None):
        cmd = ["kubectl", "-n", self.ns]
        if scoped:
            cmd.append(f"--as=system:serviceaccount:{self.ns}:deployer")
        data = None
        if obj:
            args = (*args, "-f", "-")
            data = json.dumps(obj)
        return run([*cmd, *args], data, sensitive=bool(obj and obj["kind"] == "Secret"))

    def app(self, *args, **kwargs):
        return self.kube(*args, scoped=True, **kwargs)

    def task(self, action, release, attempt):
        obj = self.job(action, release, attempt)
        name = obj["metadata"]["name"]
        args = ("get", "job", name, "-o", "json")
        if not self.app(*args, "--ignore-not-found"):
            self.app("create", obj=obj)
        deadline = time.monotonic() + 330
        while time.monotonic() < deadline:
            result = job_result(json.loads(self.app(*args)))
            if result == "Complete":
                return
            if result == "Failed":
                raise RuntimeError(f"{name} failed, inspect the Job")
            time.sleep(3)
        raise RuntimeError(f"timeout waiting for {name}, retry the same release")

    def http(self, address, port, path):
        # Only connect to a Service allocated by the cluster. Never follow
        # redirects or pass a credential to an untrusted HTTP endpoint.
        return run(["curl", "--silent", "--show-error", "--max-time", "6",
                    "--max-filesize", "1048576", "--noproxy", "*", "-w", "\\n%{http_code}",
                    f"http://{address}:{port}/{path}"])

    def verify(self, name, release):
        dep = json.loads(self.app("get", "deployment", name, "-o", "json"))
        status = dep["status"]
        if (dep["metadata"]["generation"] != status["observedGeneration"]
                or status.get("updatedReplicas") != 1 or status.get("availableReplicas") != 1
                or dep["spec"]["template"]["spec"]["containers"][0]["image"] != self.image(release, name)):
            raise RuntimeError("unexpected deployment revision")
        pods = json.loads(self.app("get", "pods", "-l", "app=" + name, "-o", "json"))["items"]
        ready = [p for p in pods if not p["metadata"].get("deletionTimestamp")]
        if len(ready) != 1:
            raise RuntimeError("expected one non-terminating pod")
        container = ready[0]["status"]["containerStatuses"][0]
        if (not container["ready"] or container["imageID"].split("@")[-1] != release["images"][name]
                or ready[0]["spec"]["containers"][0]["image"] != self.image(release, name)):
            raise RuntimeError("unexpected live pod")
        address = self.kube("get", "service", name, "-o", "jsonpath={.spec.clusterIP}")
        for _ in range(12):
            try:
                raw = self.http(address, r.PORTS[name], "healthz" if name == "web" else "version.json")
                body, code = raw.rsplit("\n", 1)
                value = json.loads(body)
                if name == "frontend":
                    if code == "200" and value["commitSha"] == release["revisions"]["frontend"]:
                        return
                elif (value["release_id"] == release["revisions"]["web"] and value["database"] == "ready"
                      and value["failed_workers"] == [] and (
                          (code == "200" and value["status"] == "ok")
                          or (code == "503" and value["status"] == "unavailable"
                              and isinstance(value["queues"], dict)))):
                    return
            except (RuntimeError, ValueError, KeyError, TypeError):
                pass
            time.sleep(2)
        raise RuntimeError(f"{name} revision or health check failed")

    def rollout(self, release, attempt):
        self.task("stage", release, attempt)
        for name in ("web", "frontend"):
            obj = self.deployment(name, release)
            if name == "web" and not self.surge:
                obj["spec"]["strategy"] = {"type": "Recreate", "rollingUpdate": None}
            self.app("apply", obj=obj)
            self.app("rollout", "status", f"deployment/{name}", "--timeout=310s")
            self.verify(name, release)
        self.check_route(release)
        self.task("commit", release, attempt)

    def check_route(self, release):
        # Require the correct virtual host, certificate and both upstreams.
        curl = ["curl", "-sS", "--max-time", "8", "--max-filesize", "1048576",
                "--noproxy", "*", "--resolve", self.host + ":443:127.0.0.1"]
        for _ in range(12):
            try:
                version = run([*curl, "-f", f"https://{self.host}/version.json"])
                status = run([*curl, "-o", "/dev/null", "-w", "%{http_code}",
                              f"https://{self.host}/api/dev_login"])
                if status in self.dev_status and json.loads(version)["commitSha"] == release["revisions"]["frontend"]:
                    return
            except (RuntimeError, KeyError, ValueError, TypeError):
                pass
            time.sleep(3)
        raise RuntimeError("HTTPS route failed")


class Slot(WebStack):
    def __init__(self, slot, owner):
        if not re.fullmatch("[a-z0-9](?:[a-z0-9-]{0,30}[a-z0-9])?", slot):
            raise ValueError("invalid slot")
        if not re.fullmatch("[a-f0-9]{64}", owner):
            raise ValueError("invalid branch fingerprint")
        self.slot = slot
        self.owner = owner
        self.ns = PREFIX + slot
        self.path = STATE / self.ns
        self.db = "sakiot_kp_" + slot.replace("-", "_")
        self.host = slot + ".preview.patrykstyla.com"

    def deployment(self, name, release):
        return r.deployment(name, release, self.slot)

    def bootstrap(self, state, exists):
        if not exists:
            self.kube("create", obj=dict(apiVersion="v1", kind="Namespace",
                      metadata=dict(name=self.ns, labels={LABEL: self.owner[:32],
                                    "pod-security.kubernetes.io/enforce": "restricted"})))
        self.kube("apply", "-k", str(HERE / "base"))
        database(self.db, state["password"])
        auth = json.loads((CONFIG / "docker.json").read_text())["auths"]["ghcr.io"]["auth"]
        if not auth:
            raise RuntimeError("missing GHCR pull credentials")
        for name, values in {
            "ghcr": {".dockerconfigjson": json.dumps({"auths": {"ghcr.io": {"auth": auth}}})},
            "database": dict(PGUSER=self.db, PGHOST=GATEWAY, PGDATABASE=self.db,
                             PGPASSWORD=state["password"], PGOPTIONS="-c lock_timeout=5s",
                             DATABASE_URL=f"postgres://{self.db}:{state['password']}@{GATEWAY}/{self.db}?options=-c%20lock_timeout%3D5s"),
            "web": state["web"],
        }.items():
            self.kube("apply", "--server-side", obj=dict(
                apiVersion="v1", kind="Secret", metadata=dict(name=name),
                type="kubernetes.io/dockerconfigjson" if name == "ghcr" else "Opaque",
                data={k: base64.b64encode(v.encode()).decode() for k, v in values.items()}))
        seed = HERE / "seed.sql"
        if not seed.exists():
            seed = HERE.parents[2] / "scripts/dev-seed.sql"
        for name, files in {
            "fixtures": {"verify.sql": r.check_sql(state["pending"]),
                         "seed.sql": seed.read_text()},
            "publisher": {"assets.py": (HERE / "assets.py").read_text()},
        }.items():
            self.kube("apply", obj=dict(apiVersion="v1", kind="ConfigMap",
                                        metadata=dict(name=name), data=files))

    def remove(self, exists):
        if exists:
            jobs = json.loads(self.kube("get", "jobs", "-o", "json"))["items"]
            if any(not job_result(job) for job in jobs):
                raise RuntimeError("wait for running Jobs before removing this slot")
            self.kube("delete", "namespace", self.ns, "--timeout=300s")
        sql(f"DROP DATABASE IF EXISTS {self.db} WITH (FORCE)")
        sql(f"DROP ROLE IF EXISTS {self.db}")
        self.path.unlink(missing_ok=True)

    def operate(self, action, release=None):
        state = json.loads(self.path.read_text()) if self.path.exists() else None
        namespaces = json.loads(self.kube("get", "namespaces", "-o", "json"))["items"]
        managed = {item["metadata"]["name"]: item["metadata"].get("labels", {}).get(LABEL)
                   for item in namespaces}
        exists = self.ns in managed
        if ((exists and managed[self.ns] != self.owner[:32])
                or (state and state["owner"] != self.owner)):
            raise RuntimeError("slot owned by another branch or unmanaged namespace")
        if action == "remove":
            if exists and not state:
                raise RuntimeError("orphaned namespace, inspect before removal")
            if state:
                self.remove(exists)
            return
        if action not in ("deploy", "rollback"):
            raise ValueError("invalid preview operation")
        if not state and exists:
            raise RuntimeError("missing local state, inspect orphaned namespace")
        if action == "rollback":
            if not state or not state.get("previous") or state.get("pending"):
                raise RuntimeError("no clean rollback target")
            release = state["previous"]
            if release["migrations"] != state["current"]["migrations"]:
                raise RuntimeError("rollback crosses schema changes, restore a disposable slot instead")
        r.validate(release)
        failed_attempt = False
        if state and exists:
            for job in json.loads(self.kube("get", "jobs", "-o", "json"))["items"]:
                same_attempt = (state.get("pending") == release and
                                job["metadata"]["name"].endswith("-" + state["attempt"]))
                finished = job_result(job)
                if not finished and not same_attempt:
                    raise RuntimeError("unfinished Job, resume the interrupted release first")
                if same_attempt and finished == "Failed":
                    failed_attempt = True
        # Count partially provisioned slots too. A retry owns its existing seat.
        reserved = {p.name for p in self.path.parent.glob(PREFIX + "*") if p.suffix != ".tmp"}
        count = len({n for n in managed if managed[n]} | reserved | {self.ns})
        if admission.ACTIVE.exists():
            if count != 1 or int((CONFIG / "slots").read_text()) != 1:
                raise RuntimeError("production overlap requires one preview slot")
            if shutil.disk_usage("/var/lib/rancher/k3s").free < 10 * 1024**3:
                raise RuntimeError("insufficient preview disk space")
            admission.admit(run, sql, STATE, self.ns)
            self.surge = False
        else:
            self.surge = preflight(count)
        if not state:
            if sql(f"SELECT 1 FROM pg_database WHERE datname='{self.db}' UNION "
                   f"SELECT 1 FROM pg_roles WHERE rolname='{self.db}'"):
                raise RuntimeError("unmanaged preview database or role")
            state = dict(owner=self.owner, password=secrets.token_hex(32), current=None,
                         web={k: secrets.token_hex(32) for k in (
                             "JWT_ACCESS_SECRET", "JWT_REFRESH_SECRET", "DEV_LOGIN_SECRET",
                             "FBI_AGENT_REGISTRY_SECRET")})
        if failed_attempt or state.get("pending") != release:
            state.update(pending=release, attempt=secrets.token_hex(8))
        save(self.path, state)
        self.bootstrap(state, exists)
        self.task("migrate", release, state["attempt"])
        old = state["current"]
        try:
            self.rollout(release, state["attempt"])
        except Exception:
            # Never race a timed-out publisher or automatically reverse SQL.
            if old and old["migrations"] == release["migrations"] and old != release:
                jobs = json.loads(self.app("get", "jobs", "-o", "json"))["items"]
                if all(job_result(job) for job in jobs):
                    self.rollout(old, secrets.token_hex(8))
                    state["pending"] = None
                    save(self.path, state)
            raise
        if old != release:
            state.update(previous=old, current=release)
        state["pending"] = None
        save(self.path, state)
        print(f"Verified {self.host} at {release['sha']}")


def main():
    if os.geteuid() != 0 or len(sys.argv) != 4 or sys.argv[1] not in ("deploy", "remove", "rollback"):
        raise ValueError("expected deploy|remove|rollback SLOT BRANCH_HASH as root")
    os.umask(0o077)
    os.chdir("/")
    action, slot, owner = sys.argv[1:]
    target = Slot(slot, owner)
    release = None
    if action == "deploy":
        data = sys.stdin.buffer.read(131073)
        if len(data) > 131072:
            raise ValueError("oversize manifest")
        release = r.validate(json.loads(data))
    with (STATE / "lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        target.operate(action, release)


if __name__ == "__main__":
    main()
