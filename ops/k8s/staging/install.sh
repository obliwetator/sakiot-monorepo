#!/usr/bin/env bash
# Offline preparation only. Keep traffic and migration ownership unchanged.
set -euo pipefail
[[ $EUID == 0 && $# == 0 ]] || { echo "usage: sudo $0" >&2; exit 1; }
umask 077
state=/var/lib/sakiot-k3s-staging
bundles=/var/lib/sakiot-staging-bundles
for bin in setpriv systemd-run python3 psql kubectl nginx docker curl; do command -v "$bin" >/dev/null; done
[[ -x /usr/local/lib/sakiot-deploy/k8s/staging/staging.py ]]
[[ -f /etc/sakiot/staging-shadow.lock && -s /etc/sakiot/k3s-preview/docker.json ]]
[[ -s /var/lib/sakiot-staging-shadow/web-pool.env ]]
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
nginx -t
echo "Prepared staging storage. No workloads, units, DNS or traffic changed."
