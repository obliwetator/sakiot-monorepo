#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
python3 -B -m unittest discover -s ops/k8s/staging
bash -n ops/k8s/staging/actions.sh
bash -n ops/k8s/staging/install.sh
bash -n ops/k8s/staging/observe.sh

# Exercise the actual workflow shell with no remote, keys or package writes.
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export HOME="$work" GITHUB_REPOSITORY=test/project RELEASE_TAG=v1.2.3
export GITHUB_SHA=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
export RELEASE_SHA=$GITHUB_SHA VERIFIED_SHA=$GITHUB_SHA STAGING_VERSION_URL=unused
export DEPLOY_SSH_KEY=fake DEPLOY_KNOWN_HOSTS=fake DEPLOY_USER=fake DEPLOY_HOST=fake GH_FETCH_TOKEN=fake
export trace="$work/log"
git() {
    if [[ "$1" == rev-parse ]]; then return 1; fi
    echo "git $*" >>"$trace"
}
gh() {
    if [[ "$1" == api ]]; then echo "${MAIN_SHA:-$GITHUB_SHA}"; return; fi
    echo "gh $*" >>"$trace"
}
curl() { printf '{"commitSha":"%s"}\n' "$GITHUB_SHA"; }
ssh() { cat >/dev/null; echo "ssh ${!#}" >>"$trace"; }
export -f git gh curl ssh
# Extract just the final run block from each workflow.
for workflow in deploy-staging deploy-release; do
    awk '/^        run: \|$/ {body=""; found=1; next}
         found {sub(/^          /,""); body=body $0 "\n"}
         END {if (!found) exit 1; print body}' ".github/workflows/$workflow.yml" >"$work/$workflow"
done
for mode in k3s systemd; do
    : >"$trace"
    if [[ $mode == k3s ]]; then promoted=false; verb=release-ci; else promoted=true; verb=release-promoted; fi
    RUNTIME=$mode bash "$work/deploy-staging" >/dev/null
    grep -Fxq "gh workflow run deploy-release.yml --ref $RELEASE_TAG -f promoted=$promoted -R $GITHUB_REPOSITORY" "$trace"
    PROMOTED=$promoted bash "$work/deploy-release"
    grep -Fxq "ssh $verb $RELEASE_TAG $GITHUB_SHA" "$trace"
    [[ $(grep -c '^ssh ' "$trace") == 1 ]]
done
: >"$trace"
if RUNTIME=k3s VERIFIED_SHA=stale bash "$work/deploy-staging"; then exit 1; fi
if RUNTIME=k3s MAIN_SHA=advanced bash "$work/deploy-staging"; then exit 1; fi
if PRODUCTION_RUNTIME=paused RUNTIME=k3s bash "$work/deploy-staging" >/dev/null; then exit 1; fi
if PRODUCTION_RUNTIME=k3s RUNTIME=systemd bash "$work/deploy-staging"; then exit 1; fi
if RUNTIME=paused bash "$work/deploy-staging"; then exit 1; fi
[[ ! -s $trace ]]

# An intentionally older frontend can pass. A stale edge must block both
# registry publication and the SHA consumed by auto-tag.
export GITHUB_REF=refs/heads/main GITHUB_OUTPUT="$work/outputs" GITHUB_STEP_SUMMARY="$work/summary"
export GITHUB_ACTOR=test GITHUB_RUN_ID=123 GITHUB_RUN_ATTEMPT=1 GH_TOKEN=fake OPERATION=verify
export frontend=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
ssh() {
    [[ ${!#} == staging-k3s-verify ]] || exit 2
    printf '{"release": {"revisions": {"frontend": "%s"}, "sha": "%s"}}\n' "$frontend" "$GITHUB_SHA"
}
curl() {
    if [[ ${!#} == */version.json ]]; then
        printf '{"commitSha":"%s"}\n' "${EDGE_SHA:-$frontend}"
    else
        echo 403
    fi
}
docker() {
    cat >/dev/null
    if [[ $1 == login ]]; then return; fi
    [[ $1 == buildx && $2 == build && $3 == --push ]]
    test -s "${!#}/manifest.json"
    echo published >>"$trace"
    while [[ $1 != --metadata-file ]]; do shift; done
    echo '{"containerimage.digest":"test"}' >"$2"
}
export -f ssh curl docker
if EDGE_SHA=stale bash ops/k8s/staging/actions.sh >/dev/null; then exit 1; fi
[[ ! -s $trace && ! -s $GITHUB_OUTPUT ]]
bash ops/k8s/staging/actions.sh >/dev/null
grep -Fxq "verified_sha=$GITHUB_SHA" "$GITHUB_OUTPUT"
[[ $(cat "$trace") == published ]]
