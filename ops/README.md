# Operations

Everything runs on one Debian VPS: production, a staging instance that tracks
`main`, and preview slots for feature branches. Each has its own namespace,
identity, database, data and host name on a single-node k3s cluster.
PostgreSQL, its backups, nginx and the media directories stay on the host.

CI builds the images. A small root-owned helper on the VPS rolls them out, and
GitHub reaches it over SSH as the `sakiot` user, through a forced command.

| To | Read |
|---|---|
| release, roll back or recover production | [production runbook](k8s/production/README.md) |
| deploy, roll back or recover staging | [staging runbook](k8s/staging/README.md) |
| run a branch preview | [preview runbook](k8s/preview/README.md) |
| see what CI builds, and when | [image candidates](images/README.md) |
| go back to systemd | [systemd fallback](SYSTEMD_FALLBACK.md) |

Staging moved to k3s on 2026-12-18 and production on 2026-12-23. The systemd
units, releases and deploy engine are kept, stopped, as the fallback.

## Environments

| | production | staging | preview slot |
|---|---|---|---|
| deploys on | strict `vX.Y.Z` tag | push to `main` | push to any other branch |
| host | `patrykstyla.com` | `staging.patrykstyla.com` | `<slot>.preview.patrykstyla.com` |
| namespace | `sakiot-production` | `sakiot-staging` | `preview-<slot>` |
| Discord bot | RELEASE bot | DEBUG bot | none |
| login | Discord OAuth | Discord OAuth or dev login | dev login only |
| runs as | `sakiot` | `sakiot-staging` | UID 10001 |
| database / role | `sakiot_rouvas` / `sakiot` | `sakiot_staging` / `sakiot_staging` | `sakiot_kp_<slot>` / the same |
| settings | `/etc/sakiot/production.env` | `/etc/sakiot/staging.env` | generated per slot |
| media | `/var/lib/sakiot/data` | `/var/lib/sakiot-staging/data` | a volume, deleted with the slot |
| frontend assets | `/var/lib/sakiot-production-bundles` | `/var/lib/sakiot-staging-bundles` | a volume |
| deploy records | `/var/lib/sakiot-k3s-production` | `/var/lib/sakiot-k3s-staging` | `/var/lib/sakiot-k3s-previews` |
| nginx site | `sakiot-production-k3s.conf` | `staging.patrykstyla.com-k3s` | one wildcard site |

Each namespace runs a `web`, a `bot` (not in previews) and a `frontend`
Deployment with one replica. Media directories are the same ones systemd used.

### Looking at it

```sh
sudo kubectl -n sakiot-production get deploy,pods,jobs
sudo kubectl -n sakiot-production logs deploy/bot --since=1h
sudo kubectl -n sakiot-production describe pod -l app=bot
```

Logs of the app pods are also in Loki, under
`{job="k3s",namespace="sakiot-production"}`, and stay there after a pod is gone.

**Never delete a bot pod or force its deletion.** A pod shown as `Terminating`
is usually an old bot finishing a call, for up to 23 h 30 min. A bot that
crashes comes back in the same pod and takes its call over within seconds.

### Production priority

Production's web server has no hard limit, so run load tests and other heavy
work (benchmarks, bulk fixture imports, manual builds) off-peak, when nobody is
using the bot.

- **Memory.** The production bot is `system-node-critical`: its out-of-memory
  score is -997, so the kernel kills it last, and the kubelet never evicts it.
  It may use at most 1 GiB itself (it normally uses under 50 MB), so a leak
  restarts the bot, which resumes its calls, and spares the rest of the host.
  Production's web server is an ordinary pod and goes among the first. It
  restarts without losing audio.
- **CPU.** Production's bot and web server each request half a core and have no
  limit, so they use whatever is idle. While something saturates the CPU, pods
  share by request, and all pods together outweigh the rest of the host about
  three to one against each of `system.slice` and `user.slice`. The bot has no
  extra weight over the web server; it needs about 0.02 cores.
- **Everything else is capped.** Staging's bot is limited in memory, and
  staging's web server and previews in memory and CPU.
