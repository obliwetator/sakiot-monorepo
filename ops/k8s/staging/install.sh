#!/usr/bin/env bash
# Preparation only, safe to rerun. Keep traffic and migration ownership unchanged.
set -euo pipefail
[[ $EUID == 0 && $# == 0 ]] || { echo "usage: sudo $0" >&2; exit 1; }
umask 077
here=$(cd "$(dirname "$0")" && pwd)
state=/var/lib/sakiot-k3s-staging
bundles=/var/lib/sakiot-staging-bundles
for bin in setpriv systemd-run python3 psql kubectl nginx docker curl; do command -v "$bin" >/dev/null; done
[[ -x /usr/local/lib/sakiot-deploy/k8s/staging/staging.py ]]
[[ -s /etc/sakiot/k3s-preview/docker.json ]]
[[ ! -L $state && ! -L $bundles ]]
install -d -m 0700 "$state"
if [[ ! -e "$state/config-key" ]]; then
    head -c 32 /dev/urandom >"$state/config-key"
fi
[[ $(stat -c %s "$state/config-key") == 32 ]]
if [[ ! -d $bundles ]]; then
    install -d -o 10001 -g 10001 -m 0755 "$bundles"
fi
[[ $(stat -c %u "$bundles") == 10001 ]]

# The next two paths carry the name of the rehearsal that first made them.
# The deploy helper, the SSH entry point and the systemd unit all read them.
conf=/var/lib/sakiot-staging-shadow
install -d -m 0700 "$conf"
pg() { runuser -u postgres -- psql -XqAt -d postgres -v ON_ERROR_STOP=1 -c "$1"; }
# shellcheck source=install-hba.sh
( . "$here/install-hba.sh" )
# The connection budget counts on this pool. systemd reads it when the unit next starts.
dropin=/etc/systemd/system/sakiot-staging-web.service.d
install -d -m 0755 "$dropin"
echo DB_MAX_CONNECTIONS=8 >"$conf/web-pool.env"
printf '[Service]\nEnvironmentFile=%s/web-pool.env\n' "$conf" >"$dropin/90-shadow-pool.conf"
chmod 0644 "$dropin/90-shadow-pool.conf"
systemctl daemon-reload
touch /etc/sakiot/staging-shadow.lock
chown root:sakiot /etc/sakiot/staging-shadow.lock
chmod 0640 /etc/sakiot/staging-shadow.lock

nginx -t
echo "Prepared staging storage, database access and locks. No workloads, DNS or traffic changed."
