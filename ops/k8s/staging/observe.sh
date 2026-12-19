#!/usr/bin/env bash
# Read-only evidence for a controlled staging speaker run. Keep output private.
set -euo pipefail
case "${1:-}" in
    leases)
        # Run as postgres on the host. Only read staging state, as its own role.
        PGOPTIONS="-c default_transaction_read_only=on -c statement_timeout=5000" \
        psql -X -qAt -v ON_ERROR_STOP=1 -d sakiot_staging <<'SQL'
SET ROLE sakiot_staging;
SELECT now(), b.release_id, b.instance_id, b.state, b.accepting_work,
       round(extract(epoch FROM now()-b.heartbeat_at), 1) AS heartbeat_age,
       count(v.guild_id) AS leases,
       round(extract(epoch FROM now()-min(v.heartbeat_at)), 1) AS oldest_lease_age,
       md5(string_agg(v.guild_id::text || '/' || v.started_at::text, ',' ORDER BY v.guild_id)) AS lease_set
FROM bot_instances b LEFT JOIN voice_session_leases v ON v.owner_instance_id=b.instance_id
WHERE b.pod_name IS NOT NULL AND (b.state <> 'stopped' OR v.guild_id IS NOT NULL)
GROUP BY b.instance_id ORDER BY b.started_at;
\watch 2
SQL
        ;;
    metrics)
        seconds=${2:?provide the test duration in seconds}
        [[ $seconds =~ ^[1-9][0-9]{1,4}$ ]] && ((seconds >= 60 && seconds <= 86400)) || exit 2
        at=$(date +%s)
        selector='job="otel-collector",exported_job="fbi-agent",deployment_environment="staging"'
        for metric in bot_up audio_packets_received_total audio_packets_dropped_total \
                      voice_dave_packets_dropped_total voice_receive_events_total guild_recorder_queue_depth; do
            case $metric in
                *_total) expression="sum by (instance_id,release_id,reason,event) (increase($metric{$selector}[${seconds}s]))" ;;
                *) expression="max by (instance_id,release_id) (max_over_time($metric{$selector}[${seconds}s]))" ;;
            esac
            curl -fsSG --max-time 12 --noproxy '*' http://127.0.0.1:9090/api/v1/query \
                --data-urlencode "query=$expression" --data-urlencode "time=$at" |
                jq -cer --arg metric "$metric" '
                  if .status!="success" then error("query failed")
                  elif (.data.result|length)==0 then {metric:$metric,missing:true}
                  else .data.result[] | {metric:$metric,labels:.metric,value:.value[1]} end'
        done
        ;;
    audio)
        # Use only the authorized, finalized Ogg track from the continuous speaker.
        test -f "${2:?provide a test recording}"
        ffprobe -v error -select_streams a:0 -show_entries packet=pts_time,duration_time -of csv=p=0 "$2" |
            awk -F, '$1 ~ /^-?[0-9]+\./ && $2 ~ /^[0-9]+\./ {
                if (n && ($1-end > 0.001 || end-$1 > 0.001)) print "packet discontinuity at", $1
                n++; end=$1+$2
            } END {if (!n) exit 1; print "packets", n, "end_seconds", end}'
        ffmpeg -nostdin -hide_banner -nostats -v info -i "$2" -map 0:a:0 \
            -af 'silencedetect=noise=-60dB:d=0.019' -f null - 2>&1 | sed -n '/silence_\|Error/p'
        ;;
    *) echo "usage: $0 leases | metrics SECONDS | audio TRACK.ogg" >&2; exit 2 ;;
esac
