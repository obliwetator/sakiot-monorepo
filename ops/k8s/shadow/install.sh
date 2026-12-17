#!/usr/bin/env bash
# One-time bootstrap. Does not launch a workload or restart staging.
set -euo pipefail
umask 077
[[ $EUID == 0 && $# == 1 ]] || { echo "usage: sudo $0 ACME_EMAIL" >&2; exit 1; }
here=$(cd "$(dirname "$0")" && pwd)
conf=/var/lib/sakiot-staging-shadow
host=staging-k3s.patrykstyla.com
preview=/etc/sakiot/k3s-preview
[[ -x /usr/local/lib/sakiot-deploy/k8s/shadow/shadow.py ]]
[[ -s $preview/docker.json && -s $preview/certbot.ini ]]
[[ $(cat "$preview/other-pools") == 62 && $(cat "$preview/slots") == 1 ]]
systemctl is-active --quiet sakiot-staging-web
getent ahostsv4 "$host" >/dev/null
install -d -m 0700 "$conf"
certbot certonly --dns-cloudflare --dns-cloudflare-credentials "$preview/certbot.ini" \
    --dns-cloudflare-propagation-seconds 60 --agree-tos --non-interactive \
    --keep-until-expiring --cert-name sakiot-staging-shadow -d "$host" --email "$1" \
    --deploy-hook "nginx -t && systemctl reload nginx"
pg() { runuser -u postgres -- psql -XqAt -d postgres -v ON_ERROR_STOP=1 -c "$1"; }
# shellcheck source=install-hba.sh
( . "$here/install-hba.sh" )

dest=/etc/nginx/conf.d/sakiot-staging-shadow.conf
previous=false
if [[ -f $dest ]]; then
    cp -p "$dest" "$conf/nginx.before"
    previous=true
fi
install -m 0644 "$here/nginx.conf" "$dest"
if ! nginx -t; then
    if "$previous"; then
        cp -p "$conf/nginx.before" "$dest"
    else
        mv "$dest" "$conf/nginx.failed"
    fi
    exit 1
fi
systemctl reload nginx

# Systemd reads this last on the next CI web deployment.
dropin=/etc/systemd/system/sakiot-staging-web.service.d
install -d -m 0755 "$dropin"
echo DB_MAX_CONNECTIONS=8 >"$conf/web-pool.env"
printf '[Service]\nEnvironmentFile=%s/web-pool.env\n' "$conf" >"$dropin/90-shadow-pool.conf"
chmod 0644 "$dropin/90-shadow-pool.conf"
systemctl daemon-reload
touch /etc/sakiot/staging-shadow.lock
chown root:sakiot /etc/sakiot/staging-shadow.lock
chmod 0640 /etc/sakiot/staging-shadow.lock
echo "Ready for the next systemd staging web deployment through CI."
