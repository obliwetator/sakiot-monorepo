# Branch previews on k3s

[Deploy preview](../../../.github/workflows/deploy-preview.yml) has deployed
branches to k3s since 2026-12-16 (`PREVIEW_RUNTIME=k3s`). Only one slot runs at a
time. The sections on preparing the host and switching are for setting this up
again.

## What a slot gets

- `preview-<slot>` has one web Deployment with dev login and one static
  frontend. The host terminates TLS for `<slot>.preview.patrykstyla.com`.
  nginx resolves the ClusterIP Services through CoreDNS, forwards the
  realtime upgrade and preserves byte ranges. Only the frontend serves HTML.
- The database and login have the same name, `sakiot_kp_<slot>`, with
  hyphens converted to underscores. The root helper creates them using the
  maintenance database. A Job runs SQLx as the slot login with no automatic
  retries, checks the expected migration checksums and inserts the installed
  [synthetic fixtures](../../../scripts/dev-seed.sql). The fixtures include a
  guild, owner, members, roles and channels. Media starts empty. Updates retain
  slot data. The bot, staging snapshots, B2 keys, Discord credentials, DNS
  credentials and host env files stay out of the workloads. The archive is
  disabled, so these slots never create B2 objects.
- The [Kustomize base](base/kustomization.yaml) sets namespace quotas, service
  accounts, Services, storage and default-deny network policies. Web and the
  migration Job can reach the database gateway. Runtime pods get no Kubernetes
  token. The installed script impersonates the slot deployer for Jobs and
  Deployments. Its privileged bootstrap owns policies, secrets and lifecycle.
- One PVC holds 4 GiB of requested media storage and one requests 1 GiB for
  assets. Local-path requests do **not** cap disk use. The helper requires
  10 GiB free on the k3s filesystem. Monitor actual usage there and on PostgreSQL.
  Each namespace permits six running/pending pods, 500m of CPU requests,
  1.5 cores of limits and 1536 MiB of memory limits. Priority is below default.

## Prepare the host once

Use a reviewed checkout containing the workflow and the matching scripts.
Keep `PREVIEW_RUNTIME` unset. Check the existing k3s guard, namespace policy,
CoreDNS, local-path provisioner and host PostgreSQL 16+ listener first.
The host needs Python 3.10+, kubectl, psql, nginx with HTTP/2, jq, curl and
Certbot with the Cloudflare DNS plugin. On a Debian host with packaged
Certbot, install the plugin with `sudo apt-get install python3-certbot-dns-cloudflare`.

The installer reads the existing root-only `/etc/sakiot/preview-cloudflare.env`
with a zone DNS edit token. On first use it prompts for a GHCR username and a
dedicated classic token with only `read:packages`. Grant that account read
access to the three preview packages. Avoid using a general GitHub CLI token.
The runner publishes `sakiot-preview-web`, `sakiot-preview-frontend` and
`sakiot-preview-migrate` under the repository's GHCR path. Check package
visibility and repository Actions access after first publication. Keep these
packages private and separate from the staging and production candidates.

```sh
# On the VPS, set PUBLIC_IPV4 and ACME_EMAIL to the DNS target and certificate contact.
sudo ops/update-deploy-engine.sh
sudo ops/k8s/preview/install.sh "$PUBLIC_IPV4" "$ACME_EMAIL"
```

The second command creates a low priority class and adds a dedicated include
at the start of pg_hba.conf. It admits preview logins from the pod CIDR to
their own databases with SCRAM and rejects other TCP use of those logins.
It validates the file and reloads PostgreSQL. It leaves connection limits
alone. It creates a DNS-only wildcard A record if absent, refuses a conflicting
record, obtains a wildcard certificate through DNS-01 and installs a separate
nginx config with a syntax check and reload. Existing exact vhosts take
precedence. Verify certificate renewal using the installed Certbot timer.
A failed installation can leave completed steps in place. Fix the reported
step and rerun the installer.

