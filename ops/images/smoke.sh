#!/usr/bin/env bash
# Exercise the published digests, including reused ones, on a fresh runner.
# No host database, application configuration, mounted files or Discord login.
set -euo pipefail
catalog="${1:?usage: smoke.sh catalog.json [staging|production]}"
postgres=postgres:19-alpine@sha256:5ff02674c0b20dbb699e58729e56619dec69c9f3f691f303b629c0326f552c89
tmp="$(mktemp -d)"
network="sakiot-images-${tmp##*.}"
containers=()
cleanup() {
    for id in "${containers[@]}"; do
        docker rm -fv "$id" >/dev/null 2>&1 || true
    done
    docker network rm "$network" >/dev/null 2>&1 || true
    rm -rf "$tmp"
}
trap cleanup EXIT
docker network create "$network" >/dev/null
docker pull -q "$postgres"
db=$(docker run -d --network "$network" --network-alias db \
    -e POSTGRES_PASSWORD=smoke "$postgres")
containers+=("$db")
for _ in {1..60}; do
    if docker exec "$db" pg_isready -h 127.0.0.1 -U postgres -q; then break; fi
    sleep 1
done
sql() {
    docker exec "$db" psql -U postgres -XAtq -v ON_ERROR_STOP=1 "$@"
}
sql -d postgres -c 'SELECT 1' >/dev/null

# Match the intended runtime, including a writable media mount for arbitrary UIDs.
sandbox=(--network "$network" --read-only --tmpfs /tmp --tmpfs /data:mode=1777
         --cap-drop ALL --security-opt no-new-privileges)
http_container() {
    local port="$1" container
    shift
    container=$(docker run -d "${sandbox[@]}" -p "127.0.0.1::$port" "$@")
    containers+=("$container")
    url=http://$(docker port "$container" "$port/tcp")
    for _ in {1..30}; do
        if curl -s --max-time 2 "$url$probe" -o /dev/null; then return; fi
        if [[ $(docker inspect -f '{{.State.Running}}' "$container") != true ]]; then break; fi
        sleep 1
    done
    docker logs "$container" >&2
    return 1
}

check_environment() {
    local env="$1" manifest image revision status probe url key bot
    manifest=$(jq -ce --arg env "$env" '.environments[$env]' "$catalog")
    declare -A ref
    for key in bot web frontend migrate; do
        image=$(jq -er --arg k "$key" '.components[$k] | .repository + "@" + .digest' <<<"$manifest")
        echo "Checking $env $key $image"
        docker pull -q "$image"
        ref[$key]=$image
        docker image inspect "$image" | jq -e --argjson expected "$(jq -c --arg k "$key" '.components[$k]' <<<"$manifest")" '
            .[0].Config | .User == "10001:10001" and
            .Labels["org.opencontainers.image.revision"] == $expected.revision and
            .Labels["io.sakiot.variant"] == $expected.variant' >/dev/null
    done

    sql -d postgres -c "CREATE DATABASE $env"
    local db_url="postgres://postgres:smoke@db:5432/$env"
    for _ in 1 2; do
        docker run --rm "${sandbox[@]}" -e DATABASE_URL="$db_url" "${ref[migrate]}"
    done
    # Check every SQLx checksum, not just the last migration number.
    sql -d "$env" -c "SELECT version, encode(checksum, 'hex') FROM _sqlx_migrations WHERE success ORDER BY version" >"$tmp/applied"
    jq -r '.migrations | to_entries | sort_by(.key)[] | "\(.key | split("_")[0] | tonumber)|\(.value)"' \
        <<<"$manifest" >"$tmp/expected"
    diff -u "$tmp/expected" "$tmp/applied"

    # Startup must reach registration, then stop on absent Discord configuration.
    # An unrelated non-zero exit (missing library, SQL error, etc.) must fail.
    bot=$(docker run -d "${sandbox[@]}" -e DATABASE_URL="$db_url" \
        -e BOT_INSTANCE_ID=smoke -e FBI_AGENT_REGISTRY_SECRET=smoke \
        "${ref[bot]}")
    containers+=("$bot")
    status=$(timeout 45s docker wait "$bot") || status=timeout
    docker logs "$bot" >"$tmp/bot" 2>&1
    if [[ $status != 1 ]] || ! grep -q 'NotPresent' "$tmp/bot" ||
        [[ $(sql -d "$env" -c "SELECT state FROM bot_instances WHERE instance_id='smoke'") != stopped ]]; then
        cat "$tmp/bot" >&2
        return 1
    fi

    revision=$(jq -r '.components.web.revision' <<<"$manifest")
    probe=/livez
    http_container 8900 -e RELEASE_ID="$revision" -e DATABASE_URL="$db_url" \
        -e JWT_ACCESS_SECRET=smoke-access -e JWT_REFRESH_SECRET=smoke-refresh \
        -e DISCORD_CLIENT_ID=1 -e DISCORD_CLIENT_SECRET=smoke "${ref[web]}"
    curl -fsS "$url/livez" | jq -e --arg rev "$revision" '.status=="alive" and .release_id==$rev'
    # An older, reused production candidate can still have the legacy readyz body.
    curl -fsS "$url/readyz" | jq -e --arg rev "$revision" '.release_id==$rev and .failed_workers==[] and (.status=="ready" or .status=="ok")'
    status=$(curl -sS -o "$tmp/health" -w '%{http_code}' "$url/healthz")
    jq -e --arg rev "$revision" --arg status "$status" '
        .release_id==$rev and .database=="ready" and .failed_workers==[] and
        (($status=="200" and .status=="ok") or
         ($status=="503" and .status=="unavailable" and (.queues|type)=="object"))' "$tmp/health"
    # The dev-only route exists in staging and rejects unconfigured logins.
    status=$(curl -sS -o /dev/null -w '%{http_code}' "$url/api/dev_login")
    case "$env:$status" in
        staging:403|production:401|production:404) ;;
        *) echo "Unexpected dev_login status for $env: $status" >&2; return 1 ;;
    esac
    docker run --rm --entrypoint sh "${sandbox[@]}" "${ref[web]}" -ec 'ffmpeg -version && ffprobe -version' >/dev/null

    revision=$(jq -r '.components.frontend.revision' <<<"$manifest")
    probe=/version.json
    http_container 8080 "${ref[frontend]}"
    curl -fsS -D "$tmp/headers" "$url/version.json" | jq -e --arg rev "$revision" '.commitSha==$rev'
    grep -qi '^cache-control: no-store' "$tmp/headers"
    curl -fsS -D "$tmp/headers" "$url/dashboard/123" >"$tmp/index"
    grep -qi '^cache-control: no-store' "$tmp/headers"
    grep -qi '^content-security-policy:' "$tmp/headers"
    local asset
    asset=$(grep -oE 'src="/assets/[^"]+\.js"' "$tmp/index" | cut -d '"' -f 2)
    curl -fsS -D "$tmp/headers" "$url$asset" -o /dev/null
    grep -qi '^cache-control: .*immutable' "$tmp/headers"
    [[ $(curl -s -o /dev/null -w '%{http_code}' "$url/assets/missing.js") == 404 ]]
    echo "$env passed"
}

case "${2:-both}" in
    both) check_environment staging; check_environment production ;;
    staging|production) check_environment "$2" ;;
    *) exit 2 ;;
esac
