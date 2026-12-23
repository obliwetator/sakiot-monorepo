#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
python3 -B -m unittest discover -s ops/images

# Uploads against a registry that fails in different ways, without Docker.
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export work GITHUB_REPOSITORY=test/project REVISION=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
DIGEST="sha256:$(printf '1%.0s' {1..64})"
export DIGEST
git() { echo "$REVISION"; }
sleep() { echo "$1" >>"$work/sleeps"; }
docker() {
    echo call >>"$work/calls"
    local calls dockerfile=
    calls=$(wc -l <"$work/calls")
    if (( calls <= FAILURES )); then
        printf '%s\n' "$MESSAGE" >&2
        return 7
    fi
    while (( $# )); do
        case "$1" in
            --metadata-file) printf '{"containerimage.digest":"%s"}' "$DIGEST" >"$2" ;;
            -f) dockerfile=$2 ;;
        esac
        shift
    done
    [[ -s $dockerfile ]]
}
export -f git sleep docker
# upload FAILURES MESSAGE EXPECTED_CODE EXPECTED_CALLS COMMAND...
upload() {
    export FAILURES=$1 MESSAGE=$2
    local code=0
    : >"$work/calls"
    : >"$work/sleeps"
    "${@:5}" >"$work/output" 2>&1 || code=$?
    if [[ $code != "$3" || $(wc -l <"$work/calls") != "$4" ]]; then
        echo "expected exit $3 after $4 calls, got $code after $(wc -l <"$work/calls")" >&2
        cat "$work/output" >&2
        exit 1
    fi
}
lost=$'#19 ERROR: unknown blob\n------\nERROR: failed to build: unknown blob'
jq -n --arg revision "$REVISION" '{builds: ["bot-staging"], environments: {staging: {components: {bot:
    {variant: "bot-staging", digest: null, repository: "registry.test/bot", revision: $revision}}}}}' >"$work/plan.json"
build=(ops/images/build.sh bot-staging "$work" run-1)
upload 0 "" 0 1 "${build[@]}"
upload 2 "$lost" 0 3 "${build[@]}"
[[ $(cat "$work/bot-staging.digest") == "$DIGEST" && $(tr '\n' ' ' <"$work/sleeps") == "5 10 " ]]
upload 9 "$lost" 7 3 "${build[@]}"
# A compile error is not repeated, even if its log mentions the same words.
upload 9 $'warning: unknown blob\na\nb\nERROR: failed to build: exit code: 101' 7 1 "${build[@]}"
[[ ! -s $work/sleeps ]]
echo '{}' >"$work/catalog.json"
upload 1 "$lost" 0 2 ops/images/registry.sh publish registry.test "$work" run-1
grep -Fxq "Verified candidate catalog: registry.test/sakiot-candidates@$DIGEST" "$work/output"
grep -Fxq 'COPY catalog.json /catalog.json' "$work/catalog.Dockerfile"
