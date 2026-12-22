#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
python3 -B -m unittest discover -s ops/k8s/production
bash -n ops/k8s/production/actions.sh
bash -n ops/k8s/production/install.sh

# Exercise promotion against an exact main build, without a network or credentials.
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export work GITHUB_REPOSITORY=test/project RELEASE_TAG=v1.2.3
export GITHUB_SHA=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa GITHUB_REF=refs/tags/v1.2.3
export GITHUB_OUTPUT="$work/out" GITHUB_STEP_SUMMARY="$work/summary"
export DEPLOY_SSH_KEY=fake DEPLOY_KNOWN_HOSTS=fake DEPLOY_USER=fake DEPLOY_HOST=fake
export GITHUB_ACTOR=test GITHUB_RUN_ID=555 GITHUB_RUN_ATTEMPT=1 GH_TOKEN=fake OPERATION=deploy MODE=k3s
python3 -B - <<'PY' >"$work/input"
import sys, json
sys.path.insert(0,"ops/k8s/production")
from test_production import catalog
print(json.dumps(catalog()))
PY
git() { echo "$GITHUB_SHA"; }
gh() {
    case "$1" in
        api) printf '{"event":"push","head_branch":"main","head_sha":"%s","path":".github/workflows/images.yml","conclusion":"success"}\n' "${BUILD_SHA:-$GITHUB_SHA}" ;;
        run) mkdir "${!#}"; cp "$work/input" "${!#}/catalog.json" ;;
        *) exit 2 ;;
    esac
}
ssh() {
    case "${!#}" in
        production-k3s-candidate) python3 -B ops/k8s/staging/manifest.py "$work/input" "$GITHUB_SHA" 123 ;;
        production-k3s-deploy) jq '{release:.}'; echo "deployed" >>"$work/log" ;;
        *) exit 2 ;;
    esac
}
curl() {
    if [[ ${!#} == */version.json ]]; then
        echo '{"commitSha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}'
    else echo 401; fi
}
docker() {
    cat >/dev/null
    if [[ $1 == login ]]; then return; fi
    [[ $1 == buildx && $2 == build && $3 == --push ]]
    test -s "${!#}/manifest.json"
    while [[ $1 != --metadata-file ]]; do shift; done
    echo '{"containerimage.digest":"test"}' >"$2"
}
export -f git gh ssh curl docker
if MODE=systemd bash ops/k8s/production/actions.sh; then exit 1; fi
if BUILD_SHA=stale bash ops/k8s/production/actions.sh; then exit 1; fi
if RELEASE_TAG=v1.2.4 bash ops/k8s/production/actions.sh; then exit 1; fi
[[ ! -s $work/log ]]
bash ops/k8s/production/actions.sh >/dev/null
[[ $(cat "$work/log") == deployed ]]
grep -Fxq "verified_sha=$GITHUB_SHA" "$GITHUB_OUTPUT"
