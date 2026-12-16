#!/usr/bin/env bash
set -euo pipefail

if [[ "${EUID}" -ne 0 ]]; then
  echo "run as root" >&2
  exit 1
fi
if [[ "$#" -ne 1 || ! -f "$1" ]]; then
  echo "usage: ops/install-production.sh /path/to/deploy-key.pub" >&2
  exit 2
fi

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
install_root="/usr/local/lib/sakiot-deploy"
public_key="$(cat "$1")"

if ! id sakiot >/dev/null 2>&1; then
  useradd --create-home --home-dir /var/lib/sakiot --shell /bin/bash sakiot
fi
passwd -l sakiot >/dev/null
# Staging and preview slots run as their own users, which cannot read
# production's env file, backup key, data, or processes. sakiot deploys and
# runs production, and joins their groups to publish releases and manage data.
for runtime_user in sakiot-staging sakiot-preview; do
  if ! id "${runtime_user}" >/dev/null 2>&1; then
    useradd --system --user-group --home-dir /nonexistent --no-create-home \
      --shell /usr/sbin/nologin "${runtime_user}"
  fi
done
usermod -a -G sakiot-staging,sakiot-preview sakiot

install -d -o root -g sakiot -m 0750 /etc/sakiot
install -d -o sakiot -g sakiot -m 0750 \
  /var/lib/sakiot/data \
  /var/lib/sakiot/deploy \
  /var/lib/sakiot/backups \
  /var/cache/sakiot \
  /var/cache/sakiot/promotions \
  /srv/sakiot/releases \
  /srv/sakiot/current
install -d -o sakiot -g sakiot -m 0755 /var/www/patrykstyla.com

# Staging instance: deployed by sakiot, run by sakiot-staging. The runtime
# user reaches its binaries through the release directories' group and owns
# its data; setgid keeps new data files in its group for the deploy user.
install -d -o sakiot -g sakiot -m 0750 \
  /var/lib/sakiot-staging/deploy \
  /var/lib/sakiot-staging/backups \
  /var/cache/sakiot-staging
install -d -o sakiot -g sakiot-staging -m 0750 \
  /srv/sakiot-staging/releases \
  /srv/sakiot-staging/current
install -d -o sakiot-staging -g sakiot-staging -m 2770 /var/lib/sakiot-staging/data
install -d -o sakiot -g sakiot -m 0755 /var/www/staging.patrykstyla.com

rm -rf "${install_root}"
install -d -o root -g root -m 0755 "${install_root}"
cp -a "${script_dir}/." "${install_root}/"
# The Rust engine is installed as a built binary below, never as source.
rm -rf "${install_root}/sakiot-deploy"
install -m 0644 "${script_dir}/../scripts/dev-seed.sql" "${install_root}/k8s/preview/seed.sql"
chmod 0755 "${install_root}/k8s/preview/preview.py"
install -d -o root -g root -m 0755 "${install_root}/backup"
cp -a "${script_dir}/../sakiot-db/ops/backup/." "${install_root}/backup/"
cp -a "${script_dir}/../sakiot-db/migrations" "${install_root}/backup/migrations"
chown -R root:root "${install_root}"
find "${install_root}" -type d -exec chmod 0755 {} +
find "${install_root}" -type f -name '*.sh' -exec chmod 0755 {} +
chmod 0755 "${install_root}/deploy" "${install_root}/ssh/forced-command" \
  "${install_root}/frontend-publish.sh"
chmod 0755 "${install_root}/systemctl-wrapper"

# Rust deploy engine (ops/sakiot-deploy). Built from this checkout as the
# sakiot user (cargo lives in its home), installed root-owned.
if sudo -u sakiot bash -lc 'command -v cargo' >/dev/null 2>&1; then
  repo_root="$(cd "${script_dir}/.." && pwd)"
  # The path is a positional argument, not interpolated into the script: a
  # checkout path containing a quote would otherwise break the command.
  sudo -u sakiot bash -lc \
    'cd "$1" && CARGO_TARGET_DIR=/var/cache/sakiot/cargo-target \
     cargo build --release --locked --package sakiot-deploy' \
    _ "${repo_root}"
  install -d -o root -g root -m 0755 "${install_root}/bin"
  install -o root -g root -m 0755 \
    /var/cache/sakiot/cargo-target/release/sakiot-deploy \
    "${install_root}/bin/sakiot-deploy"
  # Stamp the ops/sakiot-deploy tree the engine was built from; deploys
  # warn when a release carries engine changes this install predates
  # (deploy.rs warn_if_engine_stale). See ops/update-deploy-engine.sh.
  if [[ -n "$(git -c safe.directory="${repo_root}" -C "${repo_root}" \
        status --porcelain -- ops/sakiot-deploy 2>/dev/null)" ]]; then
    echo "warning: ops/sakiot-deploy has uncommitted changes; not stamping engine-src-tree" >&2
  elif tree_oid="$(git -c safe.directory="${repo_root}" -C "${repo_root}" \
        rev-parse HEAD:ops/sakiot-deploy 2>/dev/null)"; then
    printf '%s\n' "${tree_oid}" > "${install_root}/engine-src-tree"
    chmod 0644 "${install_root}/engine-src-tree"
  else
    echo "warning: could not resolve HEAD:ops/sakiot-deploy; not stamping engine-src-tree" >&2
  fi
