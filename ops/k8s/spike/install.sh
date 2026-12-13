#!/usr/bin/env bash
# Phase 0 of .claude/k3s-plan.md: installs k3s, pinned, beside Docker, behind
# its own nftables guard (cluster/k3s-guard.nft).
# Run as root from a copy of ops/k8s: sudo bash spike/install.sh
# Then run spike/check.sh. Undo everything with spike/cleanup.sh --uninstall.
set -euo pipefail

K3S_VERSION="v1.37.3+k3s1"

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "${here}/lib.sh"
cluster_dir="${here}/../cluster"

require_root
if [[ -e /usr/local/bin/k3s ]]; then
  echo "k3s is already installed" >&2
  exit 1
fi
if [[ ! -x /usr/sbin/nft ]]; then
  echo "nft is missing (apt install nftables)" >&2
  exit 1
fi

# The install changes iptables and loads kernel modules. The production bot
# uses the host's network, so a call should not notice, but don't find out
# during one.
live="$(live_recordings production)"
if [[ "${live}" != 0 && "${FORCE:-0}" != 1 ]]; then
  echo "production has ${live} recording(s) in progress; run when the calls end (or FORCE=1)" >&2
  exit 1
fi

install -d -m 0755 "${SPIKE_OUT}"
echo "recording the host before the install"
snapshot "${SPIKE_OUT}/before"

# The guard first: k3s's API server and kubelet listen on every address, and
# this host has no other firewall. k3s.service requires the guard.
echo "loading the k3s guard"
nft -c -f "${cluster_dir}/k3s-guard.nft"
install -m 0644 "${cluster_dir}/k3s-guard.nft" /etc/k3s-guard.nft
install -m 0644 "${cluster_dir}/k3s-guard.service" /etc/systemd/system/k3s-guard.service
install -d -m 0755 /etc/systemd/system/k3s.service.d
install -m 0644 "${cluster_dir}/k3s-guard.conf" /etc/systemd/system/k3s.service.d/k3s-guard.conf
systemctl daemon-reload
systemctl enable --now k3s-guard.service
nft list table inet k3s_guard >/dev/null

install -d -m 0755 /etc/rancher/k3s
install -m 0600 "${cluster_dir}/k3s-config.yaml" /etc/rancher/k3s/config.yaml
install -m 0600 "${cluster_dir}/pod-security.yaml" /etc/rancher/k3s/pod-security.yaml

# The installer from the same tag as the binary. It checks the binary's
# SHA-256 against the release's checksum file.
installer="${SPIKE_OUT}/install-k3s.sh"
curl -fsSL "https://raw.githubusercontent.com/k3s-io/k3s/${K3S_VERSION/+/%2B}/install.sh" -o "${installer}"
INSTALL_K3S_VERSION="${K3S_VERSION}" sh "${installer}"

echo "waiting for the node and the system components"
for _ in $(seq 1 90); do
  k3s kubectl get nodes -o name 2>/dev/null | grep -q . && break
  sleep 2
done
k3s kubectl wait --for=condition=Ready node --all --timeout=180s
wait_for_system

snapshot "${SPIKE_OUT}/after-install"
chmod -R a+rX "${SPIKE_OUT}"

k3s --version | head -n 1
echo "new listening sockets:"
comm -13 "${SPIKE_OUT}/before/listening.txt" "${SPIKE_OUT}/after-install/listening.txt"
echo "installed; now run: sudo bash ${here}/check.sh"
