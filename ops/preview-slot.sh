#!/usr/bin/env bash
set -euo pipefail

# Bootstraps or tears down one preview slot on the VPS: Cloudflare DNS record,
# shared env file, database, systemd unit, nginx vhost, and HTTPS cert. Run as
# root from a monorepo checkout. Adding a slot is the only manual part of
# hosting a branch preview; the deploy itself (`Deploy preview` workflow)
# never touches this script.
#
# All slots share /etc/sakiot/preview.env; the deploy engine derives each
# slot's port, database, dirs, and domain from the slot name. The web port is
# deterministic (8903 + hash(slot)), matching ops/sakiot-deploy's slot_port().
#
#   ops/preview-slot.sh <slot>              # create slot
#   ops/preview-slot.sh <slot> --remove     # tear the slot down (also purges
#                                           # B2 objects the slot created when
#                                           # a purge key is configured)
#   ops/preview-slot.sh <slot> --no-dns     # skip Cloudflare (wildcard DNS in place)
#
# Environment:
#   CLOUDFLARE_API_TOKEN   Zone:DNS edit token (needed unless --no-dns);
#                          defaults to the value in the root-only
#                          /etc/sakiot/preview-cloudflare.env
#   PREVIEW_DOMAIN         default: preview.patrykstyla.com
#   VPS_IP                 default: detected via api.ipify.org
#   CERTBOT_EMAIL          override; default comes from the shared preview.env

OPS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${OPS_DIR}/.." && pwd)"
SLOT="${1:-}"
ACTION=create
NO_DNS=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        --remove) ACTION=remove ;;
        --no-dns) NO_DNS=1 ;;
        *) SLOT="$1" ;;
    esac
    shift
done

die() { printf '\033[1;31m[preview-slot]\033[0m %s\n' "$*" >&2; exit 1; }
log() { printf '\033[1;34m[preview-slot]\033[0m %s\n' "$*"; }

[[ -n "$SLOT" ]] || die "usage: ops/preview-slot.sh <slot> [--remove|--no-dns]"
[[ "$SLOT" =~ ^[a-z0-9][a-z0-9-]{0,31}$ ]] || die "invalid slot name '$SLOT'"

DOMAIN="${PREVIEW_DOMAIN:-preview.patrykstyla.com}"
# Prefix for the per-slot filesystem roots. Empty on a real host; the teardown
# test points it at a temporary directory so `--remove` never touches real
# slot state.
STATE_ROOT="${SAKIOT_PREVIEW_STATE_ROOT:-}"
SUBDOMAIN="${SLOT}.${DOMAIN}"
# Serialize legacy and k3s provisioning while the two workflows coexist.
k3s_state="${STATE_ROOT}/var/lib/sakiot-k3s-previews"
if [[ -d "$k3s_state" ]]; then
    exec 9>>"$k3s_state/lock"
    flock 9
    [[ ! -f "$k3s_state/preview-$SLOT" ]] || die "slot is managed by k3s"
fi
[[ "$(id -u)" -eq 0 ]] || die "run as root"

# The shared env file holds CERTBOT_EMAIL. Both paths are overridable so the
# tests never read the host's real secrets.
ENV_FILE="${SAKIOT_PREVIEW_ENV_FILE:-/etc/sakiot/preview.env}"
# The Cloudflare token can edit every record in the zone, production's
# included. It lives in its own root-only file: every preview web server loads
# the shared env file into its environment, and runs unreviewed branch code.
CLOUDFLARE_ENV_FILE="${CLOUDFLARE_ENV_FILE:-/etc/sakiot/preview-cloudflare.env}"
if [[ -z "${CLOUDFLARE_API_TOKEN:-}" && -f "$CLOUDFLARE_ENV_FILE" && -r "$CLOUDFLARE_ENV_FILE" ]]; then
    CLOUDFLARE_API_TOKEN="$(sed -n 's/^CLOUDFLARE_API_TOKEN=//p' "$CLOUDFLARE_ENV_FILE" | head -n1)"
fi
if [[ -f "$ENV_FILE" && -r "$ENV_FILE" ]] && grep -q '^CLOUDFLARE_API_TOKEN=' "$ENV_FILE"; then
    move_token="move the CLOUDFLARE_API_TOKEN line from ${ENV_FILE} to ${CLOUDFLARE_ENV_FILE} (root:root 0600), then restart the preview web units"
    # A teardown must still finish; refuse only to provision.
    if [[ "$ACTION" = remove ]]; then
        log "warning: ${move_token}"
    else
        die "${move_token}"
    fi
