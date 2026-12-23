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
- **Previews don't go back.** They run on k3s only, and keep doing so while
  production is on systemd.

## Retiring it

After two successful releases on k3s, a rollback drill and 30 days without the
fallback (22 January 2027 at the earliest), remove:

- in the repository: `ops/sakiot-deploy`, the scripts only it uses
  (`ops/deploy`, `ops/git-askpass.sh`, `ops/frontend-publish.sh`,
  `ops/systemctl-wrapper`), the web and bot units and the slice in
  `ops/systemd`, the systemd jobs in the staging, release and rollback
  workflows, the systemd verbs in `ops/ssh/forced-command`, the **cutover** and
  **fallback** actions of both deploy helpers, and this file;
- on the server: `/srv/sakiot`, `/srv/sakiot-staging`, `/var/cache/sakiot`,
  `/var/cache/sakiot-staging`, the web and bot units, the original nginx sites
  and the two docroots.

**k3s keeps using some of what this file describes. Never remove:**

- `/etc/sakiot`, and `data` and `backups` in `/var/lib/sakiot` and
  `/var/lib/sakiot-staging`: the settings, keys, recordings and dumps;
- `deploy/deploy.lock` in those two directories, `/etc/sakiot/staging-shadow.lock`
  and `/var/lib/sakiot-staging-shadow/web-pool.env`, which the deploy helpers
  and the SSH entry point open, until they are changed not to;
- the backup and restore-test units and timers.

Two things outside this file still use the old layout: `cargo dev fixtures`
runs `/srv/sakiot*/current/web/web_server`
([config.rs](sakiot-dev/src/config.rs)), and bot images up to 1.17 read the
`*_RELEASE` Discord settings.

## Environments

| | production | staging |
|---|---|---|
| deploys on | strict `vX.Y.Z` tag | push to `main` |
| host | `patrykstyla.com` | `staging.patrykstyla.com` |
| web port | 8900 | 8901 |
| Discord bot | RELEASE bot | DEBUG bot |
| login | Discord OAuth | Discord OAuth or dev login |
| runtime user | `sakiot` | `sakiot-staging` |
| database / role | `sakiot_rouvas` / `sakiot` | `sakiot_staging` / `sakiot_staging` |
| env file | `/etc/sakiot/production.env` | `/etc/sakiot/staging.env` |
| web unit | `sakiot-web.service` | `sakiot-staging-web.service` |
| bot unit | `sakiot-fbi-agent@<release>` | `sakiot-staging-fbi-agent@<release>` |
| data | `/var/lib/sakiot/data` | `/var/lib/sakiot-staging/data` |
| releases | `/srv/sakiot` | `/srv/sakiot-staging` |
| cache | `/var/cache/sakiot` | `/var/cache/sakiot-staging` |
| frontend docroot | `/var/www/patrykstyla.com` | `/var/www/staging.patrykstyla.com` |

Both share the Cargo target directory, `/var/cache/sakiot/promotions` and the
SQLx test master database. The same `ops/sakiot-deploy` binary serves both,
driven by the env file plus `SAKIOT_WEB_UNIT` and `SAKIOT_BOT_UNIT_PREFIX`.

## Production priority

As a safeguard, production's web server and bot run in `sakiot.slice`, with a
CPU weight of 1000 against the default 100 of `system.slice` (staging's
units) and `user.slice` (deploy builds and SSH sessions). While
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
in `ops/sakiot-deploy/`. It takes an exclusive `deploy.lock` per target, so
the two deploy concurrently, and a second lock serializes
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
`sudo -u sakiot /usr/local/lib/sakiot-deploy/bin/sakiot-deploy status {production|staging}`.

The systemd workflows send their job-scoped,
read-only `GITHUB_TOKEN` over SSH stdin; it authenticates a Git protocol v2
fetch through an ephemeral askpass file and is deleted when the fetch ends.

## Staging

Staging reuses the production engine through `ops/deploy stage <sha>`: it
builds, migrates `sakiot_staging`, performs the same drain-aware bot handoff
and health-gated web cutover, and prunes old staging releases.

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
