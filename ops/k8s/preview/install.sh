#!/usr/bin/env bash
# Run separately from a reviewed checkout. Does not enable the Actions switch.
set -euo pipefail
umask 077
[[ $EUID == 0 && $# == 2 ]] || { echo "usage: sudo $0 PUBLIC_IPV4 ACME_EMAIL" >&2; exit 1; }
here=$(cd "$(dirname "$0")" && pwd)
conf=/etc/sakiot/k3s-preview
install -d -m 0700 "$conf" /var/lib/sakiot-k3s-previews
for tool in kubectl psql certbot nginx jq curl python3; do command -v "$tool" >/dev/null; done
python3 -c 'import ipaddress,sys; ipaddress.IPv4Address(sys.argv[1])' "$1"
if [[ ! -s "$conf/docker.json" ]]; then
    python3 -I - "$conf/docker.json" <<'PYTHON'
import base64, getpass, json, sys
from pathlib import Path
with open('/dev/tty') as tty:
    print("GHCR pull username: ", end="", flush=True)
    user = tty.readline().strip()
token = getpass.getpass("Read-only GHCR token: ")
if not user or not token:
    raise SystemExit("pull credentials required")
auth = base64.b64encode(f"{user}:{token}".encode()).decode()
Path(sys.argv[1]).write_text(json.dumps({"auths": {"ghcr.io": {"auth": auth}}}))
PYTHON
fi
jq -e '.auths["ghcr.io"].auth | length > 0' "$conf/docker.json" >/dev/null
chmod 0600 "$conf/docker.json"
[[ -s $conf/slots ]] || echo 1 >"$conf/slots"
# Current systemd ceilings with two 20-connection pools and one bot each,
# plus staging's lazy load-test pool and the listener/child connections.
[[ -s $conf/other-pools ]] || echo 62 >"$conf/other-pools"

# Explicit same-user rule and a reject fallback precede generic host rules.
# No changes to production/staging auth, listeners or connection limits.
pg() { runuser -u postgres -- psql -XqAt -d postgres -v ON_ERROR_STOP=1 -c "$1"; }
hba=$(pg "SHOW hba_file")
[[ $(pg "SHOW server_version_num") -ge 160000 ]]
fragment="$(dirname "$hba")/sakiot-k3s-previews.conf"
cat >"$fragment" <<'HBA'
host sameuser /^sakiot_kp_ 10.42.0.0/16 scram-sha-256
host all /^sakiot_kp_ all reject
HBA
chown postgres:postgres "$fragment"
line="include 'sakiot-k3s-previews.conf'"
introduced=false
if ! grep -Fxq "$line" "$hba"; then
    introduced=true
    cp -p "$hba" "$conf/pg_hba.before"
    sed -i "1i$line" "$hba"
fi
[[ $(head -1 "$hba") == "$line" ]]
if [[ $(pg "SELECT count(*) FROM pg_hba_file_rules WHERE error IS NOT NULL") != 0 ]]; then
    if "$introduced"; then cp -p "$conf/pg_hba.before" "$hba"; fi
    echo "Invalid pg_hba configuration, PostgreSQL was not reloaded" >&2
    exit 1
fi
[[ $(pg "SELECT pg_reload_conf()") == t ]]
kubectl apply -f "$here/priority.yaml"

token=$(sed -n 's/^CLOUDFLARE_API_TOKEN=//p' /etc/sakiot/preview-cloudflare.env)
[[ "$token" =~ ^[A-Za-z0-9_-]+$ ]]
printf 'dns_cloudflare_api_token = %s\n' "$token" >"$conf/certbot.ini"
cf() {
    printf 'header = "Authorization: Bearer %s"\n' "$token" |
        curl -fsS --max-time 25 --config - "$@"
}
api=https://api.cloudflare.com/client/v4/zones
zone=$(cf "$api?name=patrykstyla.com" | jq -er '.result[0].id')
records="$api/$zone/dns_records"
wildcard='*.preview.patrykstyla.com'
existing=$(cf "$records?type=A&name=%2A.preview.patrykstyla.com" | jq -ec 'select(.success).result')
if [[ "$existing" == '[]' ]]; then
    body=$(jq -nc --arg name "$wildcard" --arg ip "$1" '{type:"A",name:$name,content:$ip,proxied:false}')
    cf -H "Content-Type: application/json" -d "$body" "$records" | jq -e '.success' >/dev/null
elif ! jq -e --arg ip "$1" 'length==1 and .[0].content==$ip and .[0].proxied==false' <<<"$existing" >/dev/null; then
    echo "conflicting wildcard DNS record, left unchanged" >&2
    exit 1
fi
certbot certonly --dns-cloudflare --dns-cloudflare-credentials "$conf/certbot.ini" \
    --dns-cloudflare-propagation-seconds 60 --agree-tos --non-interactive \
    --keep-until-expiring --cert-name sakiot-previews -d "$wildcard" --email "$2" \
    --deploy-hook "nginx -t && systemctl reload nginx"

dest=/etc/nginx/conf.d/sakiot-k3s-previews.conf
had_config=false
if [[ -e $dest ]]; then
    cp "$dest" "$conf/nginx.before"
    had_config=true
fi
install -m 0644 "$here/nginx.conf" "$dest"
if ! nginx -t; then
    if "$had_config"; then
        install -m 0644 "$conf/nginx.before" "$dest"
    else
        mv "$dest" "$conf/nginx.failed"
    fi
    exit 1
fi
systemctl reload nginx
