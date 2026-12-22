#!/usr/bin/env bash
set -euo pipefail

test_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
temporary="$(mktemp -d)"
trap 'rm -rf "${temporary}"' EXIT

mkdir -p "${temporary}/ops/ssh"
cp "${test_dir}/../ssh/forced-command" "${temporary}/ops/ssh/forced-command"
sed -i "s|/etc/sakiot/production-k3s|${temporary}/production|g" "${temporary}/ops/ssh/forced-command"
sed -i "s|/etc/sakiot/staging-shadow.lock|${temporary}/shadow.lock|g" "${temporary}/ops/ssh/forced-command"
sed -i "s|/etc/sakiot/staging-k3s.active|${temporary}/staging.active|g" "${temporary}/ops/ssh/forced-command"
cat >"${temporary}/ops/deploy" <<'EOF'
#!/usr/bin/env bash
printf '%s|%s\n' "${SAKIOT_GITHUB_TOKEN_STDIN:-0}" "$*"
EOF
chmod +x "${temporary}/ops/ssh/forced-command" "${temporary}/ops/deploy"

mkdir -p "${temporary}/bin"
cat >"${temporary}/bin/sudo" <<'EOF'
#!/usr/bin/env bash
shift
exec "$@"
EOF
chmod +x "${temporary}/bin/sudo"
cat >"${temporary}/ops/preview-slot.sh" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*"
EOF
chmod +x "${temporary}/ops/preview-slot.sh"

sha="0123456789abcdef0123456789abcdef01234567"
actual="$(
  SSH_ORIGINAL_COMMAND="release v1.2.3 ${sha}" \
    "${temporary}/ops/ssh/forced-command"
)"
[[ "${actual}" == "0|release v1.2.3 ${sha}" ]]

staging_actual="$(
  SSH_ORIGINAL_COMMAND="staging ${sha}" \
    "${temporary}/ops/ssh/forced-command"
)"
[[ "${staging_actual}" == "0|stage ${sha}" ]]

staging_ci_actual="$(
  SSH_ORIGINAL_COMMAND="staging-ci ${sha}" \
    "${temporary}/ops/ssh/forced-command"
)"
[[ "${staging_ci_actual}" == "1|stage-ci ${sha}" ]]

staging_prepare_actual="$(
  SSH_ORIGINAL_COMMAND="staging-ci ${sha} prepare v1.2.3" \
    "${temporary}/ops/ssh/forced-command"
)"
[[ "${staging_prepare_actual}" == "1|stage-ci ${sha} --prepare-production v1.2.3" ]]

release_ci_actual="$(
  SSH_ORIGINAL_COMMAND="release-ci v1.2.3 ${sha}" \
    "${temporary}/ops/ssh/forced-command"
)"
[[ "${release_ci_actual}" == "1|release-ci v1.2.3 ${sha}" ]]

release_promoted_actual="$(
  SSH_ORIGINAL_COMMAND="release-promoted v1.2.3 ${sha}" \
    "${temporary}/ops/ssh/forced-command"
)"
[[ "${release_promoted_actual}" == "1|release-promoted v1.2.3 ${sha}" ]]

rollback_actual="$(
  SSH_ORIGINAL_COMMAND="rollback v1.2.3 ${sha}" \
    "${temporary}/ops/ssh/forced-command"
)"
[[ "${rollback_actual}" == "1|rollback v1.2.3 ${sha}" ]]

# The preview key: preview verbs only.
digest="0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
preview_upload_actual="$(
  SSH_ORIGINAL_COMMAND="preview-upload clip-editor ${sha} ${digest}" \
    "${temporary}/ops/ssh/forced-command" preview
)"
[[ "${preview_upload_actual}" == "0|preview-upload clip-editor ${sha} ${digest}" ]]

preview_ci_actual="$(
  SSH_ORIGINAL_COMMAND="preview-ci clip-editor ${sha}" \
    "${temporary}/ops/ssh/forced-command" preview
)"
[[ "${preview_ci_actual}" == "1|preview-ci clip-editor ${sha}" ]]

preview_up_actual="$(
  PATH="${temporary}/bin:${PATH}" \
  SSH_ORIGINAL_COMMAND="preview-up clip-editor" \
    "${temporary}/ops/ssh/forced-command" preview
)"
[[ "${preview_up_actual}" == "clip-editor" ]]

