# Shared by the phase 0 spike scripts (.claude/k3s-plan.md). Sourced, not run.

SPIKE_OUT=/var/tmp/k3s-spike

# Recordings in progress in an environment (read-only query).
live_recordings() {
  local url scheme creds rest
  url="$(sed -n 's/^DATABASE_URL=//p' "/etc/sakiot/$1.env" | head -n 1)"
  url="${url%\"}"
  url="${url#\"}"
  scheme="${url%%://*}"
  creds="${url#*://}"
  creds="${creds%%@*}"
  rest="${url#*@}"
  PGPASSWORD="${creds#*:}" PGOPTIONS="-c default_transaction_read_only=on" \
    psql -X -At -v ON_ERROR_STOP=1 "${scheme}://${creds%%:*}@${rest}" \
    -c "SELECT count(*) FROM live_audio_files"
}

# k3s creates its system Deployments a little after the node is Ready, so wait
# for each to exist before waiting for its rollout.
wait_for_system() {
  local deployment
  for deployment in coredns metrics-server local-path-provisioner; do
    for _ in $(seq 1 90); do
      k3s kubectl -n kube-system get deployment "${deployment}" >/dev/null 2>&1 && break
      sleep 2
    done
    k3s kubectl -n kube-system rollout status "deployment/${deployment}" --timeout=180s
  done
}

require_root() {
  if [[ ${EUID} -ne 0 ]]; then
    echo "run as root (sudo bash $0)" >&2
    exit 1
  fi
}

# Host state compared before and after: listening sockets, memory, Docker
# containers, Prometheus targets (Docker networking still works), and the
# Sakiot web servers.
snapshot() {
  local dir="$1"
  install -d -m 0755 "${dir}"
  ss -ltnuH | awk '{print $1, $5}' | sort -u >"${dir}/listening.txt"
  free -m >"${dir}/free.txt"
  docker ps --format '{{.Names}} {{.Status}}' | sed -E 's/ Up .*/ Up/' | sort >"${dir}/docker.txt"
  curl -sS --max-time 5 http://127.0.0.1:9090/api/v1/targets \
    | jq -r '.data.activeTargets[] | "\(.labels.job) \(.labels.instance) \(.health)"' \
    | sort >"${dir}/prometheus-targets.txt" \
    || echo "prometheus unreachable" >"${dir}/prometheus-targets.txt"
  local port
  for port in 8900 8901; do
    # 000 means no answer.
    printf '%s /livez %s\n' "${port}" \
      "$(curl -s --max-time 5 -o /dev/null -w '%{http_code}' "http://127.0.0.1:${port}/livez" || true)"
  done >"${dir}/sakiot-livez.txt"
}
