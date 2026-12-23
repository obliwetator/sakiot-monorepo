"""Fixed pod specifications. The only image inputs from CI are validated digests."""
import re

REGISTRY = "ghcr.io/obliwetator/sakiot-monorepo/sakiot-preview-"
PYTHON = "python:3.13-alpine@sha256:8451adc2cf05f2fb0c76ef80e3a9f9b6866b1d20137f6d39e9dc955c41cb7f56"
POSTGRES = "postgres:19-alpine@sha256:5ff02674c0b20dbb699e58729e56619dec69c9f3f691f303b629c0326f552c89"
DEV_ID = "100000000000000009"
PORTS = {"web": 8900, "frontend": 8080}
BUDGETS = {
    "web": ("100m", "256Mi", "500m", "512Mi"),
    "frontend": ("25m", "32Mi", "125m", "128Mi"),
    "task": ("75m", "64Mi", "250m", "256Mi"),
}


def validate(release):
    if set(release) != {"sha", "images", "migrations", "revisions"} or not re.fullmatch("[0-9a-f]{40}", release["sha"]):
        raise ValueError("invalid commit")
    images = release["images"]
    if set(images) != {"web", "frontend", "migrate"} or not all(
        re.fullmatch("sha256:[0-9a-f]{64}", digest) for digest in images.values()
    ):
        raise ValueError("invalid image set")
    if set(release["revisions"]) != set(images) or not all(
        re.fullmatch("[0-9a-f]{40}", revision) for revision in release["revisions"].values()
    ):
        raise ValueError("invalid component revisions")
    migrations = release["migrations"]
    if not isinstance(migrations, dict) or not migrations or not all(
        re.fullmatch("[0-9]{14}", version) and re.fullmatch("[0-9a-f]{96}", checksum)
        for version, checksum in migrations.items()
    ):
        raise ValueError("invalid migration ledger")
    return release


def image(release, component):
    return REGISTRY + component + "@" + release["images"][component]


def check_sql(release):
    rows = ",\n".join(f"({v}::bigint,'{h}')" for v, h in release["migrations"].items())
    return f"""DO $check$
BEGIN
    IF EXISTS (
        SELECT * FROM (VALUES {rows}) AS expected(version, checksum)
        EXCEPT SELECT version, encode(checksum, 'hex') FROM _sqlx_migrations WHERE success
    ) OR EXISTS (SELECT FROM _sqlx_migrations WHERE NOT success) THEN
        RAISE EXCEPTION 'incomplete or mismatched preview migrations';
    END IF;
END
$check$;
"""


def container(name, ref, budget="task", **options):
    cpu, memory, cap, limit = BUDGETS[budget]
    return dict(name=name, image=ref, imagePullPolicy="IfNotPresent",
                securityContext=dict(allowPrivilegeEscalation=False, readOnlyRootFilesystem=True,
                                     capabilities={"drop": ["ALL"]}),
                resources=dict(requests=dict(cpu=cpu, memory=memory), limits=dict(cpu=cap, memory=limit)),
                volumeMounts=[dict(name="tmp", mountPath="/tmp")], **options)


def mount(c, name, path, **options):
    c["volumeMounts"].append(dict(name=name, mountPath=path, **options))


def template(name, main, volumes, init=None, database=False):
    labels = {"app": name}
    if database:
        labels["sakiot.io/database"] = "yes"
    spec: dict = dict(serviceAccountName="runtime", automountServiceAccountToken=False,
                      enableServiceLinks=False, priorityClassName="sakiot-preview",
                      imagePullSecrets=[{"name": "ghcr"}],
                      securityContext=dict(runAsNonRoot=True, runAsUser=10001, runAsGroup=10001,
                                           fsGroup=10001, seccompProfile={"type": "RuntimeDefault"}),
                      volumes=[dict(name="tmp", emptyDir={"sizeLimit": "128Mi"}), *volumes],
                      containers=[main])
    if init:
        spec["initContainers"] = [init]
        # No writable scratch space shared across a trust boundary.
        init["volumeMounts"][0]["name"] = "init-tmp"
        spec["volumes"].append(dict(name="init-tmp", emptyDir={"sizeLimit": "64Mi"}))
    return dict(metadata=dict(labels=labels), spec=spec)