preview_remove_actual="$(
  PATH="${temporary}/bin:${PATH}" \
  SSH_ORIGINAL_COMMAND="preview-remove clip-editor" \
    "${temporary}/ops/ssh/forced-command" preview
)"
[[ "${preview_remove_actual}" == "clip-editor --remove" ]]

mkdir -p "${temporary}/ops/k8s/preview"
cp "${temporary}/ops/preview-slot.sh" "${temporary}/ops/k8s/preview/preview.py"
for action in deploy rollback remove; do
  actual="$(PATH="${temporary}/bin:${PATH}" \
    SSH_ORIGINAL_COMMAND="preview-k3s-${action} one ${digest}" \
    "${temporary}/ops/ssh/forced-command" preview)"
  [[ "$actual" == "${action} one ${digest}" ]]
done
for bad in "deploy ../other" "deploy one --help" "get production"; do
  if PATH="${temporary}/bin:${PATH}" SSH_ORIGINAL_COMMAND="preview-k3s-${bad} ${digest}" \
      "${temporary}/ops/ssh/forced-command" preview >/dev/null 2>&1; then
    echo "unexpected k3s command accepted" >&2
    exit 1
  fi
done

# Neither key reaches the other's verbs.
for command in \
  "release v1.2.3 ${sha}" \
  "release-ci v1.2.3 ${sha}" \
  "release-promoted v1.2.3 ${sha}" \
  "rollback v1.2.3 ${sha}" \
  "staging ${sha}" \
  "staging-ci ${sha}" \
  "staging-ci ${sha} prepare v1.2.3"; do
  if SSH_ORIGINAL_COMMAND="${command}" \
    "${temporary}/ops/ssh/forced-command" preview >/dev/null 2>&1; then
    echo "the preview key reached '${command}'" >&2
    exit 1
  fi
done
for command in \
  "preview-upload clip-editor ${sha} ${digest}" \
  "preview-ci clip-editor ${sha}" \
  "preview-k3s-deploy one ${digest}" \
  "preview-k3s-remove one ${digest}" \
  "preview-k3s-rollback one ${digest}" \
  "preview-up clip-editor" \
  "preview-remove clip-editor"; do
  if PATH="${temporary}/bin:${PATH}" SSH_ORIGINAL_COMMAND="${command}" \
    "${temporary}/ops/ssh/forced-command" >/dev/null 2>&1; then
    echo "the deploy key reached '${command}'" >&2
    exit 1
  fi
done

if SSH_ORIGINAL_COMMAND="staging ${sha}" \
  "${temporary}/ops/ssh/forced-command" other >/dev/null 2>&1; then
  echo "forced command accepted an unknown key" >&2
  exit 1
fi

if SSH_ORIGINAL_COMMAND="preview-upload clip-editor ${sha} ${digest}; id" \
  "${temporary}/ops/ssh/forced-command" preview >/dev/null 2>&1; then
  echo "forced command accepted shell metacharacters in preview-upload" >&2
  exit 1
fi

if SSH_ORIGINAL_COMMAND="staging ${sha}; id" \
  "${temporary}/ops/ssh/forced-command" >/dev/null 2>&1; then
  echo "forced command accepted shell metacharacters in staging verb" >&2
  exit 1
fi

if SSH_ORIGINAL_COMMAND="staging main" \
  "${temporary}/ops/ssh/forced-command" >/dev/null 2>&1; then
  echo "forced command accepted non-sha staging ref" >&2
  exit 1
fi

if SSH_ORIGINAL_COMMAND="preview-up Bad_Slot" \
  "${temporary}/ops/ssh/forced-command" preview >/dev/null 2>&1; then
  echo "forced command accepted invalid slot name in preview-up" >&2
  exit 1
fi

if SSH_ORIGINAL_COMMAND="preview-remove 'x; rm -rf /'" \
  "${temporary}/ops/ssh/forced-command" preview >/dev/null 2>&1; then
  echo "forced command accepted shell metacharacters in preview-remove" >&2
  exit 1
fi

if SSH_ORIGINAL_COMMAND="release v1.2.3 ${sha}; id" \
  "${temporary}/ops/ssh/forced-command" >/dev/null 2>&1; then
  echo "forced command accepted shell metacharacters" >&2
  exit 1
fi

if SSH_ORIGINAL_COMMAND="bash" \
  "${temporary}/ops/ssh/forced-command" >/dev/null 2>&1; then
  echo "forced command accepted interactive shell" >&2
  exit 1