fi

# Deterministic web port; must stay in sync with slot_port() in
# ops/sakiot-deploy/src/config.rs.
slot_port() {
    local slot="$1" h=0 i c
    for ((i = 0; i < ${#slot}; i++)); do
        printf -v c '%d' "'${slot:i:1}"
        h=$(( (h * 31 + c) % 4294967296 ))
    done
    printf '%d' $(( 8903 + h % 25 ))
}

# curl with the Cloudflare token supplied through a private config file so the
# bearer token never appears in the process list.
cf_curl() {
    local config status=0
    config="$(mktemp)"
    chmod 0600 "$config"
    printf 'header = "Authorization: Bearer %s"\n' "$CLOUDFLARE_API_TOKEN" > "$config"
    # `|| status=$?` keeps `set -e` from exiting before the token file is
    # removed; a bare curl failure would leave the file on disk.
    curl -fsS --max-time 15 --config "$config" "$@" || status=$?
    rm -f "$config"
    return "$status"
}

if [[ "$ACTION" = create ]]; then
    # ---- DNS record --------------------------------------------------------
    if [[ "$NO_DNS" -eq 0 ]]; then
        : "${CLOUDFLARE_API_TOKEN:?set CLOUDFLARE_API_TOKEN (Zone:DNS edit) or use --no-dns}"
        zone="${CLOUDFLARE_ZONE:-${DOMAIN#*.}}"
        ip="${VPS_IP:-$(curl -4 -fsS --max-time 10 https://api.ipify.org || die "could not detect VPS IP; set VPS_IP")}"
        log "ensuring A record ${SUBDOMAIN} -> ${ip} (zone ${zone})"
        zone_id=$(cf_curl "https://api.cloudflare.com/client/v4/zones?name=${zone}" \
            | jq -r '.result[0].id // empty')
        [[ -n "$zone_id" ]] || die "Cloudflare zone '${zone}' not found"
        existing=$(cf_curl \
            "https://api.cloudflare.com/client/v4/zones/${zone_id}/dns_records?type=A&name=${SUBDOMAIN}" \
            | jq -r '.result[0].id // empty')
        if [[ -n "$existing" ]]; then
            cf_curl -X PATCH \
                "https://api.cloudflare.com/client/v4/zones/${zone_id}/dns_records/${existing}" \
                -H "Content-Type: application/json" \
                -d "{\"content\":\"${ip}\"}" >/dev/null
        else
            cf_curl -X POST \
                "https://api.cloudflare.com/client/v4/zones/${zone_id}/dns_records" \
                -H "Content-Type: application/json" \
                -d "{\"type\":\"A\",\"name\":\"${SUBDOMAIN}\",\"content\":\"${ip}\",\"proxied\":false}" \
                >/dev/null
        fi
    else
        log "skipping DNS (--no-dns); ${SUBDOMAIN} must already resolve"
    fi

    # ---- web port (deterministic, matches the engine's slot_port) ----------
    PORT=$(slot_port "$SLOT")
    log "web port: ${PORT} (deterministic for slot '${SLOT}')"

    # ---- shared env file (created once, reused by every slot) ---------------
    if [[ -f "$ENV_FILE" ]]; then
        log "${ENV_FILE} already exists; keeping it"
    else
        # Prefer the deployed configuration: a VPS checkout may have no
        # origin remote at all, and the preview env must point at the same
        # repository production deploys from.
        repo_url="${SAKIOT_REPOSITORY_URL:-}"
        if [[ -z "$repo_url" && -f /etc/sakiot/production.env ]]; then
            repo_url="$(sed -n 's/^SAKIOT_REPOSITORY_URL=//p' /etc/sakiot/production.env | head -n1)"
        fi
        if [[ -z "$repo_url" ]]; then
            repo_url=$(git -C "$ROOT" remote get-url origin 2>/dev/null || echo "https://github.com/OWNER/REPOSITORY.git")
        fi
        repo_url=${repo_url/git@github.com:/https:\/\/github.com\/}
        repo_url=${repo_url%.git}
        sed -e "s|OWNER/REPOSITORY|${repo_url#https://github.com/}|g" \
            "$OPS_DIR/preview.env.example" > "$ENV_FILE"
        log "wrote ${ENV_FILE} — set DEV_ACCOUNT_ID + DEV_LOGIN_SECRET (the only login is dev login; DISCORD_CLIENT_ID/SECRET are placeholders)"
    fi
    # The deploy engine reads this file as the sakiot user, so it must be
    # group-readable by sakiot; enforced on every run (heals older installs
    # that created it root:root and thus were unreadable for the engine).
    chown root:sakiot "$ENV_FILE"
    chmod 0640 "$ENV_FILE"

    # The engine and web server require every key the template defines (the
    # values may be placeholders, but a missing key silently falls back to
    # production defaults or fails the build). Fail loudly instead.
    missing_keys=()
    while IFS= read -r key; do
        grep -q "^${key}=" "$ENV_FILE" || missing_keys+=("$key")
    done < <(sed -n 's/^\([A-Z][A-Z0-9_]*\)=.*/\1/p' "$OPS_DIR/preview.env.example")
    if [[ "${#missing_keys[@]}" -gt 0 ]]; then
        die "missing from ${ENV_FILE}: ${missing_keys[*]}"
    fi

    # Internet-facing secrets must be real before a slot serves traffic: a
    # placeholder dev-login or JWT secret is forgeable by anyone who can reach
    # the host.
    placeholder_secrets=()
    for key in JWT_ACCESS_SECRET JWT_REFRESH_SECRET DEV_LOGIN_SECRET FBI_AGENT_REGISTRY_SECRET; do
        value="$(sed -n "s/^${key}=//p" "$ENV_FILE" | head -n1)"
        if [[ -z "$value" || "$value" == "replace_me" || "$value" == "replace_with_a_strong_secret" ]]; then
            placeholder_secrets+=("$key")
        fi
    done
    if [[ "${#placeholder_secrets[@]}" -gt 0 ]]; then
        die "${ENV_FILE} still contains placeholder secrets: ${placeholder_secrets[*]}; set real values and re-run"
    fi
    # The database password is a local-only credential (127.0.0.1) for the
    # preview role, which reaches no other environment's database. Warn
    # rather than block provisioning; the internet-facing secrets above stay
    # fatal.
    if grep -q '://[^:]*:replace_me@' "$ENV_FILE"; then
        log "warning: ${ENV_FILE} still uses the template database password 'replace_me'"
    fi

    # ---- runtime user (shared by every slot; created once) -----------------
    # Slots run as sakiot-preview, which cannot read production's or
    # staging's env files, data, or processes. The sakiot deploy user joins
    # its group to publish releases into the slot and manage slot data.
    if ! id sakiot-preview >/dev/null 2>&1; then
        useradd --system --user-group --home-dir /nonexistent --no-create-home \
            --shell /usr/sbin/nologin sakiot-preview
        log "created runtime user sakiot-preview"
    fi
    usermod -a -G sakiot-preview sakiot

    # ---- per-slot directories (mirrors install-production.sh) --------------
    install -d -o sakiot -g sakiot -m 0750 \
        "/var/lib/sakiot-preview-${SLOT}/deploy" \
        "/var/lib/sakiot-preview-${SLOT}/backups" \
        "/var/cache/sakiot-preview-${SLOT}"
    # The runtime user reaches its binaries through these directories' group.
    install -d -o sakiot -g sakiot-preview -m 0750 \
        "/srv/sakiot-preview-${SLOT}/releases" \
        "/srv/sakiot-preview-${SLOT}/current"
    install -d -o sakiot -g sakiot -m 0755 "/var/www/${SUBDOMAIN}"
    # Slot data belongs to the runtime user. The setgid bit keeps new files
    # in its group, so the deploy user can manage them too.
    data_dir="/var/lib/sakiot-preview-${SLOT}/data"
    install -d -o sakiot-preview -g sakiot-preview -m 2770 "$data_dir"
    log "created per-slot directories for ${SLOT}"

    # ---- database role (shared by every slot; created once) ----------------
    # The role name must not contain the engine's per-slot tokens
    # (sakiot_preview, sakiot-preview): the engine rewrites those everywhere
    # in the env, which would turn the role into a nonexistent per-slot one.
    db_user="$(sed -n 's|^DATABASE_URL=postgres://\([^:]*\):.*|\1|p' "$ENV_FILE" | head -n1)"
    [[ "$db_user" == "sakiot_slot" ]] \
        || die "DATABASE_URL in ${ENV_FILE} must use the sakiot_slot role (found '${db_user}'); see ops/README.md, Environment isolation"
    db_pass="$(sed -n 's|^DATABASE_URL=postgres://[^:]*:\([^@]*\)@.*|\1|p' "$ENV_FILE" | head -n1)"
    if ! sudo -u postgres psql -tAc "SELECT 1 FROM pg_roles WHERE rolname='sakiot_slot'" | grep -q 1; then
        [[ -n "$db_pass" ]] || die "could not read the database password from ${ENV_FILE} (DATABASE_URL)"
        # The password is fed on stdin: `psql -c` would expose it in argv.
        printf "CREATE ROLE sakiot_slot LOGIN PASSWORD '%s';\n" "${db_pass//\'/\'\'}" \
            | sudo -u postgres psql -v ON_ERROR_STOP=1 -f - >/dev/null
        log "created role sakiot_slot"
    fi
    if [[ "$db_pass" == "replace_me" ]]; then
        log "warning: DATABASE_URL in ${ENV_FILE} still uses the 'replace_me' password; set a real one or deploys will fail"
    fi

    # ---- database ----------------------------------------------------------
    db="sakiot_preview_${SLOT}"
    db_created=0
    if sudo -u postgres psql -tAc "SELECT 1 FROM pg_database WHERE datname='${db}'" | grep -q 1; then
        log "database ${db} already exists"
    else
        sudo -u postgres createdb -O sakiot_slot "$db"
        log "created database ${db}"
        db_created=1
    fi

    # ---- copy staging data into brand-new slots ----------------------------
    # A fresh preview DB is empty and useless for testing real flows; seed it
    # with a snapshot of the staging database and the staging data files so
    # branch previews start from current state. Only on first creation;
    # re-running preview-up never clobbers slot-local data.
    if [[ "$db_created" -eq 1 ]]; then
        if sudo -u postgres psql -tAc "SELECT 1 FROM pg_database WHERE datname='sakiot_staging'" | grep -q 1; then
            sudo -u postgres bash -c \
                "pg_dump -Fc sakiot_staging | pg_restore -d '${db}' --no-privileges"
            log "copied sakiot_staging database into ${db}"
        fi
        if [[ -d /var/lib/sakiot-staging/data ]]; then
            cp -a /var/lib/sakiot-staging/data/. "${data_dir}/"
            log "copied staging data files into the preview slot"
        fi
    fi

    # ---- data ownership ----------------------------------------------------
    # Copied staging files, and slots created before the runtime user
    # existed, belong to other users; hand them to sakiot-preview. Files it
    # already owns are skipped, so a re-run stays cheap.
    find "$data_dir" \! -user sakiot-preview -exec chown -h sakiot-preview:sakiot-preview {} +
    find "$data_dir" -type d \! -perm -2070 -exec chmod u+rwx,g+rwxs,o-rwx {} +
    find "$data_dir" -type f \! -perm -0060 -exec chmod u+rw,g+rw,o-rwx {} +

    # ---- database ownership ------------------------------------------------
    # The snapshot restores staging-owned objects, and older slots were owned
    # by the role production used, so normalize on every run: the slot runs
    # migrations as sakiot_slot, which must own every object they alter,
    # and no other role may connect.
    # On stdin, read by root: the postgres user may not be able to read the
    # checkout.
    # shellcheck disable=SC2024
    sudo -u postgres psql -v ON_ERROR_STOP=1 -v owner=sakiot_slot -d "$db" \
        -f - <"$OPS_DIR/sql/own-public-schema.sql" >/dev/null
    log "normalized database ownership for ${db}"

    # ---- dev-login account --------------------------------------------------
    # Preview databases start empty, but GET /api/users/current 500s on a
    # missing row for DEV_ACCOUNT_ID (RowNotFound), so dev login breaks until
    # the account is inserted. Seed it on every run (idempotent).
    dev_account="$(sed -n 's/^DEV_ACCOUNT_ID=//p' "$ENV_FILE" | head -n1)"
    if [[ "$dev_account" =~ ^[0-9]+$ && "$dev_account" != "0" ]]; then
        # Name discriminator: slot databases can predate migration
        # 20260919000000, which gave the NOT NULL column its default, and
        # PostgreSQL checks NOT NULL before ON CONFLICT. A failed seed only
        # breaks dev login, so it warns instead of aborting the setup.
        if sudo -u postgres psql -v ON_ERROR_STOP=1 -d "$db" -c \
            "INSERT INTO discord_auth_user (id, username, discriminator, avatar) \
             VALUES ($dev_account, 'dev', '0', '') ON CONFLICT (id) DO NOTHING" >/dev/null; then
            log "seeded dev-login account ${dev_account} in ${db}"
        else
            log "warning: could not seed dev-login account ${dev_account} in ${db}; dev login fails until a later run seeds it"
        fi
    else
        log "warning: DEV_ACCOUNT_ID missing or invalid in ${ENV_FILE}; dev login will fail"
    fi

    # ---- systemd unit (web only; preview slots run no FBI Agent) ------------
    "$OPS_DIR/render-preview-unit.sh" "$SLOT" "$ENV_FILE" \
        > "/etc/systemd/system/sakiot-preview-${SLOT}-web.service"
    log "installed unit sakiot-preview-${SLOT}-web.service"
    systemctl daemon-reload
    if ! systemctl enable "sakiot-preview-${SLOT}-web.service" >/dev/null 2>&1; then
        log "warning: could not enable sakiot-preview-${SLOT}-web.service (masked?); the slot will not start on boot"
    fi

    # ---- nginx -------------------------------------------------------------
    # Preview hostnames can exceed nginx's default 64-byte server-name hash
    # bucket once the slot and preview domain are combined. Keep the shared
    # HTTP-level setting in a dedicated file so every slot is supported.
    nginx_hash_config="/etc/nginx/conf.d/sakiot-preview-server-names.conf"
    if [[ ! -f "$nginx_hash_config" ]]; then
        printf 'server_names_hash_bucket_size 128;\n' > "$nginx_hash_config"
        log "configured nginx for preview hostnames"
    fi

    vhost="/etc/nginx/sites-available/${SUBDOMAIN}"
    sed \
        -e "s|SLOT|${SLOT}|g" \
        -e "s|PORT|${PORT}|g" \
        "$OPS_DIR/nginx/preview-slot.conf.example" > "$vhost"
    ln -sfn "$vhost" "/etc/nginx/sites-enabled/${SUBDOMAIN}"
    nginx -t >/dev/null
    systemctl reload nginx
    log "installed nginx vhost ${SUBDOMAIN}"

    # ---- HTTPS -------------------------------------------------------------
    certbot_email="${CERTBOT_EMAIL:-$(sed -n 's/^CERTBOT_EMAIL=//p' "$ENV_FILE" 2>/dev/null | head -n1)}"
    if [[ -n "$certbot_email" ]] && command -v certbot >/dev/null 2>&1; then
        certbot --nginx -d "$SUBDOMAIN" --non-interactive --agree-tos -m "$certbot_email" \
            || die "certbot failed for ${SUBDOMAIN}"
        nginx -t >/dev/null
        systemctl reload nginx
        log "issued HTTPS certificate for ${SUBDOMAIN}"
    elif [[ -z "$certbot_email" ]]; then
        log "no CERTBOT_EMAIL (shared ${ENV_FILE} or env); skipping HTTPS"
    else
        die "certbot is not installed; cannot configure HTTPS for ${SUBDOMAIN}"
    fi

    log "slot ${SLOT} ready: https://${SUBDOMAIN} (after dev-login creds in ${ENV_FILE} are set)"
    log "branches whose slug is '${SLOT}' now auto-deploy on push and tear down on delete"
    log "or deploy it manually: Actions -> Deploy preview, run from the branch, slot=${SLOT}"

elif [[ "$ACTION" = remove ]]; then
    # ---- DNS ---------------------------------------------------------------
    # Best-effort. A missing token or a Cloudflare error must not abort the
    # teardown: the vhost, units, database, and data are what leak resources.
    # The stale record is reported at the end and the script exits non-zero.
    dns_failed=0
    if [[ "$NO_DNS" -eq 0 ]]; then
        if [[ -z "${CLOUDFLARE_API_TOKEN:-}" ]]; then
            log "warning: CLOUDFLARE_API_TOKEN is not set; leaving DNS record ${SUBDOMAIN}"
            dns_failed=1
        else
            zone="${CLOUDFLARE_ZONE:-${DOMAIN#*.}}"
            zone_id=""
            if ! zone_id=$(cf_curl \
                "https://api.cloudflare.com/client/v4/zones?name=${zone}" 2>/dev/null \
                | jq -r '.result[0].id // empty' 2>/dev/null); then
                zone_id=""
            fi
            if [[ -z "$zone_id" ]]; then
                log "warning: could not look up the Cloudflare zone '${zone}'; leaving DNS record ${SUBDOMAIN}"
                dns_failed=1
            else
                record_id=""
                if ! record_id=$(cf_curl \
                    "https://api.cloudflare.com/client/v4/zones/${zone_id}/dns_records?type=A&name=${SUBDOMAIN}" 2>/dev/null \
                    | jq -r '.result[0].id // empty' 2>/dev/null); then
                    record_id=""
                    log "warning: could not read the DNS record ${SUBDOMAIN}; leaving it in place"
                    dns_failed=1
                elif [[ -z "$record_id" ]]; then
                    log "no DNS record for ${SUBDOMAIN} (already removed)"
                elif ! cf_curl -X DELETE \
                    "https://api.cloudflare.com/client/v4/zones/${zone_id}/dns_records/${record_id}" \
                    >/dev/null 2>&1; then
                    log "warning: could not delete DNS record ${SUBDOMAIN}"
                    dns_failed=1
                else
                    log "deleted DNS record ${SUBDOMAIN}"
                fi
            fi
        fi
    fi

    # ---- cert --------------------------------------------------------------
    command -v certbot >/dev/null 2>&1 && certbot delete --cert-name "$SUBDOMAIN" >/dev/null 2>&1 || true

    # ---- nginx -------------------------------------------------------------
    rm -f "/etc/nginx/sites-enabled/${SUBDOMAIN}" "/etc/nginx/sites-available/${SUBDOMAIN}"
    nginx -t >/dev/null 2>&1 && systemctl reload nginx || true
    log "removed nginx vhost ${SUBDOMAIN}"

    # ---- systemd -----------------------------------------------------------
    systemctl disable --now "sakiot-preview-${SLOT}-web.service" >/dev/null 2>&1 || true
    systemctl stop "sakiot-preview-${SLOT}-fbi-agent@*" >/dev/null 2>&1 || true
    rm -f \
        "/etc/systemd/system/sakiot-preview-${SLOT}-web.service" \
        "/etc/systemd/system/sakiot-preview-${SLOT}-fbi-agent@.service"
    systemctl daemon-reload
    log "removed systemd units"

    # ---- local data files --------------------------------------------------
    # The slot's recording/clip/waveform files are its own copies; removing
    # them never touches staging or production data.
    if [[ -d "${STATE_ROOT}/var/lib/sakiot-preview-${SLOT}/data" ]]; then
        rm -rf "${STATE_ROOT}/var/lib/sakiot-preview-${SLOT}/data"
        log "removed preview data files"
    fi

    # ---- per-slot roots ----------------------------------------------------
    # Releases, caches, and the published vhost root belong to this slot only;
    # leaving them behind makes a recreated slot inherit stale files. The
    # deploy symlink goes first, then the whole state tree in one step (a
    # bottom-up rmdir cannot succeed while the symlink is still there).
    rm -f "${STATE_ROOT}/var/lib/sakiot-preview-${SLOT}/deploy/current" 2>/dev/null || true
    rm -rf \
        "${STATE_ROOT}/var/lib/sakiot-preview-${SLOT}" \
        "${STATE_ROOT}/srv/sakiot-preview-${SLOT}" \
        "${STATE_ROOT}/var/cache/sakiot-preview-${SLOT}" \
        "${STATE_ROOT}/var/www/${SUBDOMAIN}" 2>/dev/null || true
    log "removed per-slot roots"

    # ---- B2 objects uploaded by the slot -----------------------------------
    # Purges automatically whenever a purge key is configured (hiding needs
    # writeFiles, not deleteFiles; see ops/README.md for its capabilities):
    # /etc/sakiot/preview-b2-purge.env (root-only, holds B2_PURGE_KEY_ID and
    # B2_PURGE_KEY_SECRET) or B2_PURGE_KEY_ID/SECRET env vars. This optional
    # root-only key keeps preview teardown independent of the web process's
    # media credentials, which now allow deletion. Only keys present in the
    # slot DB but absent from staging's media_objects were created by the
    # slot; rclone deletefile only hides the current version, so retained
    # B2 versions stay recoverable by an admin.
    purge_key_id="${B2_PURGE_KEY_ID:-}"
    purge_key_secret="${B2_PURGE_KEY_SECRET:-}"
    purge_env="${B2_PURGE_ENV_FILE:-/etc/sakiot/preview-b2-purge.env}"
    if [[ -f "$purge_env" ]]; then
        # An unreadable purge env (wrong owner or mode) must degrade to "not
        # configured": aborting here would leave the slot half-removed, which
        # is the failure mode this whole branch is not supposed to have.
        if [[ ! -r "$purge_env" ]]; then
            log "warning: ${purge_env} is not readable; skipping B2 purge"
            purge_key_id=""
            purge_key_secret=""
        else
            [[ -n "$purge_key_id" ]] || purge_key_id="$(sed -n 's/^B2_PURGE_KEY_ID=//p' "$purge_env" | head -n1)"
            [[ -n "$purge_key_secret" ]] || purge_key_secret="$(sed -n 's/^B2_PURGE_KEY_SECRET=//p' "$purge_env" | head -n1)"
        fi
    fi
    if [[ -n "$purge_key_id" && -n "$purge_key_secret" ]]; then
        if ! command -v rclone >/dev/null 2>&1; then
            log "warning: rclone missing; skipping B2 purge for ${SLOT}"
        else
            b2_bucket="$(sed -n 's/^SAKIOT_MEDIA_S3_BUCKET=//p' "$ENV_FILE" 2>/dev/null | head -n1)"
            preview_db="sakiot_preview_${SLOT}"
            if [[ -z "$b2_bucket" ]] || [[ ! -f "$ENV_FILE" ]] \
                || ! sudo -u postgres psql -tAc "SELECT 1 FROM pg_database WHERE datname='${preview_db}'" | grep -q 1 \
                || ! sudo -u postgres psql -tAc "SELECT 1 FROM pg_database WHERE datname='sakiot_staging'" | grep -q 1; then
                log "warning: cannot diff media keys (bucket or databases missing); skipping B2 purge for ${SLOT}"
            else
                count=0
                while IFS= read -r key; do
                    [[ -n "$key" ]] || continue
                    RCLONE_CONFIG_PURGE_TYPE=b2 \
                    RCLONE_CONFIG_PURGE_ACCOUNT="$purge_key_id" \
                    RCLONE_CONFIG_PURGE_KEY="$purge_key_secret" \
                        rclone deletefile "purge:${b2_bucket}/${key}" >/dev/null 2>&1 \
                        || log "warning: failed to delete b2 object ${key}"
                    count=$((count + 1))
                done < <(comm -23 \
                    <(sudo -u postgres psql -d "$preview_db" -tAc \
                        "SELECT object_key FROM media_objects WHERE object_key IS NOT NULL" | sort -u) \
                    <(sudo -u postgres psql -d sakiot_staging -tAc \
                        "SELECT object_key FROM media_objects WHERE object_key IS NOT NULL" | sort -u))
                log "purged ${count} slot-created B2 objects from ${b2_bucket}"
            fi
        fi
    else
        log "B2 purge not configured; skipping (set credentials in /etc/sakiot/preview-b2-purge.env to automate)"
    fi

    # ---- database ----------------------------------------------------------
    if sudo -u postgres psql -tAc "SELECT 1 FROM pg_database WHERE datname='sakiot_preview_${SLOT}'" | grep -q 1; then
        sudo -u postgres dropdb "sakiot_preview_${SLOT}"
        log "dropped database sakiot_preview_${SLOT}"
    fi

    # ---- env file (shared: never removed with a slot) ----------------------
    log "shared ${ENV_FILE} kept (used by every slot)"
    if [[ "$dns_failed" -ne 0 ]]; then
        log "warning: DNS record ${SUBDOMAIN} may still exist; the slot itself is gone"
        log "slot ${SLOT} removed (with DNS warnings)"
        exit 1
    fi
    log "slot ${SLOT} removed"
else
    die "unknown action '${ACTION}'"
fi