While production runs on k3s, the helper allows exactly one slot, checks the
[shared connection budget](../production/README.md#database-admission) and
replaces the preview's web server with a short outage. The rest of this section
applies only while production is on systemd.

The default in `/etc/sakiot/k3s-preview/slots` is 1. Raise it to 2 or 3 only
after measuring memory, CPU, storage and database headroom. The default
`other-pools` allowance is 62 for two systemd web pools of 20, two listeners,
two composition children with three connections each, the staging test pool
of four and two five-connection bots. Increase it for extra drains, legacy
previews or larger pools. The helper subtracts reserved connections, 20 for
maintenance and spare capacity, and the larger of that allowance and observed
non-preview clients. At 100 with three reserved this leaves 15. Each preview
web process can use 12, so a single slot fits. Web updates use Recreate
with a short preview outage if an additional 12 cannot fit, otherwise a
rolling update. Total planned preview usage is capped at 36. These are
admission calculations. Each database role has its own 24-connection limit.

## Test and switch

1. Keep the existing `preview` GitHub environment and its four SSH secrets.
   In Actions → Deploy preview, choose the reviewed branch, operation
   `deploy` and an unused slot such as `trial-one`. Explicit operations use
   k3s even before the repository switch. Avoid reusing a live systemd
   hostname. The two paths reject slots managed by the other.
2. Check both Services, open the preview over HTTPS and test dev login.
   The slot's generated login secret is in its root-only state file.
   To copy only the login secret locally on the operator's terminal use
   `sudo jq -r .web.DEV_LOGIN_SECRET /var/lib/sakiot-k3s-previews/preview-trial-one`.
   Never upload the state file or paste the secret into an issue or CI log.
3. Dispatch an update with the same branch and slot. For a new commit with
   unchanged frontend inputs, select `rebuild_frontend` to build a distinct
   bundle for the rollback test. Other components still follow their input
   hashes. Check that a frontend
   change keeps the web pod UID and that a tab opened on the prior bundle
   can load old chunks. Exercise the `rollback` and `remove` operations from
   that branch. Remove manually named slots before deleting the branch.
4. After the canary succeeds, drain any legacy previews using their existing
   cleanup workflow. Allow open tabs to finish before retiring a hostname.
   Set the repository Actions variable `PREVIEW_RUNTIME` to `k3s`. Branches
   need the updated workflow. Non-main pushes then use branch-derived slots
   and deletion tears those slots down. A branch fingerprint prevents an
   accidental collision after slugging. All preview workflows share a key,
   so the fingerprint is not authentication between contributors.

```sh
sudo kubectl -n preview-trial-one get deploy,job,pod,svc,pvc,quota
sudo kubectl -n preview-trial-one get events --sort-by=.lastTimestamp
curl -fsS https://trial-one.preview.patrykstyla.com/version.json
```

## Updates and recovery

The [reusable image workflow](../../../.github/workflows/preview-k3s.yml) uses the
last successful branch manifest for the same slot and the Phase 1 input map.
A missing artifact triggers a full preview rebuild. Build jobs have no SSH
or package-write credentials. A separate job publishes images, checks each
digest's revision and uploads `preview-release/release.json`. Retain tags
for current, rolling and rollback releases. The caller's `k3s-operate` job
uses the preview environment and checks all four SSH settings before
connecting. The SSH step sends only fixed
component digests, revisions and migration checksums. Never load a branch's
Kubernetes YAML on the host.

The preview key accepts `preview-k3s-deploy`, `preview-k3s-rollback` and
`preview-k3s-remove` with a slot and SHA-256 of the raw branch name. The
root-owned helper serializes operations, saves pending and verified releases
separately and checks the running digests, web health, frontend revision
and both HTTPS routes before committing a switch. A queue-only health
failure can pass with a ready database and healthy workers. Unchanged
components retain their own revisions. Aggregate product SHA and frontend
SHA can differ.

- **Interruption.** Retry the failed Actions job with the same artifact.
  An active Job is awaited and a completed Job is reused. Inspect failed
  Jobs before retrying. An explicit retry following a terminal failure
  gets a new attempt. Never delete a running migration Job.
- **Failed deployment.** A compatible failed rollout reapplies the prior
  release when its Jobs have finished. The rollback action requires an
  unchanged migration ledger. A schema change or ambiguous pending state
  requires a fix forward or a disposable rebuild. Never reverse SQL.
  If external DNS verification alone fails, correct DNS and rerun the
  verification or explicitly roll back the slot.
- **Retention.** A single writer copies hashed assets before serving new HTML,
  rejects different bytes at the same path, and records supersession after
  success. Collection on subsequent successes protects the current and
  previous bundles and waits seven days after supersession. A rollback
  resets the active bundle's clock. Removing a slot discards its history.
- **Cold recovery.** Recreate a removed slot from the same branch through
  Actions. Rerunning the deploy job with its saved artifact uses the exact
  digests if the branch head still matches. It restores synthetic fixtures.
  Slot-local edits and uploads are disposable. For pull credential rotation,
  replace the root-only `/etc/sakiot/k3s-preview/docker.json` with a Docker
  auth file for `ghcr.io` and redeploy each slot before retiring the old token.
- **Return to systemd.** Pause branch pushes, finish pending operations,
  remove the k3s slots and unset `PREVIEW_RUNTIME`. Dispatch the default
  operation for each desired legacy slot. Their exact nginx entries win.
  The legacy helper retains its own B2 purge and DNS cleanup. The shared
  wildcard, certificate and k3s installer can stay in place for another trial.

## Repeatable checks

`ops/tests/run.sh` includes the phase tests without needing Docker.
For the full rehearsal, download two trusted `verified-candidates` artifacts
with compatible, distinct frontend digests. The first supplies the web and
migration images. On a disposable Linux Docker host with Python, OpenSSL,
and public read access to those digests, run the following from the root.

```sh
python3 -Bu ops/tests/rehearse-k3s-preview.py /path/to/current/catalog.json /path/to/earlier/catalog.json
```

The test starts privileged k3s containers on a fresh Docker network with no
published ports. It substitutes a local PostgreSQL gateway, temporary test
certificate and the public candidate repository for the preview packages.
It exercises two slots, interruption, rollback, removal, a constrained
connection budget and a fresh node with empty storage. Live Cloudflare,
ACME, private package access, GitHub dispatch and resource pressure during
a real recording still require operator verification.
