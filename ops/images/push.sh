#!/usr/bin/env bash
# Run a build that uploads to GHCR, up to three times while the registry
# reports "unknown blob". That error is transient and on their side. BuildKit
# keeps the finished layers, so a repeat only uploads. Anything else fails at
# once. The command must not read stdin, a repeat would find it empty.
set -euo pipefail
log=$(mktemp)
trap 'rm -f "$log"' EXIT
for attempt in 1 2 3; do
    code=0
    "$@" </dev/null 2>&1 | tee "$log" >&2 || code=$?
    # BuildKit ends with the error, so a build log that mentions it earlier
    # does not count.
    if [[ $code == 0 || $attempt == 3 ]] || ! tail -n 3 "$log" | grep -qi 'unknown blob'; then
        exit "$code"
    fi
    echo "::warning::GHCR lost a layer upload, attempt $attempt of 3. Uploading again."
    sleep "$((attempt * 5))"
done
