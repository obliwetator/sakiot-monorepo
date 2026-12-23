"""Disposable PostgreSQL and k3s API rehearsal. No app credentials or Discord."""
from collections import Counter
import json
from pathlib import Path
import secrets
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "k8s/production"))
from test_production import CONFIG, candidate, stack
from production import admission, HERE

PAUSE = "rancher/mirrored-pause:3.6"
name = "production-trial-" + secrets.token_hex(6)
db = name + "-pg"


def docker(*args, data=None):
    return subprocess.run(["docker", *args], input=data, text=True, capture_output=True, check=True).stdout.strip()


def wait_for(*args):
    for _ in range(90):
        try:
            docker("exec", *args)
            return
        except subprocess.CalledProcessError:
            time.sleep(1)
    raise RuntimeError("disposable service did not start")


def sql(statement):
    return docker("exec", "-i", db, "psql", "-U", "postgres", "-XqAt", "-v", "ON_ERROR_STOP=1", data=statement)


def database():
    docker("run", "--pull=never", "--network=none", "-d", "--name", db, "-e",
           "POSTGRES_PASSWORD=disposable", "postgres:19-alpine")
    wait_for(db, "pg_isready", "-h", "127.0.0.1", "-U", "postgres", "-q")
    sql("""CREATE ROLE sakiot LOGIN; CREATE ROLE sakiot_staging LOGIN;
           CREATE DATABASE sakiot_rouvas OWNER sakiot;
           CREATE DATABASE sakiot_staging OWNER sakiot_staging;""")
    def check():
        return admission.check(json.loads(sql(admission.SQL)), Counter(), set(), target=admission.PROD, webs=2)
    assert check() == 74
    sql("ALTER DATABASE sakiot_rouvas CONNECTION LIMIT 52;")
    try:
        check()
    except admission.Busy:
        print("PostgreSQL accepted the surge, then blocked it under a lower database limit")
    else:
        raise AssertionError("database cap ignored")


def cluster():
    docker("run", "--pull=never", "-d", "--privileged", "--name", name, "--tmpfs", "/run",
           "--tmpfs", "/var/run", "rancher/k3s:v1.37.3-k3s1", "server", "--disable", "traefik",
           "--disable", "servicelb", "--disable", "metrics-server")
    docker("cp", str(HERE.parent), name + ":/k8s")
    wait_for(name, "kubectl", "get", "namespace", "default")
    obj = stack()
    def kube(*args, data=None):
        return docker("exec", "-i", name, "kubectl", "-n", obj.ns, *args, data=data)
    kube("create", "ns", obj.ns)
    kube("label", "ns", obj.ns, "pod-security.kubernetes.io/enforce=restricted")
    kube("apply", "-f", "/k8s/production/priority.yaml")
    kube("apply", "-k", "/k8s/production/base")
    kube("apply", "-f", "-", data=json.dumps(obj.collector_policy()))
    for volume in ("media", "bundles"):
        kube("create", "--dry-run=server", "-f", "-", data=json.dumps(obj.storage(volume, "node")))
    data = dict(candidate(), config=CONFIG)
    for resource in ([obj.deployment(c, data) for c in ("web", "bot", "frontend")]
                     + [obj.job(c, data, "trial") for c in ("migrate", "stage", "commit")]):
        kube("create", "--dry-run=server", "-f", "-", data=json.dumps(resource))
        spec = resource["spec"]["template"]["spec"]
        pod = dict(apiVersion="v1", kind="Pod", metadata=dict(name="trial"), spec=spec)
        result = json.loads(kube("create", "--dry-run=server", "-o", "json", "-f", "-", data=json.dumps(pod)))
        c = result["spec"]["containers"][0]
        if c["name"] in ("bot", "web"):
            assert c["resources"].get("limits") == (dict(memory="1Gi") if c["name"] == "bot" else None)
    print("k3s accepted the overlay, policy, PVs, apps and Jobs, and limits only the bot's memory")
    memory_kill_order(obj, data, kube)


def memory_kill_order(obj, data, kube):
    # Run idle stand-ins with the real priority, QoS and security settings and
    # read the score the kernel would use on a host that is out of memory.
    scores = {}
    for app in ("bot", "web"):
        spec = obj.deployment(app, data)["spec"]["template"]["spec"]
        c = spec["containers"][0]
        spec.update(volumes=[], imagePullSecrets=[], restartPolicy="Never", containers=[dict(
            name=app, image=PAUSE, resources=c["resources"], securityContext=c["securityContext"])])
        kube("create", "-f", "-", data=json.dumps(dict(
            apiVersion="v1", kind="Pod", metadata=dict(name=app), spec=spec)))
        kube("wait", "pod/" + app, "--for=condition=Ready", "--timeout=180s")
        container = docker("exec", name, "crictl", "ps", "-q", "--name", "^" + app + "$")
        pid = json.loads(docker("exec", name, "crictl", "inspect", container))["info"]["pid"]
        scores[app] = int(docker("exec", name, "cat", f"/proc/{pid}/oom_score_adj"))
    assert scores["bot"] == -997, scores
    assert scores["web"] > 0, scores
    print("Kernel kill order: recorder last, web first", scores)


if __name__ == "__main__":
    try:
        database()
        cluster()
    except subprocess.CalledProcessError as exc:
        print(exc.stderr[:1200], file=sys.stderr)
        raise
    finally:
        for container in (db, name):
            subprocess.run(["docker", "rm", "-fv", container], capture_output=True, check=False)
