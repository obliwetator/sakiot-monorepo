#!/usr/bin/env bash
# Phase 0 checks, after install.sh. Safe to re-run. Runs the probes, compares
# the host with its state before the install, removes its test objects, and
# writes everything to /var/tmp/k3s-spike/report.txt.
# Run as root: sudo bash spike/check.sh   (KEEP_SPIKE=1 keeps the test objects)
set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "${here}/lib.sh"

require_root
if ! command -v k3s >/dev/null; then
  echo "k3s is not installed; run install.sh first" >&2
  exit 1
fi

ns=k3s-spike
kc() { k3s kubectl "$@"; }
section() { printf '\n== %s\n' "$*"; }

remove_test_objects() {
  kc delete namespace "${ns}" --ignore-not-found --wait=true >/dev/null
  kc delete pv k3s-spike-data --ignore-not-found >/dev/null
  docker rm -f k3s-spike-echo >/dev/null 2>&1 || true
  rm -rf /var/lib/k3s-spike
}

install -d -m 0755 "${SPIKE_OUT}"
report="${SPIKE_OUT}/report.txt"
exec > >(tee "${report}") 2>&1

section "k3s"
wait_for_system
k3s --version | head -n 1
date -u '+%Y-%m-%dT%H:%M:%SZ'
kc get nodes -o wide
kc -n kube-system get pods -o wide

remove_test_objects
uid="$(id -u sakiot-staging)"
gid="$(id -g sakiot-staging)"
install -d -m 0755 /var/lib/k3s-spike
install -d -o "${uid}" -g "${gid}" -m 2770 /var/lib/k3s-spike/data

# A port Docker publishes on the gateway address, as the OTel collector would
# have to be for pods to reach it (today it is published on loopback only).
docker run -d --rm --name k3s-spike-echo --user 65534 \
  -p 172.18.0.1:18080:8080 python:3.13-alpine \
  python3 -m http.server 8080 --directory /tmp >/dev/null

node="$(kc get nodes -o jsonpath='{.items[0].metadata.name}')"
kc create namespace "${ns}" >/dev/null
kc -n "${ns}" create configmap probe --from-file=probe.py="${here}/probe.py" >/dev/null
sed -e "s/@NODE@/${node}/" -e "s/@UID@/${uid}/" -e "s/@GID@/${gid}/" "${here}/spike.yaml" \
  | kc apply -f -

section "Pod Security: both must be Forbidden (restricted is the default)"
kc -n "${ns}" run psa-privileged --image=python:3.13-alpine --restart=Never --dry-run=server \
  --overrides='{"apiVersion":"v1","spec":{"containers":[{"name":"psa-privileged","image":"python:3.13-alpine","securityContext":{"privileged":true}}]}}' 2>&1 | tail -n 2
kc -n "${ns}" run psa-hostpath --image=python:3.13-alpine --restart=Never --dry-run=server \
  --overrides='{"apiVersion":"v1","spec":{"containers":[{"name":"psa-hostpath","image":"python:3.13-alpine","volumeMounts":[{"name":"host","mountPath":"/host"}]}],"volumes":[{"name":"host","hostPath":{"path":"/"}}]}}' 2>&1 | tail -n 2

section "Probes from two restricted pods sharing one volume"
if ! kc -n "${ns}" wait --for=condition=complete job/probe --timeout=300s; then
  kc -n "${ns}" describe job/probe | tail -n 20
  kc -n "${ns}" get pods -o wide
fi
for pod in $(kc -n "${ns}" get pods -l job-name=probe -o name); do
  echo "-- ${pod}"
  kc -n "${ns}" logs "${pod}"
done

section "The shared volume, seen from the host"
ls -ln /var/lib/k3s-spike/data

section "Host to a Service by cluster DNS name (how nginx will route)"
kc -n "${ns}" rollout status deployment/echo --timeout=180s
service_ip="$(dig +short @10.43.0.10 "echo.${ns}.svc.cluster.local")"
echo "echo.${ns}.svc.cluster.local resolves to ${service_ip:-nothing}"
curl -sS --max-time 5 -o /dev/null -w 'GET http://%{remote_ip}:8080/ -> %{http_code}\n' "http://${service_ip}:8080/probe.py"

snapshot "${SPIKE_OUT}/now"

section "Docker containers (before install, now)"
diff "${SPIKE_OUT}/before/docker.txt" "${SPIKE_OUT}/now/docker.txt" && echo "unchanged"
section "Prometheus targets (Docker networking)"
diff "${SPIKE_OUT}/before/prometheus-targets.txt" "${SPIKE_OUT}/now/prometheus-targets.txt" && echo "unchanged"
cat "${SPIKE_OUT}/now/prometheus-targets.txt"
section "Sakiot web servers"
cat "${SPIKE_OUT}/now/sakiot-livez.txt"

section "Listening sockets added since before the install (the guard keeps them off eth0)"
comm -13 "${SPIKE_OUT}/before/listening.txt" "${SPIKE_OUT}/now/listening.txt"
section "The k3s guard"
systemctl is-active k3s-guard.service
nft list table inet k3s_guard
section "Loopback routing (kube-proxy may set route_localnet; KUBE-FIREWALL must drop martian 127/8)"
printf 'net.ipv4.conf.all.route_localnet = %s\n' "$(cat /proc/sys/net/ipv4/conf/all/route_localnet)"
iptables -S KUBE-FIREWALL 2>&1 | head -n 5

section "Memory (MiB, before install then now)"
cat "${SPIKE_OUT}/before/free.txt" "${SPIKE_OUT}/now/free.txt"
mib() { [[ "$1" =~ ^[0-9]+$ ]] && echo "$(( $1 / 1048576 )) MiB" || echo "unknown ($1)"; }
echo "k3s.service (server and containerd): $(mib "$(systemctl show k3s -p MemoryCurrent --value)")"
echo "kubepods.slice (all pods): $(mib "$(cat /sys/fs/cgroup/kubepods.slice/memory.current 2>/dev/null)")"
kc top node 2>&1

if [[ "${KEEP_SPIKE:-0}" != 1 ]]; then
  section "Removing the test objects"
  remove_test_objects
  echo "done"
fi

chmod -R a+rX "${SPIKE_OUT}"
echo
echo "report: ${report}"
