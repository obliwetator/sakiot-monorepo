#!/usr/bin/env bash
# Removes what the phase 0 spike left behind.
#   sudo bash spike/cleanup.sh               test objects only; k3s stays
#   sudo bash spike/cleanup.sh --uninstall   also k3s, its guard and config
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "${here}/lib.sh"

require_root

if command -v k3s >/dev/null; then
  k3s kubectl delete namespace k3s-spike --ignore-not-found --wait=true
  k3s kubectl delete pv k3s-spike-data --ignore-not-found
fi
docker rm -f k3s-spike-echo >/dev/null 2>&1 || true
rm -rf /var/lib/k3s-spike

if [[ "${1:-}" == "--uninstall" ]]; then
  # The uninstaller removes k3s's own iptables chains and keeps everyone
  # else's (Docker).
  if [[ -x /usr/local/bin/k3s-uninstall.sh ]]; then
    /usr/local/bin/k3s-uninstall.sh
  fi
  # Stopping the guard deletes its table.
  systemctl disable --now k3s-guard.service 2>/dev/null || true
  rm -f /etc/systemd/system/k3s-guard.service /etc/k3s-guard.nft
  rm -rf /etc/systemd/system/k3s.service.d
  systemctl daemon-reload
  rm -rf /etc/rancher "${SPIKE_OUT}"
  echo "k3s removed. Check Docker: docker ps; curl -s 127.0.0.1:9090/api/v1/targets"
fi
