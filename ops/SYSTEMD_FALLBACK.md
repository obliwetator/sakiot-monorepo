# The systemd fallback

Production ran this way until 2026-12-23 and staging until 2026-12-18. Both now
run on k3s ([operations](README.md)). The units, releases and engine described
here are kept, stopped and disabled, so that either can go back. Nothing here
applies while k3s owns an environment: the forced command refuses the old verbs.

- **Going back.** Follow the **fallback** step of the
  [production](k8s/production/README.md#normal-releases-and-recovery) or
  [staging](k8s/staging/README.md#recovery) runbook, then set
  `PRODUCTION_RUNTIME` or `STAGING_RUNTIME` to `systemd`. Production first:
  staging can't leave k3s while production depends on it.
- **What must stay.** `/srv/sakiot`, `/srv/sakiot-staging`, the units in
  `/etc/systemd/system`, the original nginx sites in `sites-available`, the
  docroots under `/var/www`, `/var/lib/sakiot/deploy`,
  `/var/lib/sakiot-staging/deploy` and the build cache.
- **Retiring it.** After two successful releases on k3s, a rollback drill and 30
  days without the fallback, remove this file with everything it describes. Two
  things outside it still use the old layout: `cargo dev fixtures` runs
  `/srv/sakiot*/current/web/web_server`
  ([config.rs](sakiot-dev/src/config.rs)), and bot images up to 1.17 read the
  `*_RELEASE` Discord settings.

## Environments

| | production | staging | preview slot |
|---|---|---|---|
| deploys on | strict `vX.Y.Z` tag | push to `main` | push to any other branch |
| host | `patrykstyla.com` | `staging.patrykstyla.com` | `<slot>.preview.patrykstyla.com` |
| web port | 8900 | 8901 | `8903 + hash(slot)` |
| Discord bot | RELEASE bot | DEBUG bot | none |
| login | Discord OAuth | Discord OAuth or dev login | dev login only |
| runtime user | `sakiot` | `sakiot-staging` | `sakiot-preview` (shared) |
| database / role | `sakiot_rouvas` / `sakiot` | `sakiot_staging` / `sakiot_staging` | `sakiot_preview_<slot>` / `sakiot_slot` (shared) |
| env file | `/etc/sakiot/production.env` | `/etc/sakiot/staging.env` | `/etc/sakiot/preview.env` (shared) |
| web unit | `sakiot-web.service` | `sakiot-staging-web.service` | `sakiot-preview-<slot>-web.service` |
| bot unit | `sakiot-fbi-agent@<release>` | `sakiot-staging-fbi-agent@<release>` | none |
| data | `/var/lib/sakiot/data` | `/var/lib/sakiot-staging/data` | `/var/lib/sakiot-preview-<slot>/data` |
| releases | `/srv/sakiot` | `/srv/sakiot-staging` | `/srv/sakiot-preview-<slot>` |
| cache | `/var/cache/sakiot` | `/var/cache/sakiot-staging` | `/var/cache/sakiot-preview-<slot>` |
| frontend docroot | `/var/www/patrykstyla.com` | `/var/www/staging.patrykstyla.com` | `/var/www/<slot>.preview.patrykstyla.com` |

Production and staging share the Cargo target directory and
`/var/cache/sakiot/promotions`; every instance shares the SQLx test master
database. Previews build nothing on the VPS (see [Preview slots](#preview-slots)). The same `ops/sakiot-deploy` binary serves
every target, driven by the env file plus `SAKIOT_WEB_UNIT` and
`SAKIOT_BOT_UNIT_PREFIX`.

## Production priority

As a safeguard, production's web server and bot run in `sakiot.slice`, with a
CPU weight of 1000 against the default 100 of `system.slice` (staging and
preview units) and `user.slice` (deploy builds and SSH sessions). While
something saturates the CPU, production keeps about 1000/1200 of it; on an
idle machine the weights change nothing. Inside the slice the bot has a weight
of 1000 against the web server's default 100, so when both are busy the bot,
which loses audio if a voice tick is starved, gets about ten times the web
server's share. The web server still uses every core the bot leaves idle. Their `OOMScoreAdjust=-500` makes the
kernel kill something else first if memory runs out. The slice's `IOWeight`
only works with the BFQ I/O scheduler
(`cat /sys/block/<disk>/queue/scheduler`), so disk I/O has no priority on most
VPS disks.

Unit files reach `/etc/systemd/system` only through
`ops/install-production.sh`, which is safe to re-run, or by hand:

```sh
install -m 0644 ops/systemd/sakiot.slice ops/systemd/sakiot-web.service \
  'ops/systemd/sakiot-fbi-agent@.service' /etc/systemd/system/
systemctl daemon-reload
```

A running service moves into the slice when it next starts: the web server on
its next deploy or `systemctl restart sakiot-web`, the bot when a release
starts a new instance. Check with
`systemctl show sakiot-web.service -p Slice -p OOMScoreAdjust`,
`systemctl show 'sakiot-fbi-agent@*' -p CPUWeight` and
`systemd-cgls /sakiot.slice`.

## Release flow

```text
push main ──▶ CI ──▶ deploy-staging.yml ──▶ ssh "staging-ci <sha> [prepare vX.Y.Z]"
          ──▶ ops/deploy stage-ci ──▶ build ▸ migrate ▸ bot + web handoff ▸ frontend
```

Pushes that change only Markdown or `LICENSE` skip CI and every deploy. CI runs
each suite affected since the last commit a successful run of the same workflow
verified on that branch (`scripts/ci-baseline.sh`), so a push whose run failed
or was superseded is still covered. It runs everything when no such commit
exists, and for a version bump.

`[workspace.package] version` in the root `Cargo.toml` is the only release
trigger:

1. Bump the version in a PR (`cargo check` updates `Cargo.lock` with it).
2. Merge to `main`. The `release-candidate` job compares the version with the
   latest release tag. A higher version makes CI run every suite and makes the
   staging deploy also build production bot, web and frontend variants, hash
   them, and publish them under `/var/cache/sakiot/promotions` once staging is
   healthy. A lower version fails the job, which blocks the staging deploy.
3. `auto-tag` waits for a clean RustSec check (`advisories`, which calls
   `dependency-advisories.yml`), checks that staging serves this exact commit,
   tags `v<version>`, and dispatches `deploy-release.yml` on the tag. A red
   check leaves staging deployed and production untouched; fix the advisory
   (update the crate, or ignore it in `deny.toml` with a reason) and push, and
   the next run tags the release, since the version is still above the latest
   tag. The dispatch is needed
   because a tag pushed with the workflow's own `GITHUB_TOKEN` does not trigger
   the tag-push event; no personal access token is involved.
4. The release run requires the promotion for that exact tag and SHA,
   re-verifies every digest, takes an encrypted backup, migrates, deploys the
   changed components and records a manifest only after health checks pass. A
   missing or modified promotion fails before migrations or service changes.

**Never `git revert` a version bump.** The version would drop below the latest
tag and block every staging deploy until it rises again. Roll forward with a
new version, and undo a bad release with the rollback workflow.

The manual fallback validates the tree, branch, sync state, semver, tag
uniqueness, and that staging serves the commit (`--skip-staging-check` only
when justified):

```sh
ops/release v1.2.3
```

A raw `git tag -a v1.2.3 && git push origin v1.2.3` also works, without those
checks; it runs full CI and builds on the VPS when no promotion exists. Only
strict `vX.Y.Z` tags deploy: `v1.23` or `v1.2.3-rc1` fail input validation
before the SSH step. The deployer also rejects moved or previously successful
tags, and records documentation-only tags as no-ops.


### Rollback

Run the `Roll back production` workflow with a prior tag. It reuses the
binaries and frontend built for that commit when its release directory still
exists under `/srv/sakiot/releases`, and rebuilds any component it cannot
reuse (`SAKIOT_ROLLBACK_FORCE_REBUILD=1` rebuilds everything). Rollback never
reverses migrations or restores a database, and it refuses when the migration
files differ from production's unless `allow_schema_mismatch` is chosen after a
compatibility review.

## Deploy engine

`ops/deploy`, the forced command's entry point, dispatches to the Rust engine
in `ops/sakiot-deploy/`. It takes an exclusive `deploy.lock` per target or
slot, so different instances deploy concurrently, and a second lock serializes
builds in the shared Cargo target directory.

The engine binary is root-owned at
`/usr/local/lib/sakiot-deploy/bin/sakiot-deploy`, built by the installers from
the checkout and never from a release worktree, so a broken commit cannot
break deploys. The installers stamp the `ops/sakiot-deploy` tree they built in
`/usr/local/lib/sakiot-deploy/engine-src-tree`. A deploy whose commit carries
newer engine changes prints a `WARNING:` and still runs on the installed
engine; refresh it with `sudo ops/update-deploy-engine.sh`.

Before it builds anything, every deploy compares the instance's env file with
`ops/<target>.env.example` at the commit being deployed. Each setting the
example has uncommented must be set, and not empty, or the deploy stops there
with nothing deployed. A commented `# KEY=value` line is optional. A setting
the example doesn't mention at all, which is a typo or a leftover, logs a
`WARNING:`. Since the example is read at the commit, a commit that introduces
a setting can't deploy until the server has it, so add it to the env files
when you merge. A staging deploy also checks `production.env` against the
production example and warns, so a setting the next release needs shows up on
the push rather than at release. A rollback only warns.

The `*-ci` verbs are reachable only after the CI job succeeds, and skip the VPS
test pass. The bash suites for the out-of-band shims (`ops/tests/run.sh`:
forced command, systemctl wrapper, frontend publish) run in CI and on the VPS
through `update-deploy-engine.sh`.

`sakiot-deploy --dry-run {release|rollback|stage} ...` (local only, not
reachable over SSH) runs the env file check, reports component selection and
reuse, then stops before any build, migration or service change. A dry run of
a release that already deployed stops at its tag record, after the env file
check. Check an instance with
`sudo -u sakiot /usr/local/lib/sakiot-deploy/bin/sakiot-deploy status {production|staging|preview <slot>}`.

The systemd workflows send their job-scoped,
read-only `GITHUB_TOKEN` over SSH stdin; it authenticates a Git protocol v2
fetch through an ephemeral askpass file and is deleted when the fetch ends.

## Staging

Staging reuses the production engine through `ops/deploy stage <sha>`: it
builds, migrates `sakiot_staging`, performs the same drain-aware bot handoff
and health-gated web cutover, and prunes old staging releases.

## Preview slots

A preview slot runs the web server and frontend for one branch, with no
Discord bot and dev login only, so several branches can be tested side by side
without touching staging. Bot behavior is exercised on staging.

This path runs while the repository variable `PREVIEW_RUNTIME` is unset. The
normal one is the [preview runbook](k8s/preview/README.md).

### Automatic lifecycle

The `Deploy preview` workflow handles every pushed branch other than `main`
(docs-only pushes excepted). It derives a slot from the branch name,
provisions it if missing (`preview-up`), deploys the commit after CI, and
tears the slot down when the branch is deleted (`preview-remove`). A branch
that exists only locally deploys nothing. Deploys to different slots run in
parallel.

The VPS never builds a branch: its build scripts, proc-macros and package
installs would run as `sakiot`, which can read every environment's secrets.
GitHub's runners build the web server (in a `rust:*-bookworm` container, so its
glibc is no newer than the VPS's) and the frontend, with jobs that hold no
secret. The deploy job uploads both as one tar archive
(`preview-upload <slot> <sha> <sha256>`), which the engine checks against the
digest and keeps in the slot's cache, then deploys it (`preview-ci <slot>
<sha>`): it unpacks only regular files and directories under `web/web_server`
and `frontend/dist/`, migrates the slot's database from the commit's SQL, and
starts the uploaded web server in the slot's sandboxed unit. The frontend's
`VITE_API_URL` is built in CI as `https://<slot>.preview.patrykstyla.com/api/`,
so a `VITE_*` value in `preview.env` no longer reaches previews.

The slot name is the branch lowercased, with each run of characters outside
`[a-z0-9]` replaced by `-`, trimmed and cut to 32 characters
(`feature/Clip-Editor v2` → `feature-clip-editor-v2`). `feature/foo` and
`feature_foo` therefore share a slot, and the later push wins it.

To deploy by hand, run **Actions → Deploy preview** from the branch ("Use
workflow from") and enter the slot. It tests and deploys that branch's head,
provisioning the slot if needed.

### One-time setup

```sh
# As root on the VPS, after any ops/ change:
ops/update-deploy-engine.sh
# The shared env file, created only if absent:
test -e /etc/sakiot/preview.env || install -o root -g sakiot -m 0640 ops/preview.env.example /etc/sakiot/preview.env
$EDITOR /etc/sakiot/preview.env
# The DNS token, readable by root only:
install -o root -g root -m 0600 /dev/null /etc/sakiot/preview-cloudflare.env
$EDITOR /etc/sakiot/preview-cloudflare.env   # CLOUDFLARE_API_TOKEN=...
```

`CLOUDFLARE_API_TOKEN` (Zone:DNS edit) goes in
`/etc/sakiot/preview-cloudflare.env`, never in `preview.env`: every preview web
server loads `preview.env` into its environment, and that token can rewrite
production's records too. `ops/preview-slot.sh` refuses to provision while
`preview.env` still holds it.

In `preview.env`, set the shared credentials once: `DEV_ACCOUNT_ID` and
`DEV_LOGIN_SECRET`, `CERTBOT_EMAIL` for slot certificates, and the JWT,
registry and database secrets. The Discord OAuth
values only have to be non-empty. Everything host-specific (`VITE_API_URL`,
CORS and opener origins) is derived per slot. The media archive is disabled in
the example; enable `SAKIOT_MEDIA_ARCHIVE_ENABLED` when a branch needs it.

### What `ops/preview-slot.sh` does

The workflow runs it as root through a narrow sudo rule
(`ops/sudoers/sakiot-deploy`). It is root-owned and validates the slot name,
so it can only create or remove that slot's resources. Run it by hand to
provision a slot that is not tied to a branch: `ops/preview-slot.sh <slot>`,
and `--remove` to tear it down.

- **DNS.** It creates the `A` record `<slot>.preview.patrykstyla.com` through
  the Cloudflare API. With one wildcard record `*.preview.patrykstyla.com`
  instead, pass `--no-dns`. Certbot issues each slot's certificate over
  HTTP-01 either way.
- **Users and directories.** It creates the `sakiot-preview` user and
  `sakiot_slot` role once, then the slot's data, deploy, cache, release and
  web root directories.
- **Database.** On first creation it copies the staging database and media,
  so staging needs a migrated schema first. Re-provisioning keeps slot-local
  data, and every run seeds the dev-login account.
- **Migrations.** Every deploy applies the branch's pending migrations as
  `sakiot_slot`, without a backup, with `--ignore-missing` because the staging
  copy may hold migrations the branch has not merged. Editing a migration
  after a slot applied it fails the next deploy on its checksum; recreate the
  slot (`preview-remove`, then `preview-up`) or restore the migration.
- **Unit and vhost.** It installs the web unit from the staging template and
  the vhost from `ops/nginx/preview-slot.conf.example`, validates nginx before
  reloading, and runs `certbot --nginx` when `CERTBOT_EMAIL` is set. The vhost
  is rendered once, at provisioning, so re-render older slots after the
  template changes.
- **Removal.** `--remove` deletes the slot's DNS record, certificate, vhost,
  unit, database and local media copies. With a key in the root-only
  `/etc/sakiot/preview-b2-purge.env` (`B2_PURGE_KEY_ID`, `B2_PURGE_KEY_SECRET`),
  it also hides the B2 objects the slot created: keys in the slot's
  `media_objects` that staging's lacks. Retained versions stay recoverable.
  Without the key, the B2 purge is skipped with a warning. Hiding is a write, so
  the key needs no `deleteFiles`: restrict it to the staging bucket with
  `listBuckets,listFiles,readFiles,writeFiles`, as checked 2026-11-07 by
  uploading and hiding a test object with `rclone`.

A `preview-ci` deploy loads the shared `preview.env` and rewrites these tokens
per slot. It writes the resulting port, origins and `DISCORD_REDIRECT_URI` into
the release's `web/service.env`, which the unit reads after the shared file:

| in `preview.env` | per slot |
|---|---|
| `PORT` (8903) | `8903 + hash(slot)` |
| `sakiot_preview` | `sakiot_preview_<slot>` |
| `sakiot-preview` | `sakiot-preview-<slot>` |
| `preview.patrykstyla.com` | `<slot>.preview.patrykstyla.com` |

That rewrite is why the shared role is called `sakiot_slot`: a role name
containing `sakiot_preview` would turn into a per-slot role that does not
exist.

## Sandbox denials

Nothing logs a sandbox denial as such: the forbidden call fails and the
service logs the error like any other. Search the journal for the error texts:

```sh
journalctl -u 'sakiot-*' --since -1d | grep -iE 'denied|not permitted|EACCES|read-only file system'
```

| Error in the log | Cause |
|---|---|
| `Read-only file system (os error 30)` | A write outside the data directory (`ProtectSystem=strict`). |
| `Permission denied (os error 13)` | Another user's file, such as another environment's env file or data, or anything under `/home` (`ProtectHome`). |
| `Operation not permitted (os error 1)` | A system call outside `SystemCallFilter=@system-service`, or a privileged operation. |
| `Address family not supported by protocol` | A socket type outside `RestrictAddressFamilies`. |
| `No such file or directory` for a device | A device outside the minimal `/dev` (`PrivateDevices`). |

PostgreSQL's `permission denied for <object>` matches too, but it is a
database privilege. Rare code paths (archiving, pruning, crash recovery,
unusual ffmpeg inputs) fail only when they first run, so check again a day
after a unit or path changes.

To allow what the service tried, change the unit in `ops/systemd/`: add a
writable path to `ReadWritePaths=`, or better use `StateDirectory=` or
`CacheDirectory=`. Otherwise fix the code. To reproduce, run the command in a
throwaway sandbox with the same settings (add `strace -f` to see the failing
call):

```sh
sudo systemd-run --pty -p User=sakiot -p ProtectSystem=strict \
  -p ReadWritePaths=/var/lib/sakiot/data <command>
systemd-analyze security sakiot-web.service
```

## Runtime state

```text
/etc/sakiot/production.env
/var/lib/sakiot/data
/var/lib/sakiot/deploy
/var/lib/sakiot/backups
/srv/sakiot/releases
/srv/sakiot/current
/var/cache/sakiot
/var/cache/sakiot/promotions
```

Release manifests are at `/srv/sakiot/releases/<release>/manifest.json`, and
`/var/lib/sakiot/deploy/current.manifest` points to the last successful one.
Stopped releases are kept on purpose. Never remove a release directory while
its `sakiot-fbi-agent@...` unit is active or draining.
