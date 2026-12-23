# Phase 5 · primary staging on k3s

This is an opt-in change to the primary staging hostname, database, Discord
application and media directory. The production runtime stays on systemd.
Use [Staging k3s operations](../../../.github/workflows/staging-k3s.yml)
on `main` for all manual changes. It shares the automatic deployment queue.
Never start a second deployment manually on the host.

## Before switching

1. Leave the **repository** variable `STAGING_RUNTIME` unset or `systemd`.
   Wait for **Deploy staging** and **Build image candidates** to succeed on
   the same main push. Keep that commit at the tip throughout the handoff.
   Choose a non-release commit. Freeze pushes and wait for production, preview
   and staging work to settle. Keep the Phase 4 shadow parked.
2. Take a private, encrypted off-node backup of the host settings, systemd
   release files and state, nginx sites and links, database and staging media.
   Retain the exact workflow revision and tested restore procedure. Keep
   the old binaries, frontend, host toolchain and build cache through Phase 6.
   Check the active and enabled units, one production bot, the staging
   bot and web, available RAM, disk, cluster guard, PostgreSQL connection and
   role limits, and the current public site. Use a quiet maintenance window.
3. On the VPS, from the reviewed checkout at that exact commit, the operator
   prepares the installed engine and storage.

```sh
sudo ops/update-deploy-engine.sh
sudo ops/k8s/staging/install.sh
```

The installer starts no workloads and changes no routes. It expects the
[Phase 4 setup](../shadow/README.md), including the staging pool override,
SCRAM rule, collector binding, shared lock and preview pull credentials.
Keep the existing certificate and DNS. Extend the host Alloy CRI log allowlist
to web, bot and frontend containers in `sakiot-staging`. Check Loki by pod
with `{job="k3s",namespace="sakiot-staging"}`. Keep credentials, command
output containing environment settings, and private recordings out of CI.

## Switch and check

1. Set `STAGING_RUNTIME=paused` and wait for any already queued staging run
   to finish. Paused automatic runs fail closed. Check there are no voice
   calls, pending joins or active recordings, including synthetic fixtures.
2. Run **cutover**. The helper checks the legacy SHA, database ledger,
   incumbent and nginx link. It copies the legacy hashed assets into the
   staging volume, saves fallback identities and locks out legacy staging
   and shadow operations. It warms one replacement bot and verifies gRPC
   readiness, the running image and the eligible database row. It then
   disables and drains the legacy bot, starts a standby web with simulation
   off, switches just the staging site, verifies origin TLS, stops the old
   web and enables the simulator on the replacement. If interrupted, keep
   the workflow paused and follow recovery below.
3. After two minutes run **verify**. It checks the installed revision even
   after a rollback, the full SQLx ledger, current pods, auth, simulator,
   Prometheus identities and, when enabled, a B2 metadata and Ogg range read.
   The runner also checks public HTTPS and publishes the verified record.
   Check Loki, traces, Discord registration, login, playback and media jobs.
4. While quiet, rehearse **fallback**, check systemd and the original site,
   then repeat **cutover** and **verify** before setting `STAGING_RUNTIME=k3s`.
   This setting enables automatic k3s staging deployments for future pushes.
   Changing the variable alone never switches the host.
