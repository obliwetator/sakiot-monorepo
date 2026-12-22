#!/usr/bin/env bash
# Runs on the GitHub runner only. The installed helper owns all host changes.
set -euo pipefail
umask 077
[[ "$GITHUB_SHA" =~ ^[0-9a-f]{40}$ ]]
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
printf '%s\n' "${DEPLOY_SSH_KEY:?}" >"$dir/key"
printf '%s\n' "${DEPLOY_KNOWN_HOSTS:?}" >"$dir/known"
remote() {
    ssh -o BatchMode=yes -o IdentitiesOnly=yes -i "$dir/key" \
        -o StrictHostKeyChecking=yes -o "UserKnownHostsFile=$dir/known" \
        "${DEPLOY_USER:?}@${DEPLOY_HOST:?}" "production-k3s-$1"
}
case "$OPERATION" in
    preflight|cutover|deploy)
        if [[ "$OPERATION" == deploy ]]; then
            [[ "$MODE" == k3s && "$GITHUB_REF" == "refs/tags/$RELEASE_TAG" ]]
        else
            [[ "$MODE" == paused && "$GITHUB_REF" == refs/heads/main ]]
        fi
        [[ "$RELEASE_TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]
        sha=$(git rev-list -n 1 "refs/tags/$RELEASE_TAG")
        [[ "$sha" =~ ^[a-f0-9]{40}$ ]]
        if [[ "$OPERATION" == deploy ]]; then [[ "$sha" == "$GITHUB_SHA" ]]; fi
        remote candidate </dev/null >"$dir/staged"
        id=$(jq -er --arg sha "$sha" 'select(.sha==$sha and .production!=null) | .build' "$dir/staged")
        [[ "$id" =~ ^[0-9]{1,20}$ ]]
        gh api "repos/$GITHUB_REPOSITORY/actions/runs/$id" | jq -e --arg sha "$sha" '
            .event=="push" and .path==".github/workflows/images.yml" and .head_branch=="main"
            and .head_sha==$sha and .conclusion=="success"' >/dev/null
        gh run download "$id" -n verified-candidates -D "$dir/catalog"
        python3 -B ops/k8s/production/release.py "$dir/catalog/catalog.json" "$sha" "$id" "$RELEASE_TAG" >"$dir/request"
        remote "$OPERATION" <"$dir/request" >"$dir/receipt"
        if [[ "$OPERATION" == preflight ]]; then
            jq -e --arg sha "$sha" 'select(.sha==$sha)' "$dir/receipt"
            exit 0
        fi
        jq -e --slurpfile expected "$dir/request" '.release==$expected[0]' "$dir/receipt" >/dev/null
        ;;
    rollback)
        [[ "$MODE" == k3s && "$GITHUB_REF" == refs/heads/main && "${ALLOW_SCHEMA_MISMATCH:-false}" == false ]]
        [[ "$RELEASE_TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]
        sha=$(git rev-list -n 1 "refs/tags/$RELEASE_TAG")
        [[ "$sha" =~ ^[a-f0-9]{40}$ ]]
        printf '%s\n' "$sha" | remote rollback >"$dir/receipt"
        jq -e --arg sha "$sha" --arg tag "$RELEASE_TAG" '.release.sha==$sha and ("v"+.release.version)==$tag' "$dir/receipt" >/dev/null
        ;;
    verify)
        [[ "$GITHUB_REF" == refs/heads/main && ( "$MODE" == k3s || "$MODE" == paused ) ]]
        remote verify </dev/null >"$dir/receipt"
        ;;
    fallback)
        [[ "$GITHUB_REF" == refs/heads/main && "$MODE" == paused ]]
        remote fallback </dev/null
        exit 0
        ;;
    *) exit 2 ;;
esac
origin=https://patrykstyla.com
curl -fsS --retry 3 --max-time 15 "$origin/version.json" | \
    jq -e --slurpfile record "$dir/receipt" '.commitSha==$record[0].release.revisions.frontend'
[[ $(curl -sS --max-time 15 -o /dev/null -w '%{http_code}' "$origin/api/dev_login") =~ ^(401|404)$ ]]
# Keep both a unique GHCR record and a durable pointer to the last verified
# deployment. Only the non-secret record goes in the build context.
mkdir "$dir/record"
jq -e '.release.sha | test("^[a-f0-9]{40}$")' "$dir/receipt" >/dev/null
# Preserve the host's canonical encoding so previous IDs are sha256sum values.
tr -d '\n' <"$dir/receipt" >"$dir/record/manifest.json"
record=$(sha256sum "$dir/record/manifest.json" | cut -d' ' -f1)
echo "Production record \`$record\`" >>"$GITHUB_STEP_SUMMARY"
# Manual verification can repair an interrupted GHCR upload without
# repeating the deployment or accidentally undoing a rollback.
repo="ghcr.io/${GITHUB_REPOSITORY,,}/sakiot-production-releases"
echo "$GH_TOKEN" | docker login ghcr.io -u "$GITHUB_ACTOR" --password-stdin
docker buildx build --push --provenance=false --metadata-file "$dir/result" \
    --label "org.opencontainers.image.source=https://github.com/$GITHUB_REPOSITORY" \
    -t "$repo:run-$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT" -t "$repo:record-$record" -t "$repo:verified" -f - "$dir/record" <<'IMAGE'
FROM scratch
COPY manifest.json /manifest.json
IMAGE
digest=$(jq -er '."containerimage.digest"' "$dir/result")
echo "Verified production manifest \`$repo@$digest\`" >>"$GITHUB_STEP_SUMMARY"
sha=$(jq -er '.release.sha' "$dir/receipt")
echo "verified_sha=$sha" >>"$GITHUB_OUTPUT"
