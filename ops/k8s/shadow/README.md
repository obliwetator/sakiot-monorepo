# Parallel staging web rehearsal

This rehearsal finished on 2026-12-17 and the shadow stays parked. Its commands
are refused while staging runs on k3s. The text below describes it as it was.

[Staging web rehearsal](../../../.github/workflows/staging-shadow.yml) is a
manual workflow on `main`. It operates only the `staging-shadow` namespace at
`https://staging-k3s.patrykstyla.com`. Primary staging, Discord, migrations,
release preparation and promotion stay on the existing engine.

**This site writes real staging data.** The two processes share the staging
database, archive settings, data directory and queues. A job submitted on
either site can run on either worker. Use disposable media. Run destructive
tests, backlog injection and database outage drills only in the local harness.
The rehearsal has no bot. Use the primary staging site for Discord OAuth,
voice jams and the synthetic caller. Its bot still advertises loopback.
The shadow uses the existing staging dev login with host-only cookies.

## One-time setup on the VPS

Use a reviewed checkout containing this change. The preview installer must
already have provisioned its PostgreSQL include, read-only GHCR credentials
and Certbot DNS plugin. The dedicated hostname needs DNS pointing to the
same nginx origin and no conflicting vhost. Check the existing wildcard
first. The installer leaves DNS routing alone and uses DNS-01 for its own
certificate. It installs a dedicated nginx file and validates before reload.

In the host observability stack, keep the loopback OTLP bindings and publish
gRPC on the private bridge gateway only (`172.18.0.1:4317:4317`). Docker
forwards that address to the collector. The web pod's egress rule covers
both addresses on TCP 4317. Redeploy if the collector changes container IP.
Configure Alloy to read CRI logs for just the web and frontend containers in
`staging-shadow` from a read-only pod log mount.

```sh
sudo ops/update-deploy-engine.sh
sudo ops/k8s/shadow/install.sh "$ACME_EMAIL"
```

The installer adds a SCRAM rule limited to the staging role and database from
the pod network. It installs a systemd drop-in for an eight-connection staging
web pool. It does not restart web, change PostgreSQL limits or start pods.
Wait for the next CI deployment that actually rolls the systemd staging web
service. A same-commit rerun can skip unchanged components. The shadow
refuses to start until the running process has the new pool setting.

At 100 total connections and three reserved, keep 20 for maintenance and
spare capacity. The remaining 77 cover 29 production, 21 primary staging,
12 shadow and 12 preview connections with three left. The shadow disables
the load-test routes, pool and synthetic agent with
`SAKIOT_LOADTEST_ENABLED=false`. Its 12 include the listener and up to
three composition child connections. Keep the preview allowance at 62
and one slot. Shadow web uses Recreate to avoid an extra pool during updates.
Check extra bot drains and other clients before each rehearsal.

## Run and reverse

1. Wait for successful **Deploy staging** and **Build image candidates** runs
   at the same main commit. Run **Staging web rehearsal** on main with
   `deploy`. It uses the existing staging SSH credentials and a successful
   main push catalog. The host verifies the installed SHA and exact SQLx
   ledger, including failed or extra migrations. Only fixed web and frontend
   digest references and asset publication Jobs reach the cluster.
2. Check both sites. The shadow should serve its own frontend revision and
   require the staging dev secret. Open an existing recording, exercise byte
   ranges, a mix and a waveform, and reconnect the realtime socket. Use
   `check` after two minutes to repeat host and public verification and
   require a Prometheus build metric from the current web pod. When archiving
   is enabled, the check also runs `web_server media probe` in that pod. It
   needs one verified recording in the ledger. It checks B2 size and SHA-256
   metadata and reads only bytes 0–3 for the Ogg signature, even when local
   copies exist. It never requeues objects or changes retention. Check the
   primary site separately throughout. Keep secrets and recordings out of CI logs.
3. Inspect logs and worker health. A queue backlog can make `/healthz` return
   503 while `/readyz` remains 200. A failed worker or unavailable database
   blocks verification. Compare observed memory, disk waits, queue leases and
   PostgreSQL clients to a primary-only baseline. Confirm collector delivery
   with the Prometheus selector below. Confirm pod logs in Loki separately.
   In Loki, filter `{job="k3s",namespace="staging-shadow"}` by the current
   pod names. In Tempo, search `{ resource.service.port = 8902 }` for this run.
4. Run `park` after the rehearsal. This removes the two Deployments and
   their Secrets, leaving the Services, retained staging media claim and
   asset history available. The unused hostname returns 503. The helper
   also parks on a rollout failure. If external verification fails, inspect
   the nginx route and park explicitly. If interrupted, wait for asset Jobs
   to finish and retry the same deploy or park.
5. The staging SSH entry point takes a shared host lock and parks an active
   shadow before every primary deployment. A failed park blocks the handoff.
   If the cluster is unavailable, restore it and verify shadow workers have
   stopped before allowing the primary engine to migrate. Never drop the
   staging database or remove the media directory to reset the rehearsal.

```sh
sudo kubectl -n staging-shadow get deploy,job,pod,svc,pvc
sudo kubectl -n staging-shadow logs deploy/web --tail=40
sudo kubectl -n staging-shadow get events --sort-by=.lastTimestamp
curl -fsS https://staging-k3s.patrykstyla.com/version.json
curl -fsS https://staging.patrykstyla.com/version.json
```

```promql
web_server_build_info{job="otel-collector",exported_job="web_server",service_port="8902"}
```

The helper reads an allowlist from the running staging service and mounts
the existing data at the same absolute path under its UID and GID. The local
PV is pre-bound with Retain and has no recursive fsGroup changes. Its 4 GiB
claim is a binding value only. Check actual filesystem space. The browser
bundle volume is separate from both primary staging and previews. Superseded
assets stay for 30 days, with the current and previous bundles protected.
The primary hostname keeps its original assets throughout Phase 4.

## Disposable verification

Run `ops/tests/run.sh` for the offline checks. For the integration test use
Linux amd64, Docker with privileged disposable containers, a non-root shell
and two trusted verified catalogs with different frontend digests. Use the
Phase 4 catalog first. The script creates an isolated Docker network with
no published ports, a synthetic database, a temporary media directory and a
local certificate. It removes its containers and network on exit.

```sh
python3 -Bu ops/tests/rehearse-k3s-shadow.py /path/to/current/catalog.json /path/to/earlier/catalog.json
```

Before publishing a new candidate, build with
`cargo build --locked -p web-server --features dev-login --bin web_server`
and append `target/debug/web_server` as a third argument. This runs the local
binary with its Linux loader inside the catalog's web image for the shadow.
The primary still runs the original image. Archive credentials, real Discord,
public DNS, the actual systemd drop-in and collector delivery require a live
rehearsal before staging cutover.