else
  echo "cargo unavailable for sakiot; Rust deploy engine not installed" >&2
  echo "(deploys will fail until ops/update-deploy-engine.sh succeeds)" >&2
fi

install -m 0644 "${script_dir}/systemd/sakiot.slice" \
  /etc/systemd/system/sakiot.slice
install -m 0644 "${script_dir}/systemd/sakiot-fbi-agent@.service" \
  /etc/systemd/system/sakiot-fbi-agent@.service
install -m 0644 "${script_dir}/systemd/sakiot-web.service" \
  /etc/systemd/system/sakiot-web.service
install -m 0644 "${script_dir}/systemd/sakiot-staging-fbi-agent@.service" \
  /etc/systemd/system/sakiot-staging-fbi-agent@.service
install -m 0644 "${script_dir}/systemd/sakiot-staging-web.service" \
  /etc/systemd/system/sakiot-staging-web.service
install -m 0644 "${script_dir}/systemd/sakiot-db-backup@.service" \
  /etc/systemd/system/sakiot-db-backup@.service
install -m 0644 "${script_dir}/systemd/sakiot-db-restore-test.service" \
  /etc/systemd/system/sakiot-db-restore-test.service
install -m 0644 "${script_dir}/systemd/sakiot-db-backup-hourly.timer" \
  /etc/systemd/system/sakiot-db-backup-hourly.timer
install -m 0644 "${script_dir}/systemd/sakiot-db-backup-nightly.timer" \
  /etc/systemd/system/sakiot-db-backup-nightly.timer
install -m 0644 "${script_dir}/systemd/sakiot-db-restore-test.timer" \
  /etc/systemd/system/sakiot-db-restore-test.timer
visudo -cf "${script_dir}/sudoers/sakiot-deploy"
install -m 0440 "${script_dir}/sudoers/sakiot-deploy" \
  /etc/sudoers.d/sakiot-deploy

if [[ ! -e /etc/sakiot/production.env ]]; then
  install -o root -g sakiot -m 0640 \
    "${script_dir}/production.env.example" /etc/sakiot/production.env
fi
if [[ ! -e /etc/sakiot/staging.env ]]; then
  install -o root -g sakiot -m 0640 \
    "${script_dir}/staging.env.example" /etc/sakiot/staging.env
fi

install -d -o sakiot -g sakiot -m 0700 /var/lib/sakiot/.ssh
authorized_keys="/var/lib/sakiot/.ssh/authorized_keys"
forced_options="restrict,command=\"${install_root}/ssh/forced-command\""
# Append instead of overwriting: re-running the installer must not revoke
# keys that were already authorized (e.g. a second operator or a rotated key
# added by hand).
entry="${forced_options} ${public_key}"
touch "${authorized_keys}"
if ! grep -qxF "${entry}" "${authorized_keys}"; then
  printf '%s\n' "${entry}" >>"${authorized_keys}"
fi
chown sakiot:sakiot "${authorized_keys}"
chmod 0600 "${authorized_keys}"

systemctl daemon-reload
backup_url="$(sed -n 's/^BACKUP_DATABASE_URL=//p' /etc/sakiot/production.env | head -n 1)"
age_recipient="$(sed -n 's/^AGE_RECIPIENT=//p' /etc/sakiot/production.env | head -n 1)"
age_key_file="$(sed -n 's/^AGE_KEY_FILE=//p' /etc/sakiot/production.env | head -n 1)"
b2_backup_remote="$(sed -n 's/^B2_BACKUP_REMOTE=//p' /etc/sakiot/production.env | head -n 1)"
rclone_config="$(sed -n 's/^RCLONE_CONFIG=//p' /etc/sakiot/production.env | head -n 1)"
rclone_config="${rclone_config:-/etc/sakiot/rclone.conf}"
if [[ -n "${backup_url}" && "${backup_url}" != *replace_me* \
      && "${age_recipient}" == age1* && -r "${age_key_file}" \
      && -n "${b2_backup_remote}" && "${b2_backup_remote}" != *replace-random* \
      && -r "${rclone_config}" && -x "$(command -v rclone || true)" ]]; then
  systemctl enable --now \
    sakiot-db-backup-hourly.timer \
    sakiot-db-backup-nightly.timer \
    sakiot-db-restore-test.timer
else
  echo "backup timers installed but not enabled; configure DB, age, B2 remote, and rclone credentials"
fi
echo "production + staging skeleton installed"
echo "edit /etc/sakiot/production.env before the first tag"
echo "edit /etc/sakiot/staging.env, create the sakiot_staging role and database (ops/README.md), before the first main push"
