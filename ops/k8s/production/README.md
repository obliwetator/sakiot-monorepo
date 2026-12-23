# Production on k3s

Production has run on k3s since 2026-12-23 (v2.0.1). Day to day, only
[normal releases and recovery](#normal-releases-and-recovery) matters. The two
sections on preparing and cutting over are for repeating the switch after a
fallback.

The repository variable `PRODUCTION_RUNTIME` is `k3s` for normal releases,
`paused` for a handoff and `systemd`, or unset, after a fallback. Changing it
alone never changes traffic. Keep `STAGING_RUNTIME=k3s` and one preview slot.
Keep the old deployment engine, host build cache, units, release directories,
settings, TLS files and routing until the [fallback](../../SYSTEMD_FALLBACK.md)
is retired.

## Prepare the transition

1. Land the helper changes on main without bumping the version. Refresh the
   installed engine from that reviewed SHA with `sudo ops/update-deploy-engine.sh`.
   This changes the staging renderer fingerprint. If the automatic staging
   deployment rejected the old helper, rerun it after the refresh. Check the
   staging receipt, healthy current pod metrics, live recording evidence and
   backup restoration. Keep deployment changes frozen during handoff.
2. While production still uses systemd, ship a compatible release through
   the normal version bump, CI, staging, advisory, tag and host deploy path.
   It must include bot admission and pod support, the additive migrations,
   these workflows and the production digest binding in the staging receipt.
   An old release predating those changes cannot be the cutover target.
   Require the same SHA on staging, the stable production tag and production
   systemd. Retain the exact successful main-push image workflow artifact.
   A later staging push changes the eligible candidate.
3. Save the current release, schema, state, nginx links and site, unit files,
   settings, database and media off-node using the encrypted backup process.
   Verify the restore evidence and required registry digests. Check node
   capacity, free disk, backup timers, TLS renewal and log delivery.
   Keep the existing collector on its pinned address. In the separate
   monitoring stack prepare CRI collection for `sakiot-production` web, bot
   and frontend. The production availability alerts cover both runtimes: they
   fire when neither the systemd unit nor a pod is serving. Confirm that they
   and the restart, drain and out-of-memory alerts are healthy.
4. Raise PostgreSQL to 150 connections (see [Database admission](#database-admission)).
   This restarts PostgreSQL, so the command stops with a division by zero
   while a call is being recorded.

```sh
sudo -u postgres psql -X -v ON_ERROR_STOP=1 -d sakiot_rouvas -c "SELECT 1/(count(*)=0)::int AS no_live_calls FROM recording_sessions WHERE ended_at IS NULL" -c "ALTER SYSTEM SET max_connections = 150" && sudo systemctl restart postgresql@19-main
```

5. With the reviewed checkout, the operator runs
   `sudo ops/k8s/production/install.sh`. It creates the private configuration
   key and bundle directory, installs a production PriorityClass and adds
   one SCRAM rule for the production role and database after the existing
   preview and staging rules. It validates HBA and reloads PostgreSQL.
   It leaves all traffic and application workloads alone. Securely back up
   the new key and the private state directory separately from GHCR.

## Database admission

The primary and preview helpers hold the same host lock while checking
capacity and changing workloads. Production release, rollback and operations
also share the Actions production concurrency group and the host production
lock. Let already running jobs finish before switching modes. A production
ownership marker blocks old release and rollback commands, including commands
from earlier tags. The shared check includes pending work, terminating pods,
live systemd services, preview reservations, actual clients and per-role and
per-database limits. Production runs the web surge before a new bot rollout.
A preview uses Recreate while production is on k3s.

With 150 connections, three reserved, ten for operations and ten spare,
127 application connections remain. Production web uses up to 24, staging
web 16, each bot five and each preview web 12. A production web replacement
needs 74, or 116 in the worst case of four bots in both environments and one
preview. The installer refuses to prepare production below 150. At 100 only
77 remain, and a web release or rollback needs 79 while any bot is draining.
Admission still waits up to one minute for unexpected clients to leave. Never
interrupt a call to recover a pool slot.

Staging and preview changes wait while production is mid-rollout. Production
never waits for them: a broken or unfinished staging deployment is charged
for the pods it has or may still start, and does not block a rollback. A new
release still needs staging verified at the same commit.

## Cutover

1. Set `PRODUCTION_RUNTIME=paused`. Wait for both release paths and staging
   to settle. Remove the preview and arrange a maintenance window with zero
   voice owners, sessions or recent leases. Confirm the production nginx
   symlink is the dedicated `default.conf` site and the existing certificate,
   timed access log format and resolver are available. Keep the VPS-wide
   nginx configuration and other sites unchanged.
2. Run [Production k3s operations](../../../.github/workflows/production-k3s.yml)
   on main with **preflight** and the current exact `vX.Y.Z` tag. Confirm the
   recorded staging receipt, schema, eligible legacy bot, resource headroom,
   application configuration and tag identity. This checks eligibility
   without creating production workloads.
3. Run **cutover** with the same tag. The host checks eligibility again,
   seeds old hashed assets, records the fallback and freezes legacy commands.
   The new bot must be admitted before the old one is disabled. Voice
   activity blocks the remaining handoff. The new web must pass health and
   image checks before the nginx switch. The helper checks origin TLS before
   stopping legacy web and requires metrics from the current bot and web
   before advancing the host receipt.
4. Run **verify**. Check the public version, development endpoint isolation,
   production bot registration, OAuth, a recording, playback, jam, logs,
   traces, alert routing and backup jobs. Verification checks B2 metadata
   and the four-byte Ogg header when archiving is enabled. Save the verified
   GHCR reference and encrypted host state. Set `PRODUCTION_RUNTIME=k3s`
   only after success. Observe the first subsequent tagged release.

## Normal releases and recovery

- [Deploy release](../../../.github/workflows/deploy-release.yml) requires
  full CI, dependency checks and the production environment. It reads the
  image run ID from the verified staging record, checks the run and exact
  tag SHA, and downloads that run's catalog. The host independently compares
  the production digest binding and shared frontend and migration revisions
  against staging. A moved tag, stale build or missing artifact stops promotion.
- The bot and web use rolling updates with one surge and zero unavailable.
  Draining bots have a 24-hour grace period. Production service containers
  request 500m CPU and 512 MiB each. Neither has a CPU limit, and web has no
  memory limit. Watch host pressure. Frontend uses a retained bundle volume.
  Unchanged component templates retain their own revisions and credentials.
- The bot runs as `system-node-critical`. That gives it an out-of-memory
  score of -997, so the kernel kills it last, and the kubelet never evicts it.
  An ordinary pod with this request gets about 968 and dies among the first.
  The bot's own memory is capped at 1 GiB, so a leak ends in its container
  instead of killing everything else first. It normally uses under 50 MB, and
  after such a kill it restarts and resumes its calls within seconds.
  Web keeps the ordinary class: it restarts without losing audio.
- SQLx runs once for a strict ledger append after the encrypted pre-migration
  backup and offsite copy succeed. Review every pending version against
  overlapping workers, drainers and the systemd fallback. Record only approved
  additive versions as 14-digit keys with exact SHA-384 migration checksums in
  `expansions.json` and refresh the installed engine. The initial list is
  empty. Rollback and fallback trust the same list, so an entry promises that
  every older release still works on the new schema. Never list a contract
  change. Never reverse the database automatically.
- If an operation fails, pause new releases, inspect pending and verified
  state and allow running Jobs to finish. For a normal interrupted deployment
  retry the same catalog and configuration. If only GHCR publication failed,
  use **verify**. A partial first handoff with no verified receipt requires
  **fallback**. Preserve all active voice owners until the window is quiet.
- Use [Roll back production](../../../.github/workflows/rollback.yml) on main
  in k3s mode with a prior verified release tag and schema override disabled.
  The host resolves the historical receipt and reapplies the exact Deployments
  saved in it, with their retained immutable Secrets. A refreshed engine cannot
  change or block them. Network policies, volumes and the nginx site stay at
  the installed version. Later migrations are allowed only when all of them
  are in `expansions.json`, otherwise fix forward. Rollback also works with
  staging broken, the collector or Prometheus down, or little free disk, and
  warns when it could not verify metrics. It can restore the current verified
  release after a failed rollout. It waits for a staging or preview operation
  that is already running to release the host lock.
- For engine **fallback**, pause, remove previews, confirm the saved systemd
  release, original site and a ledger that is identical or has only reviewed
  expansions on top, and wait for no calls. Run
  the manual production workflow on main. It restores bot eligibility,
  waits for idle k3s bots to exit, verifies legacy web, restores nginx and
  checks the legacy route before removing the marker. Confirm the site,
  alerts and units before setting `PRODUCTION_RUNTIME=systemd`. Keep the
  marker intact on failure. Never enable two migration owners.
- Keep the private host records in `/var/lib/sakiot-k3s-production`, versioned
  configuration and key backed up off-node. GHCR `sakiot-production-releases`
  contains non-secret manifests with predecessor hashes and config references.
  Retain the referenced images. Keep registry cleanup disabled until the
  rollback and recovery history is protected.

## Local validation

Run `ops/tests/run.sh` for the mocked workflows and host contracts.
On a trusted local Docker machine with cached PostgreSQL 19 Alpine and
`rancher/k3s:v1.37.3-k3s1`, run
`python3 -Bu ops/tests/rehearse-k3s-production.py`. It creates disposable
containers including a privileged k3s node, tests the admission SQL, applies
the base to that node, server-side dry-runs the production resources and reads
the kernel's out-of-memory score from pods with the bot's and web's settings.
It has no production credentials or published ports. It does not exercise
production traffic, real Discord ownership or a live systemd handoff.
