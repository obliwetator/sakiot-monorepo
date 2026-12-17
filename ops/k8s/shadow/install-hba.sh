#!/bin/sh
# Sourced by install.sh and by the disposable PostgreSQL rehearsal.
# Keep the preview installer's mandatory first include at the top.
hba=$(pg 'SHOW hba_file')
first='include sakiot-k3s-previews.conf'
[ "$(head -n 1 "$hba")" = "$first" ] || { echo "Check preview HBA first" >&2; exit 1; }
rule='host sakiot_staging sakiot_staging 10.42.0.0/16 scram-sha-256'
if ! grep -Fxq "$rule" "$hba"; then
    backup="${conf:?}/pg_hba.before"
    cp -p "$hba" "$backup"
    sed -i "1a$rule" "$hba"
    if ! errors=$(pg 'SELECT count(*) FROM pg_hba_file_rules WHERE error IS NOT NULL') || [ "$errors" != 0 ]; then
        cp -p "$backup" "$hba"
        echo "Invalid staging HBA rule, restored original file" >&2
        exit 1
    fi
fi
[ "$(sed -n '2p' "$hba")" = "$rule" ]
[ "$(pg 'SELECT pg_reload_conf()')" = t ]
