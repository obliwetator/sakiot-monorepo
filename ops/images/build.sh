#!/usr/bin/env bash
# Build one planned variant. Tags are for inspection only. Pass BuildKit's
# actual pushed digest to the verifier, without looking the tag up later.
set -euo pipefail
key="${1:?expected variant}"
directory="${2:?expected plan directory}"
tag="${3:?expected unique run tag}"
case "$key" in
    bot-staging|bot-production|web-staging|web-production)
        file=services
        options=(--target "${key%-*}" --build-arg "VARIANT=${key#*-}")
        ;;
    frontend|migrate) file="$key"; options=() ;;
    *) echo "Unknown image $key" >&2; exit 1 ;;
esac

component=$(jq -ec --arg key "$key" '
    select(.builds | index($key)) | [.environments[].components[]
    | select(.variant == $key and .digest == null)][0]' "$directory/plan.json")
repo=$(jq -er .repository <<<"$component")
revision=$(jq -er .revision <<<"$component")
[[ "$revision" == "$(git rev-parse HEAD)" ]]
if [[ "$key" == frontend ]]; then options+=(--build-arg "REVISION=$revision"); fi

ops/images/push.sh docker buildx build --platform linux/amd64 --push --provenance=false \
    -f "ops/images/$file.Dockerfile" "${options[@]}" \
    --label "org.opencontainers.image.revision=$revision" \
    --label "org.opencontainers.image.source=https://github.com/${GITHUB_REPOSITORY}" \
    --label "io.sakiot.variant=$key" --tag "$repo:$key-$tag" \
    --metadata-file "$directory/$key.json" .
jq -er '."containerimage.digest" | select(test("^sha256:[0-9a-f]{64}$"))' \
    "$directory/$key.json" >"$directory/$key.digest"
