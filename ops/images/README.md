# CI image candidates

[Build image candidates](../../.github/workflows/images.yml) runs independently on
`main`. It publishes a pair of **tested image sets** to GHCR. The existing
staging, preview, release, rollback and tagging workflows keep control of every
live deployment. The [Phase 5 staging path](../k8s/staging/README.md) requires
this workflow to succeed on the exact push to main. The build has no VPS
credentials or Kubernetes access.

## What gets built

| Image | Staging | Production | Runtime |
|---|---|---|---|
| `sakiot-bot` | `loadtest` | No optional features | `fbi_agent` |
| `sakiot-web` | `dev-login` including load tests | No optional features | `web_server`, ffmpeg and ffprobe on port 8900 |
| `sakiot-frontend` | One shared digest | Same digest on promotion | nginx on port 8080 with a same-origin `/api/` bundle |
| `sakiot-migrate` | One shared digest | Same digest on promotion | SQLx CLI and migrations only |

The images target Linux amd64 and run as UID and GID 10001. Give them a
writable `/tmp` and the services a writable `/data`. Route `/api/` and the
realtime socket to web at the ingress. The frontend serves only static files.
Hashed assets are immutable, missing assets return 404 and other responses use
`no-store`. Retaining assets across deployments belongs to the serving phase.

The first run builds all six variants. Later runs compare hashes of tracked
inputs with the last **verified candidate** for each environment. A failed or
skipped run cannot become a baseline. Staging tracks main. Production changes
on a workspace version change or a manual full rebuild. A release reuses the
tested frontend and migration digests and compares the two production services
with their own prior inputs. Unchanged entries preserve their build SHA, run,
input hash and digest even when the product version changes.

A frontend-only patch builds the frontend, including its Rust DSP for WASM.
A shared DSP source change also selects web. A migration-only patch builds the
SQLx runner. An unknown top-level input selects all components in scope.
Update the [input map](catalog.py), [context allowlist](../../.dockerignore)
and [regression tests](test_catalog.py) together when adding build inputs.
Keep the Rust image aligned with `rust-toolchain.toml`, update base tags and
digests together, and refresh the Debian build package pins if superseded.

## Verification and recovery

Use private packages under `ghcr.io/<owner>/<repository>`. Give this repository's
Actions workflow package read and write access. It uses the built-in token.
Check package visibility and access on first use, especially if packages already
exist. See [GitHub's registry guide](https://docs.github.com/en/packages/working-with-a-github-packages-registry/working-with-the-container-registry).

Build workers push unique per-run tags and return the digest directly from
BuildKit. Uploads go through `push.sh`, which repeats one up to three times when
GHCR loses a layer (`unknown blob`). A fresh verification runner pulls **every referenced digest**,
including reused images. It checks labels, creates an isolated PostgreSQL
instance, migrates a separate empty database per environment twice, and checks
every SQLx SHA-384 checksum. It checks web liveness, database and worker health,
dev-route behavior, media tools, SPA fallback, cache headers and the frontend's
own revision. The bot must register, fail on missing Discord configuration and
record a clean stop. This exercises startup without joining Discord.

The verified catalog is a scratch OCI image containing `/catalog.json`.
The workflow summary gives its immutable `sakiot-candidates@sha256:…` reference.
The `verified` tag locates the latest successful baseline. Use the recorded
digest to recover a particular run. A normal update links its predecessor by
digest. A manual dispatch with **rebuild** starts a new chain and rebuilds
everything, for example if the first GHCR read is denied or an old image has
been lost. Correct package access before retrying. Failed verification leaves
the last verified pointer in place.

Keep all run tags and catalog versions. Phase 1 performs **no registry deletion**.
The `pins.txt` artifact lists the component digests in that catalog. Combine
the catalogs for every active, pending, draining, preview, recovery and rollback
set before considering any future cleanup. Retain their catalog images too.
A single latest pin list or age cutoff would discard still-needed versions.
Deployment state, configuration references, database compatibility approval
and actual rollback selection belong to later phases.

## Reproduce from the repository root

Run the selection tests with Python 3.11 or newer. Planning reads the tracked
tree and does not need registry credentials.

```sh
ops/tests/images_test.sh
python3 -B ops/images/catalog.py plan ghcr.io/owner/repo | jq '.builds'
```

On a clean Linux Docker host with Bash, Buildx, jq and curl, sign in to the
private registry for reads. Set `catalog` to the full immutable reference from
a successful workflow summary. These commands fetch it without running the
catalog image, calculate the next build set and smoke-test the recorded images
against disposable databases. The test needs no application environment files.

```sh
work=$(mktemp -d)
docker pull "$catalog"
id=$(docker create "$catalog" /catalog.json)
docker cp "$id:/catalog.json" "$work/previous.json"
docker rm "$id"
printf '%s\n' "$catalog" >"$work/previous.ref"
python3 -B ops/images/catalog.py plan "${catalog%/sakiot-candidates@*}" --previous "$work/previous.json" | jq '.builds'
python3 -B ops/images/catalog.py pins "$work/previous.json"
ops/images/smoke.sh "$work/previous.json"
```