- **Database connections.** PostgreSQL allows 150. Every deploy first checks
  that its pools fit
  ([admission](k8s/production/README.md#database-admission)).

## Release flow

```text
push main ──▶ CI ─────────────▶ deploy-staging.yml ──▶ staging
          └─▶ images.yml ──▶ GHCR ──┘                      │ version bump only
                                                           ▼
          production ◀── deploy-release.yml ◀── tag vX.Y.Z ◀── advisories
```

Pushes that change only Markdown or `LICENSE` skip CI and every deploy. CI runs
each suite affected since the last commit a successful run of the same workflow
verified on that branch (`scripts/ci-baseline.sh`), so a push whose run failed
or was superseded is still covered. It runs everything when no such commit
exists, and for a version bump.

A staging deploy waits for the image build of the same commit, then replaces
only the components whose inputs changed. It refuses to run once `main` has
moved on.

`[workspace.package] version` in the root `Cargo.toml` is the only release
trigger:

1. If the release has a new migration, approve it first
   (see [Migrations](#migrations)).
2. Bump the version (`cargo check` updates `Cargo.lock` with it) and merge to
   `main`. A higher version than the latest release tag makes CI run every
   suite, and the image build also produces the production bot and web server.
   A lower version fails the job, which blocks the staging deploy.
3. Staging deploys the commit, and its record names the exact production images
   built with it.
4. `auto-tag` waits for a clean RustSec check (`advisories`, which calls
   `dependency-advisories.yml`), checks that staging verified this exact commit
   and that it is still the tip of `main`, tags `v<version>` and dispatches
   `deploy-release.yml`. A red check leaves staging deployed and production
   untouched; fix the advisory (update the crate, or ignore it in `deny.toml`
   with a reason) and push, and the next run tags the release, since the version
   is still above the latest tag. The dispatch is needed because a tag pushed
   with the workflow's own `GITHUB_TOKEN` does not trigger the tag-push event.
5. The release run repeats full CI and the advisory check, then sends the image
   digests to the VPS. The helper compares them with staging's record, backs the
   database up if there is a migration, and rolls out the frontend, the web
   server and the bot, each only if it changed. Calls in progress stay with the
   old bot until they end. It records the release only after the health, route
   and metrics checks pass.

Don't push to `main` between the bump and the tag: the commit is no longer the
tip, so it is not tagged. The next push tags the version instead.

**Never `git revert` a version bump.** The version would drop below the latest
tag and block every staging deploy until it rises again. Roll forward with a
new version, and undo a bad release with the rollback workflow.

To tag by hand, run `ops/release v1.2.3 --skip-staging-check` from a clean
`main`. The script's own staging check compares the frontend's commit, which on
k3s is the last one that changed the frontend, so it usually refuses. Nothing is
lost by skipping it: the VPS deploys a tag only if staging has verified the same
commit.

### Migrations

Production applies a migration only if it is listed in
[`expansions.json`](k8s/production/expansions.json), the file name's 14-digit
version against its SHA-384. Old bots finishing calls, a rollback and the
systemd fallback all run on the new schema, so list only changes every older
release still works with: new tables, new nullable columns, new indexes.

```sh
sha384sum sakiot-db/migrations/20270105000000_example.sql
# expansions.json: {"20270105000000": "<that checksum>"}
```

The helper reads its installed copy, so push the change, then refresh it on the
VPS before bumping the version. Without this the release stops before it touches
the database. Staging applies any new migration without the list.

### The deploy helper

`ops/` is installed out of band at `/usr/local/lib/sakiot-deploy`, owned by
root, so neither a push nor a release tag can change what runs as root. After
reviewing changes to `ops/`:

```sh
cd ~/projects/sakiot-monorepo && git pull --ff-only && sudo ops/update-deploy-engine.sh
```

When a push changes the pod templates (`ops/k8s`), its staging deploy fails with
`installed staging templates differ` until the helper is refreshed. Refresh it,
then rerun the failed job. Nothing was changed by the failed one.

### Settings

The helper copies settings from the env file into a Secret for each component.
Each gets only what it needs, by name: `settings()` in
[`production.py`](k8s/production/production.py) and `split_settings()` in
[`staging.py`](k8s/staging/staging.py). To add a setting:

1. Add it to `ops/production.env.example` and `ops/staging.env.example`,
   uncommented if it is required, and to those functions. CI fails if an example
   has a setting that no pod gets and that isn't listed in `HOST_ONLY`.
2. Set it in the env files on the VPS.
3. Push, and refresh the helper.

A deploy stops, before it replaces anything, if a required setting is unset or
empty, and names it. It only warns, as an annotation on the Actions run, about a
setting in the env file that no pod gets: a typo, a leftover, or one missing from
the helper. A staging deploy also warns when `production.env` lacks something the
next release requires. A rollback checks nothing, it brings its own settings.

A **changed** value applies at the next deploy, which restarts only the
components that use it. To apply one without a new commit, rerun the latest
`Deploy staging`, or for production the latest `Deploy release`. The latter works
only while staging is still on that release's commit; after newer pushes to
`main`, production needs a new release.

### Rollback

Run the `Roll back production` workflow from `main` with a previously released
tag. It reapplies the exact pods of that release, including their settings, and
needs neither staging nor monitoring to be healthy. It never reverses migrations,
and refuses if one since then is not in `expansions.json`. Leave
`allow_schema_mismatch` off, k3s rejects it. Only releases made on k3s can be
rolled back to, starting with v2.0.1. Details and the other failure cases are in
the [production runbook](k8s/production/README.md#normal-releases-and-recovery).

## VPS bootstrap

A new host starts on systemd and moves to k3s from there: the cutover helpers
take over from a running systemd instance.

1. Set up the host as described below. When replacing a lost one, restore the
   env files, database and media from their off-server copies now.
2. Install the cluster: `ops/k8s/spike/install.sh`, then `check.sh`. It pins
   k3s and loads the guard that keeps the cluster's ports private.
3. Follow the preview, staging and production runbooks, in that order.
   Each has an `install.sh` that later ones build on.

Install Git, Rust, Bun, `protoc`, OpenSSL development headers, FFmpeg,
PostgreSQL client tools, SQLx CLI, `age`, `rclone`, `rsync`, `sudo`, `flock`,
`jq` and Python 3. `grpcurl` helps with manual bot
diagnostics. The frontend build compiles `sakiot-dsp` to WASM, so the `sakiot`
user also needs the pinned `wasm-bindgen` CLI. Re-run this whenever
`sakiot-dsp/wasm-bindgen-cli-version` changes; `scripts/build-dsp.sh` fails on
a mismatch:

```sh
sudo -u sakiot bash -lc 'cd /path/to/sakiot-monorepo \
  && rustup target add wasm32-unknown-unknown \
  && cargo install wasm-bindgen-cli --version "$(cat sakiot-dsp/wasm-bindgen-cli-version)" --locked'
```

The systemd engine's manual `release` and `staging` verbs, which CI has not
verified, run the Rust tests on the VPS. Give them a dedicated test role and master database, and set
`SAKIOT_TEST_DATABASE_URL` in both runtime env files. Its database name must
end in `_test` and differ from the runtime database:

```sql
CREATE ROLE sakiot_test LOGIN CREATEDB PASSWORD 'replace_me';
CREATE DATABASE sakiot_test OWNER sakiot_test;
```

As root:

```sh
ops/install-production.sh /root/github-deploy-key.pub
$EDITOR /etc/sakiot/production.env
$EDITOR /etc/sakiot/staging.env
sudo -u postgres psql   # roles and databases, below
systemctl enable sakiot-web.service
```

Each environment's role is the only one that may connect to its database. Use
the passwords from each env file's `DATABASE_URL`:

```sql
CREATE ROLE sakiot_staging LOGIN PASSWORD 'replace_me';
CREATE DATABASE sakiot_staging OWNER sakiot_staging;
REVOKE CONNECT, TEMPORARY ON DATABASE sakiot_staging FROM PUBLIC;
REVOKE CONNECT, TEMPORARY ON DATABASE sakiot_rouvas FROM PUBLIC;
GRANT CONNECT, TEMPORARY ON DATABASE sakiot_rouvas TO sakiot;
```

The installer creates the `sakiot` and `sakiot-staging` users, the production
and staging directories, the systemd units, a restricted `authorized_keys`
line, and a root-owned systemd command validator behind narrow sudo rules. Check that the key line contains `restrict` and the forced
command. It also installs the backup scripts under
`/usr/local/lib/sakiot-deploy/backup` and the backup and restore-test timers
(see [Database backups](#database-backups)).

## GitHub

Create `production` and `staging` environments, without required reviewers,
each holding:

- `DEPLOY_HOST`
- `DEPLOY_USER` (`sakiot`)
- `DEPLOY_SSH_KEY`
- `DEPLOY_KNOWN_HOSTS` (a pre-verified host key, not live `ssh-keyscan` output)

Restrict each environment's deployment branches (Settings → Environments →
Deployment branches and tags): `staging` to `main`, and `production` to `main`
(the rollback workflow runs from it) and tags `v*`. On a push, GitHub runs a
branch's own copy of its workflows, so without the restriction any branch could
take these keys.

A third environment, `preview`, holds the same four secrets with a key of its
own, for branch previews. Every key reaches the VPS through the forced command
(`ops/ssh/forced-command`), which accepts a fixed list of verbs: `staging-k3s-*`
and `production-k3s-*` for the deploy key, and `preview-k3s-*` for the preview
key, authorized with `forced-command preview`. The systemd verbs are refused
while k3s owns the environment. Install the preview key with the following command.

```sh
# As root on the VPS, with the preview key's public half:
printf 'restrict,command="/usr/local/lib/sakiot-deploy/ssh/forced-command preview" %s\n' \
  'ssh-ed25519 AAAA... sakiot-preview-deploy' >>/var/lib/sakiot/.ssh/authorized_keys
```

Three repository variables say who owns each environment: `STAGING_RUNTIME`,
`PRODUCTION_RUNTIME` and `PREVIEW_RUNTIME`, all `k3s`. For the first two, unset
means `systemd` and `paused` blocks deploys during a handoff. Previews run only
on k3s, and any other value pauses the automatic ones. Changing one never moves
anything by itself.

The images are public, like the repository, so nothing secret may enter a build.
The VPS pulls them with its own read-only GHCR credential.
Keep `permissions.contents` at `read` (only the staging auto-tag job has
write). Protect the owner account with a passkey or 2FA, and never give
pull-request workflows deployment secrets or use `pull_request_target`.

## Staging

Staging runs the same images as production except for two build features: its
bot records other bots, for load tests, and its web server has dev login and the
call simulator. Its web server is replaced rather than rolled, so the site
answers 502 for about 15 seconds when it changes. Live pages recover by
themselves.

- **Bot token.** `staging.env` sets `DISCORD_TOKEN` and `APPLICATION_ID` to
  the DEBUG bot. Don't run a local bot with that token while staging is up:
  Discord allows one gateway connection per token.
- **Migrations without backup.** `SAKIOT_SKIP_DB_BACKUP=1` in `staging.env`
  skips the encrypted pre-migrate backup. Deploys never run the development
  seed; import data with [`cargo dev fixtures`](../docs/local-fixtures.md).
- **Offline builds.** The images build with `SQLX_OFFLINE=true` and the committed
  `.sqlx`, so a stale `.sqlx` fails the build with `no cached data for this
  query`. Run `scripts/sqlx-prepare.sh` and commit it.
- **API origin.** One frontend image serves every environment, built with
  `VITE_API_URL=/api/`, so each serves the frontend and its API from one origin.
  Its `version.json` names the last commit that changed the frontend, not the
  release.
- **Cookies.** Auth cookies are host-only `__Host-sakiot-*` cookies. Never add
  a `Domain` attribute: parent-domain cookies would collide across production,
  staging and preview hosts.
- **Login.** Discord OAuth needs `https://staging.patrykstyla.com` (no trailing
  slash) in `OAUTH_ALLOWED_OPENER_ORIGINS` and the redirect
  `https://staging.patrykstyla.com/api/discord_login` on the debug bot's
  application. Dev login needs the `dev-login` Cargo feature, which the
  staging and preview images have and production's lacks, plus `DEV_ACCOUNT_ID`
  and `DEV_LOGIN_SECRET` in the env file. The frontend shows its button on
  hosts containing `debug`, `dev`, `staging` or `preview` and always prompts
  for the secret, so the secret never reaches the bundle.

## Operators

The bot's operators set each guild's limits, how long its recordings stay and
how many it keeps past that, on `/operator`, reached from their account menu.
Being one is a row in `operators`, per database, which only the server's CLI
changes. On staging, add the account dev login signs in as (`DEV_ACCOUNT_ID`);
on production, your Discord user id:

```sh
sudo kubectl -n sakiot-staging exec deploy/web -c web -- \
  /usr/local/bin/web_server operators add <discord user id>
```

`operators list` and `operators remove <id>` work the same way. Until an
operator sets them, a guild's cap is 0, so nothing can be kept there, and its
retention is 365 days.

## Preview slots

A preview slot runs the web server and frontend for one branch, with no Discord
bot and dev login only. Bot behavior is exercised on staging. Every pushed
branch other than `main` gets one, and deleting the branch removes it. The slot
name is the branch lowercased, with each run of characters outside `[a-z0-9]`
replaced by `-`, trimmed and cut to 32 characters (`feature/Clip-Editor v2` →
`feature-clip-editor-v2`).

Only one slot runs at a time, to leave database connections for production: a
second branch's deploy fails until the first slot is removed. The
[preview runbook](k8s/preview/README.md) covers operation and recovery.

## nginx and realtime

Host nginx terminates TLS and proxies to the cluster: `/api/` to the web Service
and everything else to the frontend Service, which it finds through the
cluster's DNS at `10.43.0.10`. If CoreDNS is down, so are the sites. The sites
are [production](k8s/production/nginx.conf), [staging](k8s/staging/nginx.conf)
and [previews](k8s/preview/nginx.conf).

The cutover copied each site into `/etc/nginx/sites-available`, and no deploy
touches that copy. After changing one in the repository and refreshing the
helper, install it by hand:

```sh
sudo install -m 0644 /usr/local/lib/sakiot-deploy/k8s/production/nginx.conf \
  /etc/nginx/sites-available/sakiot-production-k3s.conf
sudo nginx -t && sudo systemctl reload nginx
```

Certbot renews the certificates through the same sites. After changing one,
check with `sudo certbot renew --dry-run`.

The realtime socket has its own location, which passes the WebSocket upgrade on.
The frontend image sets the page's security headers
([its nginx.conf](images/nginx.conf)). The CSP's `connect-src` must allow
`wss:`; check with `curl -sI https://<host>/ | grep -i content-security-policy`.
The server accepts the socket only from the exact origins in
`CORS_ALLOWED_ORIGIN` and `OAUTH_ALLOWED_OPENER_ORIGINS`. Without the location
or the CSP, dashboards fall back to polling. After a change, the network panel
should show `/api/realtime` as `101 Switching Protocols`, and
`realtime_listener_connected` should be 1.

Watch `pg_notification_queue_usage` (alert well below 1: a full NOTIFY queue
fails every notifying commit, recordings included), `realtime_resyncs` and
`realtime_queue_overflows`.

## Environment isolation

Staging and preview slots run code production has not shipped, and previews
are reachable by anyone with the URL, so neither may reach production.

- **Settings.** The env files and the backup key are `root:sakiot`. No pod sees
  them: each component gets a Secret with only its own settings, encrypted in
  the cluster's datastore. Preview slots get generated secrets.
- **Builds.** CI builds every image, on GitHub's runners, without deploy
  credentials. The VPS never builds or runs a branch's code outside its slot.
- **Pods.** They run as a non-root user with a read-only root filesystem, no
  capabilities, a system-call filter and no Kubernetes token. Writes work only
  in the data directory and `/tmp`, which holds up to 128 MiB.
- **Network.** Apart from the host's own nginx and health checks, pods accept
  and open only the connections a policy allows. Web servers and bots may reach PostgreSQL, the metrics collector and
  public addresses on port 443, and bots also Discord's voice ports. Only an
  environment's own web server may call its bot. Previews may reach only
  PostgreSQL. On the host, `k3s-guard` keeps the cluster's own ports private.
- **Data.** Each runtime user owns its data directory. The setgid bit keeps new
  files in its group, which `sakiot` joins to import fixtures.
- **Database.** Each role owns its database and `CONNECT` is revoked from
  `PUBLIC`. PostgreSQL also listens on the observability Docker network's
  gateway (`172.18.0.1`, `conf.d/listen.conf`), where pods connect. `pg_hba.conf`
  admits the pod network with one line per role and database, and the Docker
  network for `sakiot_rouvas` only, where Grafana reads as the read-only
  `grafana_ro` role.
- **Internal calls.** The agent's gRPC services and web-server's
  `/internal/fbi-agent/grpc-endpoints` also require the env file's
  `FBI_AGENT_REGISTRY_SECRET`. Give each env file its own value. The agent
  refuses to start without one.

To rotate a role's password, `ALTER ROLE <role> PASSWORD '...'` as `postgres`,
update `DATABASE_URL` and `BACKUP_DATABASE_URL` (and `PGUSER`/`PGPASSWORD` if
set) in the env file, and [apply the setting](#settings) at once: new connections
fail until the pods have the new password.

## Health, alerts and headers

The pods use the first two as probes.

Use `/livez` for restarts. It answers without touching PostgreSQL or the workers.
Use `/readyz` for HTTP routing. The server starts listening after pool and
worker initialization. An exited worker makes it return 503. A shared backlog
or a later database outage leaves the HTTP endpoint available.

Use `/healthz` for operational monitoring. It returns 503 when any of the
following happens.

- PostgreSQL fails to answer within two seconds.
- A media, composition, archive or recording-deletion worker exits.
- A media, composition or permanent-deletion lease stays expired for two minutes.
- The oldest due queued job, or due archive work when B2 is enabled, is over
  an hour old. Scheduled retries count only from their retry time.

The deploy helper and image smoke check read the response body even on a 503.
They require the expected web release ID, a ready database and an empty
`failed_workers` list. A queue-only 503 with a queue snapshot can pass so a
corrective deployment can proceed. The `web_server_ready` gauge continues to
report aggregate operational health.

A missing or conflicted archive object, or a permanent deletion that has
exhausted its retries, is reported without making the instance unready: the
failed job keeps its row, error and stage, and requesting permanent deletion
again requeues it. Paused deletion jobs wait for operator review. The
response lists `failed_workers` and `queues`; read it before restarting.

The web process records OTLP gauges every 30 seconds: `web_server_ready`,
`media_worker_failed`, and per queue `media_queue_queued_jobs`,
`media_queue_active_processes` and `media_queue_oldest_age_seconds` (the
deletion queue is labelled `recording_deletion`), and
`recording_deletion_failed_jobs`. Alert on `web_server_ready == 0`,
`media_worker_failed > 0`, `recording_deletion_failed_jobs > 0`, or queue age
approaching the readiness threshold.

The API sets CSP, HSTS, frame, MIME, referrer and permissions headers on every
response, including errors, OAuth, media and CORS preflights. The OAuth
callback uses a single-use script nonce, and Scalar's CDN exception is limited
to `/scalar`, which is served only with `SAKIOT_API_DOCS=true` (keep it off on
deployed instances). Static SPA responses get their headers from the frontend image; never apply that CSP to `/api/`, where it would
block the OAuth nonce script.

## Database backups

Production backups run as `sakiot` into `/var/lib/sakiot/backups` and are
copied to B2. Configure `BACKUP_DATABASE_URL`, `BACKUP_DIR`, `AGE_RECIPIENT`
and `AGE_KEY_FILE` in `production.env`, and install the existing age private
key at `/etc/sakiot/age-key.txt` as `root:sakiot`, mode `0640`; the installer
never generates or replaces keys. Enable the timers once configured:

```sh
systemctl enable --now sakiot-db-backup-hourly.timer \
  sakiot-db-backup-nightly.timer sakiot-db-restore-test.timer
systemctl list-timers 'sakiot-db-*'
journalctl -u 'sakiot-db-backup@*' -u sakiot-db-restore-test.service
```

What the scripts do, and how to restore, is in
[`sakiot-db/ops/backup/README.md`](../sakiot-db/ops/backup/README.md). The
media archive has its own [runbook](B2_MEDIA_ARCHIVE.md).

## Runtime state

```text
/etc/sakiot/production.env, staging.env       settings
/etc/sakiot/{production,staging}-k3s.active   k3s owns the environment
/var/lib/sakiot/data                          production media
/var/lib/sakiot/backups                       database dumps
/var/lib/sakiot-k3s-production                deploy records and the config key
/var/lib/sakiot-production-bundles            frontend assets, kept 30 days
```

Staging has the same with its own names. The files in `/var/lib/sakiot-k3s-*`
record every release and are what a rollback reads, so keep an encrypted copy
off the server. GHCR holds the same records without the key
(`sakiot-production-releases` and `sakiot-staging-releases`). Never edit them or
remove a marker by hand.
