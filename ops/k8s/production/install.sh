#!/usr/bin/env bash
# Operator setup only. No application workloads, traffic changes or new TLS certs.
set -euo pipefail
[[ $EUID == 0 && $# == 0 ]] || { echo "usage: sudo $0" >&2; exit 1; }
umask 077
here=$(cd "$(dirname "$0")" && pwd)
state=/var/lib/sakiot-k3s-production
bundles=/var/lib/sakiot-production-bundles
[[ -x /usr/local/lib/sakiot-deploy/k8s/production/production.py ]]
[[ -f /etc/sakiot/staging-k3s.active && -s /etc/sakiot/k3s-preview/docker.json ]]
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
if [[ ! -e /etc/sakiot/production-k3s.lock ]]; then
    install -o root -g sakiot -m 0640 /dev/null /etc/sakiot/production-k3s.lock
fi
exec 8</etc/sakiot/production-k3s.lock
flock -x 8
nginx -t
pg() { runuser -u postgres -- psql -XqAt -d postgres -v ON_ERROR_STOP=1 -c "$1"; }
if (( $(pg 'SHOW max_connections') < 150 )); then
    echo "Raise PostgreSQL to 150 connections first, see README.md. Below that a draining bot blocks rollback." >&2
    exit 1
fi
hba=$(pg 'SHOW hba_file')
[[ $(head -n 1 "$hba") == 'include sakiot-k3s-previews.conf' ]]
[[ $(sed -n '2p' "$hba") == 'host sakiot_staging sakiot_staging 10.42.0.0/16 scram-sha-256' ]]
rule='host sakiot_rouvas sakiot 10.42.0.0/16 scram-sha-256'
if ! grep -Fxq "$rule" "$hba"; then
    cp -p "$hba" "$state/pg_hba.before"
    sed -i "2a$rule" "$hba"
    if ! errors=$(pg 'SELECT count(*) FROM pg_hba_file_rules WHERE error IS NOT NULL') || [[ $errors != 0 ]]; then
        cp -p "$state/pg_hba.before" "$hba"
        echo "Invalid production HBA configuration, restored original" >&2
        exit 1
    fi
fi
[[ $(sed -n '3p' "$hba") == "$rule" && $(pg 'SELECT pg_reload_conf()') == t ]]
kubectl apply -f "$here/priority.yaml"
echo "Prepared production storage, priority and DB access. Production ownership unchanged."
