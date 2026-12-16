#!/bin/sh
# Sourced by the installer and the disposable rehearsal with pg() and conf set.
backup="${conf:?}/pg_hba.before"
hba=$(pg "SHOW hba_file")
[ "$(pg "SHOW server_version_num")" -ge 160000 ]
fragment="$(dirname "$hba")/sakiot-k3s-previews.conf"
cat >"$fragment" <<'HBA'
host sameuser /^sakiot_kp_ 10.42.0.0/16 scram-sha-256
host all /^sakiot_kp_ all reject
HBA
chown postgres:postgres "$fragment"
line="include ${fragment##*/}"
introduced=false
if ! grep -Fxq "$line" "$hba"; then
    introduced=true
    cp -p "$hba" "$backup"
    sed -i "1i$line" "$hba"
fi
[ "$(head -n 1 "$hba")" = "$line" ]
# Report locations only. Authentication options can contain secrets.
if ! errors=$(pg "SELECT file_name, line_number FROM pg_hba_file_rules WHERE error IS NOT NULL") || [ -n "$errors" ]; then
    if "$introduced"; then cp -p "$backup" "$hba"; fi
    echo "Invalid pg_hba configuration, PostgreSQL was not reloaded" >&2
    if [ -n "$errors" ]; then printf 'File and line:\n%s\n' "$errors" >&2; fi
    exit 1
fi
[ "$(pg "SELECT pg_reload_conf()")" = t ]