5. Record a baseline and observe for 48 hours. Almost nobody uses staging, so
   this only shows that nothing crashes, restarts or leaks, and a longer wait
   adds nothing. The [speaker check](#single-operator-checks) covers calls.
   Check scheduling, pod RSS, CPU contention, disk and database
   waits, migration recovery, archive restoration, old assets, cold pulls,
   alerts and backup recovery. Rehearse restore on a disposable node. Arrange
   any real reboot separately with all recordings idle. A failed check or
   unexplained audio gap blocks the next phase.

## Deployment contract

The workflow accepts a successful main push catalog for the exact commit.
The installed helper validates the renderer hash and fixed image repositories,
checks the SQLx ledger and runs one pinned migration Job only for a strict
append. The host first runs its backup when `SAKIOT_SKIP_DB_BACKUP` is
not explicitly `1`. The Job has only the staging database credential.
No workflow can reverse migrations. Keep changes compatible with every
active and draining application version.

Bot readiness uses the recorder's admission state. The Deployment allows one
surge, zero unavailable and ten seconds of stable readiness. Terminating pods
may own existing calls for up to 23 h 30 min within a 24 h grace period.
Jam traffic goes from web to the specific lease owner's pod IP. There is no
public bot Service. Changing web uses Recreate to avoid two simulators and
overlapping pools. Expect a brief HTTP interruption and reconnect on web
changes. Bot-only releases preserve web and frontend pod identities.
New assets publish before HTML. The previous bundle and at least 30 days
of retired assets are retained.

Discord assigns a separate voice WebSocket on each join or move. The bot
needs outbound TCP 443, 2053, 2083, 2087, 2096 and 8443 to public endpoints
before UDP audio can start. The alternate ports belong only in the bot's
egress policy. No incoming TCP port needs opening. If joins intermittently
time out, check the installed `discord-voice` NetworkPolicy and compare
the bot's outgoing TCP connection states during successful and failed joins.

Keep one preview slot and the Phase 4 allowance of 62. With 100 connections,
three reserved and 20 held back, 77 remain (127 once production preparation
raises the limit to 150). Production reserves 29, one preview 12, staging web
16 and each staging bot five. Four staging bots reach 77. Wait for a drain
before adding another. The standby web adds 12
only after the legacy bot exits, for 74 total. Avoid overlapping production
builds and drains with this exercise. The staging bot requests 200m CPU
and 256 MiB, with no CPU limit and a 768 MiB memory limit. The namespace
allows 12 pods, two requested cores and 6 GiB of memory limits.

**Temporary production path.** A version bump still requires full CI,
the advisory gate, the exact verified staging SHA and the main tip. Under
k3s, auto-tag dispatches [Deploy release](../../../.github/workflows/deploy-release.yml)
with `promoted=false`. This repeats full CI and runs `release-ci`. The host
can reuse an exact bundle or build the validated tag. Retain the production
release manifest and the staging image record separately. They share a
source revision and can have different binaries. Check headroom before a
bump and defer heavy builds while recording. Systemd staging continues to
prepare and require a bundle with `promoted=true`. A failed promotion never
selects the other path automatically. The [Phase 6 switch](../production/README.md) retires this temporary path
when production moves to k3s. For a release build, staging records a digest
of the paired production candidate. Once production owns the cluster path,
staging and previews count live services under the same PostgreSQL admission
lock. Restore production ownership to systemd before a staging engine fallback.

## Recovery

Set `STAGING_RUNTIME=paused` and wait for in-flight work. Check the run
summary and the private `/var/lib/sakiot-k3s-staging` state before retrying.
The helper keeps `pending` separate from the `verified` record pointer.
The public check and GHCR publication must also succeed before auto-tag.
If only publication failed, **verify** republishes the current record.
Do not blindly repeat rollback as it can change which release is active.

- **rollback** restores the last verified set after a failed rollout,
  otherwise its predecessor. It reapplies the Deployments saved in that record
  with their retained immutable configuration Secrets, whatever the installed
  renderer. Records from before Deployments were saved still need the renderer
  that made them. Migrations applied since must all be listed in the reviewed
  [expansions](../production/README.md#normal-releases-and-recovery). A stopped
  collector does not block it. Recheck with
  **verify** before resuming k3s. Retry a pending deployment with the same
  catalog and configuration. If an applied migration blocks rollback, fix
  forward with a reviewed CI push targeting the exact new ledger. Investigate
  failed or partial SQLx entries separately.
- **fallback** is for a quiet window with the saved legacy release, schema,
  bot address and nginx file intact. It checks admission of the old bot,
  stops the k3s simulator before restoring the legacy web, checks its health,
  switches and verifies the saved route, then drains remaining k3s workloads.
  A short web interruption is possible. Check public routing and both units
  before returning the variable to `systemd`. Leave the marker in place
  on any failure. Never force-delete a recording pod or clear the marker
  to bypass a failed handoff.
- GHCR `sakiot-staging-releases` stores `/manifest.json` under the digest in
  the summary and tags `record-<sha256>`, `run-<id>-<attempt>` and `verified`.
  The record hash is the SHA-256 of the exact file bytes. Follow `previous`
  for history. Retain referenced component digests, source and renderer,
  and securely back up the host state, HMAC key and corresponding versioned
  configuration separately. The record contains references only. Restore
  those backups and verify digests before resuming after loss of a node.
  Keep registry cleanup off until all protected references are accounted for.

## Single-operator checks

Run `ops/tests/run.sh` and `cargo test --locked -p sakiot-deploy`. The
workflow tests mock GitHub, git and SSH, including both production dispatch
modes. The Rust command-log tests cover first deployment without a bundle,
backup and rollback. On a trusted local Docker machine, pass the downloaded
`verified-candidates/catalog.json` to the disposable rehearsal.

```sh
python3 -Bu ops/tests/rehearse-k3s-staging.py /path/to/catalog.json
```

It creates a privileged temporary k3s node with no published ports, ephemeral
PostgreSQL and nginx. It uses the verified web, frontend and SQLx images.
A stand-in models bot heartbeats, leases and shutdown. Host unit operations
and the nginx link switch are simulated. This does not exercise Discord.

For real evidence use the [speaker harness](../../sakiot-speakers/README.md).
One muted person must stay in the dedicated staging channel. Compare the
same continuous test signal with and without a rollout. Keep the evidence
private. Run the lease sampler on the host for the duration of each test.
Afterwards query metrics for the elapsed seconds and check the finalized
test track on a machine with ffmpeg.

```sh
sudo -u postgres bash ops/k8s/staging/observe.sh leases
ops/k8s/staging/observe.sh metrics 900
ops/k8s/staging/observe.sh audio /path/to/speaker.ogg
```

The lease columns are timestamp, release, process instance, state,
admission, heartbeat age, lease count, oldest lease age and a fingerprint of
the guild and start time set. Keep one owner through two bot changes and
a web update. Test a jam, stamp, playlist progress and realtime reconnect,
then leave and check finalization, playback, mixes and drainer exit.
Start a new call to check replacement admission. Compare per-process packet
drops, queue depth and decryption failures against the control. Missing
series are unknown. Decoded silence can include natural quiet and padding.
Inspect the packet timeline and control signal before attributing a gap.
See the [Songbird diagnostics and staging baseline](../../../vendor/README.md#receive-diagnostics)
for the meaning of each receive event and how to compare recordings.