def pvc(name):
    return dict(name=name, persistentVolumeClaim=dict(claimName=name))


def job(action, release, attempt):
    volumes = []
    init = None
    if action == "migrate":
        db = [{"secretRef": {"name": "database"}}]
        init = container("sqlx", image(release, "migrate"), envFrom=db,
                         command=["/usr/local/bin/sqlx", "migrate", "run", "--source",
                                  "/migrations", "--ignore-missing"])
        main = container("fixtures", POSTGRES, envFrom=db,
                         command=["psql", "-X", "-v", "ON_ERROR_STOP=1", "-v", f"dev_id={DEV_ID}",
                                  "-1", "-f", "/sql/verify.sql", "-f", "/sql/seed.sql"])
        volumes.append(dict(name="sql", configMap=dict(name="fixtures")))
        mount(main, "sql", "/sql", readOnly=True)
    elif action in ("stage", "commit"):
        volumes.extend([pvc("bundles"), dict(name="script", configMap=dict(name="publisher"))])
        if action == "stage":
            init = container("extract", image(release, "frontend"),
                             command=["cp", "-R", "/site/assets/.", "/input/"])
            volumes.append(dict(name="input", emptyDir={"sizeLimit": "256Mi"}))
            mount(init, "input", "/input")
        main = container("publish", PYTHON, command=["python3", "-IB", "/script/assets.py",
                                                    action, release["images"]["frontend"]])
        mount(main, "script", "/script", readOnly=True)
        mount(main, "bundles", "/bundles")
        if init:
            mount(main, "input", "/input", readOnly=True)
    else:
        raise ValueError("unknown task")
    pod = template(action, main, volumes, init, action == "migrate")
    pod["spec"]["restartPolicy"] = "Never"
    return dict(apiVersion="batch/v1", kind="Job", metadata=dict(name=f"{action}-{attempt}"),
                spec=dict(backoffLimit=0, activeDeadlineSeconds=300,
                          ttlSecondsAfterFinished=86400, template=pod))


def deployment(name, release, slot):
    web = name == "web"
    port = PORTS[name]

    def probe(path, failures):
        return dict(httpGet=dict(path=path, port=port), periodSeconds=10, timeoutSeconds=3,
                    failureThreshold=failures)

    c = container(name, image(release, name), name, ports=[dict(containerPort=port)],
                  readinessProbe=probe("/readyz" if web else "/version.json", 2),
                  livenessProbe=probe("/livez" if web else "/version.json", 6))
    if web:
        origin = f"https://{slot}.preview.patrykstyla.com"
        env = dict(HOST="0.0.0.0", PORT=str(port), DB_MAX_CONNECTIONS="4",
                   RELEASE_ID=release["revisions"]["web"], SAKIOT_DATA_DIR="/data",
                   DEV_ACCOUNT_ID=DEV_ID, DISCORD_CLIENT_ID="0", DISCORD_CLIENT_SECRET="unused",
                   CORS_ALLOWED_ORIGIN=origin, OAUTH_ALLOWED_OPENER_ORIGINS=origin,
                   DISCORD_REDIRECT_URI=origin + "/api/discord_login",
                   SAKIOT_MEDIA_ARCHIVE_ENABLED="0", OTEL_RESOURCE_ATTRIBUTES="deployment.environment=preview")
        c["env"] = [dict(name=k, value=v) for k, v in env.items()]
        c["envFrom"] = [dict(secretRef=dict(name=s)) for s in ("database", "web")]
        mount(c, "media", "/data")
    else:
        mount(c, "bundles", "/site/assets", subPath="assets", readOnly=True)
    pod = template(name, c, [pvc("media" if web else "bundles")], database=web)
    return dict(apiVersion="apps/v1", kind="Deployment", metadata=dict(name=name),
                spec=dict(replicas=1, revisionHistoryLimit=2, progressDeadlineSeconds=300,
                          selector=dict(matchLabels=dict(app=name)), minReadySeconds=5,
                          strategy=dict(type="RollingUpdate", rollingUpdate=dict(maxSurge=1, maxUnavailable=0)),
                          template=pod))
