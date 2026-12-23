#!/usr/bin/env bash
# Store the complete pair of candidates together. A scratch image makes the
# JSON recoverable by digest using just Docker, even after CI artifacts expire.
set -euo pipefail
repo="${2:?expected registry prefix}/sakiot-candidates"
directory="${3:?expected working directory}"
case "${1:-}" in
    read)
        if ! docker pull -q "$repo:verified" >"$directory/pull.log" 2>&1; then
            cat "$directory/pull.log" >&2
            if grep -Eqi 'manifest unknown|manifest_unknown|: not found|name unknown' "$directory/pull.log"; then
                echo "::notice::First build. No verified catalog yet." >&2
                exit 0
            fi
            exit 1
        fi
        # Resolve once, then keep a durable link to the prior catalog.
        ref=$(docker image inspect "$repo:verified" | jq -er --arg repo "$repo" \
            '.[0].RepoDigests[] | select(startswith($repo + "@sha256:"))')
        echo "$ref" >"$directory/previous.ref"
        id=$(docker create "$ref" /catalog.json)
        trap 'docker rm "$id" >/dev/null' EXIT
        docker cp "$id:/catalog.json" "$directory/previous.json"
        jq -e '.format == 1' "$directory/previous.json" >/dev/null
        ;;
    publish)
        tag="${4:?expected unique run tag}"
        # A file rather than stdin, so that a repeated upload can read it again.
        printf 'FROM scratch\nCOPY catalog.json /catalog.json\n' >"$directory/catalog.Dockerfile"
        ops/images/push.sh docker buildx build --platform linux/amd64 --push --provenance=false \
            --label "org.opencontainers.image.source=https://github.com/${GITHUB_REPOSITORY}" \
            --label "org.opencontainers.image.revision=$(git rev-parse HEAD)" \
            --tag "$repo:$tag" --tag "$repo:verified" \
            --metadata-file "$directory/published.json" \
            -f "$directory/catalog.Dockerfile" "$directory"
        digest=$(jq -er '."containerimage.digest"' "$directory/published.json")
        echo "Verified candidate catalog: $repo@$digest"
        ;;
    *) exit 2 ;;
esac
