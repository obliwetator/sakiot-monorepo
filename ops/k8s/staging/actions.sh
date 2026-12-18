#!/usr/bin/env bash
# Runs on the GitHub runner only. The installed helper owns all host changes.
set -euo pipefail
umask 077
[[ "$GITHUB_REF" == refs/heads/main && "$GITHUB_SHA" =~ ^[0-9a-f]{40}$ ]]
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
printf '%s\n' "${DEPLOY_SSH_KEY:?}" >"$dir/key"
printf '%s\n' "${DEPLOY_KNOWN_HOSTS:?}" >"$dir/known"
remote() {
    ssh -o BatchMode=yes -o IdentitiesOnly=yes -i "$dir/key" \
        -o StrictHostKeyChecking=yes -o "UserKnownHostsFile=$dir/known" \
        "${DEPLOY_USER:?}@${DEPLOY_HOST:?}" "staging-k3s-$1"
}
check_main() {
    [[ "$(gh api "repos/$GITHUB_REPOSITORY/commits/main" --jq .sha)" == "$GITHUB_SHA" ]] ||
        { echo "main advanced, refusing stale deployment" >&2; exit 1; }
}
case "$OPERATION" in
    deploy|cutover)
        # Image builds run independently and may finish after CI.
        for _ in $(seq 1 120); do
            check_main
            run=$(gh run list --workflow images.yml --branch main --event push --commit "$GITHUB_SHA" \
                --limit 1 --json status,conclusion,databaseId)
            if [[ $(jq -r '.[0].status' <<<"$run") == completed ]]; then
                jq -e '.[0].conclusion=="success"' <<<"$run" >/dev/null || exit 1
                id=$(jq -er '.[0].databaseId' <<<"$run")
                break
            fi
            sleep 15
        done
        gh run download "${id:?no verified main build}" -n verified-candidates -D "$dir/catalog"
        python3 -B ops/k8s/staging/manifest.py "$dir/catalog/catalog.json" "$GITHUB_SHA" "$id" >"$dir/request"
        check_main
        remote "$OPERATION" <"$dir/request" >"$dir/receipt"
        jq -e --slurpfile requested "$dir/request" '.release == $requested[0]' "$dir/receipt" >/dev/null
        ;;
    verify)
        # A rollback may intentionally run an older verified commit.
        remote verify </dev/null >"$dir/receipt"
        ;;
    rollback) remote rollback </dev/null >"$dir/receipt" ;;
    fallback) remote fallback </dev/null; exit 0 ;;
    *) exit 2 ;;
esac
origin=https://staging.patrykstyla.com
curl -fsS --retry 3 --max-time 15 "$origin/version.json" | \
    jq -e --slurpfile record "$dir/receipt" '.commitSha==$record[0].release.revisions.frontend'
[[ $(curl -sS --max-time 15 -o /dev/null -w '%{http_code}' "$origin/api/dev_login") == 403 ]]
# Keep both a unique GHCR record and a durable pointer to the last verified
# deployment. Only the non-secret record goes in the build context.
mkdir "$dir/record"
jq -e '.release.sha | test("^[a-f0-9]{40}$")' "$dir/receipt" >/dev/null
# Preserve the host's canonical encoding so previous IDs are sha256sum values.
tr -d '\n' <"$dir/receipt" >"$dir/record/manifest.json"
record=$(sha256sum "$dir/record/manifest.json" | cut -d' ' -f1)
echo "Staging record \`$record\`" >>"$GITHUB_STEP_SUMMARY"
# Manual verification can repair an interrupted GHCR upload without
# repeating the deployment or accidentally undoing a rollback.
repo="ghcr.io/${GITHUB_REPOSITORY,,}/sakiot-staging-releases"
echo "$GH_TOKEN" | docker login ghcr.io -u "$GITHUB_ACTOR" --password-stdin
docker buildx build --push --provenance=false --metadata-file "$dir/result" \
    --label "org.opencontainers.image.source=https://github.com/$GITHUB_REPOSITORY" \
    -t "$repo:run-$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT" -t "$repo:record-$record" -t "$repo:verified" -f - "$dir/record" <<'IMAGE'
FROM scratch
COPY manifest.json /manifest.json
IMAGE
digest=$(jq -er '."containerimage.digest"' "$dir/result")
echo "Verified staging manifest \`$repo@$digest\`" >>"$GITHUB_STEP_SUMMARY"
sha=$(jq -er '.release.sha' "$dir/receipt")
echo "verified_sha=$sha" >>"$GITHUB_OUTPUT"
