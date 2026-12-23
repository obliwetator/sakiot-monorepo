"""Shared PostgreSQL admission. Callers hold the previews lock through rollout."""
from collections import Counter
import json
from pathlib import Path
import time

ACTIVE = Path("/etc/sakiot/production-k3s.active")
PROD = "sakiot-production"
STAGE = "sakiot-staging"
DATABASES = {PROD: ("sakiot", "sakiot_rouvas"), STAGE: ("sakiot_staging", "sakiot_staging")}
# Includes the listener, composition subprocesses and dev-only lazy pool.
WEB = {PROD: 24, STAGE: 16}

SQL = """
BEGIN READ ONLY;
SET LOCAL statement_timeout='5s';
SELECT json_build_object(
 'budget',current_setting('max_connections')::int
          -current_setting('superuser_reserved_connections')::int
          -coalesce(current_setting('reserved_connections',true)::int,0)-20,
 'roles',(SELECT json_object_agg(rolname,rolconnlimit) FROM pg_roles),
 'databases',(SELECT json_object_agg(datname,datconnlimit) FROM pg_database),
 'clients',(SELECT coalesce(json_agg(json_build_array(usename,datname)), '[]')
            FROM pg_stat_activity WHERE backend_type='client backend' AND pid<>pg_backend_pid()));
COMMIT;
"""


class Busy(RuntimeError):
    pass


def check(db, pods, slots, *, target, bots=0, webs=0):
    """Charge terminating pods until gone, and reserve the pending footprint.

    bots and webs are minimum simultaneous counts, including systemd during
    transition. A retry of an already applied template needs no extra surge.
    """
    needs = {}
    clients = Counter(tuple(pair) for pair in db["clients"])
    for ns, (role, database) in DATABASES.items():
        nb = max(1, pods[ns, "bot"], bots if target == ns else 0)
        nw = max(1, pods[ns, "web"], webs if target == ns else 0)
        if nb > 4 or nw > 2:
            raise Busy(f"wait for {ns} drains")
        # A surge must still fit if existing processes already use more than
        # the configured ceiling. Include only actually pending additions.
        live = max(1, pods[ns, "bot"]) * 5 + max(1, pods[ns, "web"]) * WEB[ns]
        needs[role, database] = nb * 5 + nw * WEB[ns] + max(0, clients[role, database] - live)
    if len(slots) > 1:
        raise Busy("reduce to one preview before production admission")
    for slot in slots:
        role = "sakiot_kp_" + slot.removeprefix("preview-").replace("-", "_")
        needs[role, role] = 12 * max(1, pods[slot, "web"])
    total = 0
    for (role, database), count in needs.items():
        for field, key, pos in (("roles", role, 0), ("databases", database, 1)):
            # A new preview has no role yet. Its installer sets a 24 slot cap.
            default = 24 if role.startswith("sakiot_kp_") else 0
            limit = db[field].get(key, default)
            extra = sum(n for pair, n in clients.items() if pair[pos] == key and pair != (role, database))
            if limit != -1 and limit < max(count, clients[role, database]) + extra:
                raise Busy(f"{field} connection limit below required pool capacity")
        total += max(count, clients[role, database])
    # Ten operations connections already reserved in SQL. Charge unrelated
    # clients beyond that allowance and every unexpected application client.
    others = 0
    for pair, n in clients.items():
        if pair not in needs:
            if pair[0].startswith("sakiot") or pair[1].startswith("sakiot"):
                total += n
            else:
                others += n
    total += max(0, others - 10)
    if total > db["budget"]:
        raise Busy(f"need {total} PostgreSQL connections, budget {db['budget']}, wait for drains or remove previews")
    return total


def snapshot(run, state, target):
    slots = {p.name for p in state.glob("preview-*") if p.suffix != ".tmp"}
    if target.startswith("preview-"):
        slots.add(target)
    counts = Counter()
    for kind in ("pods", "deployments"):
        # The app label is on pod templates, not Deployment metadata.
        selector = ["-l", "app in (web,bot)"] if kind == "pods" else []
        items = json.loads(run(["kubectl", "get", kind, "-A", *selector, "-o", "json"],
                               sensitive=True))["items"]
        for item in items:
            meta = item["metadata"]
            ns = meta["namespace"]
            app = meta["labels"]["app"] if kind == "pods" else meta["name"]
            if app not in ("web", "bot"):
                continue
            if ns.startswith("preview-"):
                slots.add(ns)
            elif ns not in DATABASES:
                if ns == "staging-shadow":
                    raise Busy("park the staging shadow before production admission")
                continue
            status = item.get("status", {})
            if kind == "pods":
                if status.get("phase") not in ("Succeeded", "Failed"):
                    counts[ns, app] += 1
            else:
                if item["spec"]["replicas"] != 1:
                    raise RuntimeError("unexpected replica count")
                pending = (status.get("observedGeneration") != meta["generation"]
                           or status.get("updatedReplicas") != 1)
                # Production never waits for a broken staging or preview. What
                # they run, or may still start, is charged against the budget.
                if target not in (ns, PROD) and (pending or status.get("availableReplicas") != 1):
                    raise Busy("finish interrupted deployment in " + ns)
                if pending and item["spec"]["strategy"]["type"] == "RollingUpdate":
                    # The controller may still create a replacement after a
                    # disconnected runner exits, before any new pod is visible.
                    counts[ns, app] += 1
    patterns = {"sakiot-web.service": (PROD, "web"), "sakiot-fbi-agent@*.service": (PROD, "bot"),
                "sakiot-staging-web.service": (STAGE, "web"), "sakiot-staging-fbi-agent@*.service": (STAGE, "bot")}
    for pattern, key in patterns.items():
        lines = run(["systemctl", "list-units", "--no-legend", "--plain",
                     "--state=active,activating,deactivating", pattern])
        counts[key] += len(lines.splitlines())
    if run(["systemctl", "list-units", "--no-legend", "--plain", "--state=active,activating,deactivating",
            "sakiot-preview-*-web.service"]):
        raise Busy("stop legacy preview services")
    return counts, slots


def admit(run, sql, state, target, *, bots=0, webs=0, wait=0):
    deadline = time.monotonic() + wait
    while True:
        try:
            pods, slots = snapshot(run, state, target)
            return check(json.loads(sql(SQL)), pods, slots, target=target, bots=bots, webs=webs)
        except Busy:
            if time.monotonic() >= deadline:
                raise
            time.sleep(5)