fi

# Test the opt-in path with a temporary lock and stub helper only.
mkdir -p "${temporary}/ops/k8s/shadow"
cat >"${temporary}/ops/k8s/shadow/shadow.py" <<'STUB'
#!/usr/bin/env bash
if [[ $1 == before-primary ]]; then
  echo parked
  exit 0
fi
echo "$*"
STUB
chmod +x "${temporary}/ops/k8s/shadow/shadow.py"
touch "${temporary}/shadow.lock"
for action in deploy check park; do
  actual="$(PATH="${temporary}/bin:${PATH}" SSH_ORIGINAL_COMMAND="staging-shadow-$action" \
    "${temporary}/ops/ssh/forced-command")"
  [[ $actual == "$action" ]]
  if PATH="${temporary}/bin:${PATH}" SSH_ORIGINAL_COMMAND="staging-shadow-$action" \
      "${temporary}/ops/ssh/forced-command" preview 2>/dev/null; then exit 1; fi
done
for bad in before-primary "deploy extra" "park; id" remove; do
  if PATH="${temporary}/bin:${PATH}" SSH_ORIGINAL_COMMAND="staging-shadow-$bad" \
      "${temporary}/ops/ssh/forced-command" 2>/dev/null; then exit 1; fi
done
actual="$(PATH="${temporary}/bin:${PATH}" SSH_ORIGINAL_COMMAND="staging-ci $sha prepare v1.2.3" \
    "${temporary}/ops/ssh/forced-command")"
[[ "$actual" == $'parked\n'"1|stage-ci $sha --prepare-production v1.2.3" ]]

mkdir -p "${temporary}/ops/k8s/staging"
cp "${temporary}/ops/preview-slot.sh" "${temporary}/ops/k8s/staging/staging.py"
touch "${temporary}/staging.active"
for action in cutover deploy verify rollback fallback; do
  actual="$(PATH="${temporary}/bin:${PATH}" SSH_ORIGINAL_COMMAND="staging-k3s-${action}" \
    "${temporary}/ops/ssh/forced-command")"
  [[ "$actual" == "$action" ]]
  if PATH="${temporary}/bin:${PATH}" SSH_ORIGINAL_COMMAND="staging-k3s-${action}" \
      "${temporary}/ops/ssh/forced-command" preview >/dev/null 2>&1; then
    exit 1
  fi
done
for command in "staging-k3s-deploy extra" "staging-k3s-cutover; id" "staging-shadow-deploy" \
    "staging $sha" "staging-ci $sha" "staging-ci $sha prepare v1.2.3"; do
  if PATH="${temporary}/bin:${PATH}" SSH_ORIGINAL_COMMAND="$command" \
      "${temporary}/ops/ssh/forced-command" >/dev/null 2>&1; then
    echo "unexpected staging command accepted during ownership transfer" >&2
    exit 1
  fi
done
[[ $(SSH_ORIGINAL_COMMAND="release-ci v1.2.3 $sha" "${temporary}/ops/ssh/forced-command") == "1|release-ci v1.2.3 $sha" ]]

mkdir -p "${temporary}/ops/k8s/production"
cp "${temporary}/ops/preview-slot.sh" "${temporary}/ops/k8s/production/production.py"
touch "${temporary}/production.lock"
for action in preflight candidate cutover deploy verify rollback fallback; do
  actual="$(PATH="${temporary}/bin:${PATH}" SSH_ORIGINAL_COMMAND="production-k3s-${action}" \
    "${temporary}/ops/ssh/forced-command")"
  [[ "$actual" == "$action" ]]
  if PATH="${temporary}/bin:${PATH}" SSH_ORIGINAL_COMMAND="production-k3s-${action}" \
      "${temporary}/ops/ssh/forced-command" preview >/dev/null 2>&1; then exit 1; fi
done
touch "${temporary}/production.active"
for command in "production-k3s-deploy extra" "production-k3s-cutover; id" "production-k3s-exec" \
    "release v1.2.3 $sha" "release-ci v1.2.3 $sha" "release-promoted v1.2.3 $sha" \
    "rollback v1.2.3 $sha" "rollback v1.2.3 $sha --allow-schema-mismatch"; do
  if PATH="${temporary}/bin:${PATH}" SSH_ORIGINAL_COMMAND="$command" \
      "${temporary}/ops/ssh/forced-command" >/dev/null 2>&1; then exit 1; fi
done
