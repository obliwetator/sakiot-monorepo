#!/usr/bin/env bash
# Only the registry may vary. Docker verifies the same manifest on both paths.
set -euo pipefail
image=postgres:19-alpine@sha256:5ff02674c0b20dbb699e58729e56619dec69c9f3f691f303b629c0326f552c89
if ! docker pull -q "$image" >&2; then
    image="mirror.gcr.io/library/$image"
    docker pull -q "$image" >&2
fi
printf '%s\n' "$image"
