#!/usr/bin/env bash
set -euo pipefail

test_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
temporary="$(mktemp -d)"
trap 'rm -rf "${temporary}"' EXIT

mkdir -p "${temporary}/ops/ssh"
cp "${test_dir}/../ssh/forced-command" "${temporary}/ops/ssh/forced-command"
sed -i "s|/etc/sakiot/production-k3s|${temporary}/production|g" "${temporary}/ops/ssh/forced-command"
sed -i "s|/etc/sakiot/staging-shadow.lock|${temporary}/staging.lock|g" "${temporary}/ops/ssh/forced-command"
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
cat >"${temporary}/helper" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*"
EOF
chmod +x "${temporary}/helper"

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
mkdir -p "${temporary}/ops/k8s/preview"
cp "${temporary}/helper" "${temporary}/ops/k8s/preview/preview.py"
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
  "preview-k3s-deploy one ${digest}" \
  "preview-k3s-remove one ${digest}" \
  "preview-k3s-rollback one ${digest}"; do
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

# Retired verbs stay refused for either key.
for command in \
  "preview-upload clip-editor ${sha} ${digest}" \
  "preview-ci clip-editor ${sha}" \
  "preview-up clip-editor" \
  "preview-remove clip-editor" \
  "staging-shadow-deploy" \
  "staging-shadow-check" \
  "staging-shadow-park"; do
  for key in "" preview; do
    if PATH="${temporary}/bin:${PATH}" SSH_ORIGINAL_COMMAND="${command}" \
      "${temporary}/ops/ssh/forced-command" ${key:+"${key}"} >/dev/null 2>&1; then
      echo "forced command accepted the retired '${command}'" >&2
      exit 1
    fi
  done
done

# A legacy staging deploy waits for the lock that k3s operations hold.
touch "${temporary}/staging.lock"
exec 7<"${temporary}/staging.lock"
flock -x 7
if SSH_ORIGINAL_COMMAND="staging-ci $sha" \
  timeout 1 "${temporary}/ops/ssh/forced-command" 7<&- >/dev/null 2>&1; then
  echo "a legacy staging deploy ignored the staging lock" >&2
  exit 1
fi
exec 7<&-
actual="$(SSH_ORIGINAL_COMMAND="staging-ci $sha prepare v1.2.3" "${temporary}/ops/ssh/forced-command")"
[[ "$actual" == "1|stage-ci $sha --prepare-production v1.2.3" ]]

mkdir -p "${temporary}/ops/k8s/staging"
cp "${temporary}/helper" "${temporary}/ops/k8s/staging/staging.py"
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
for command in "staging-k3s-deploy extra" "staging-k3s-cutover; id" \
    "staging $sha" "staging-ci $sha" "staging-ci $sha prepare v1.2.3"; do
  if PATH="${temporary}/bin:${PATH}" SSH_ORIGINAL_COMMAND="$command" \
      "${temporary}/ops/ssh/forced-command" >/dev/null 2>&1; then
    echo "unexpected staging command accepted during ownership transfer" >&2
    exit 1
  fi
done
[[ $(SSH_ORIGINAL_COMMAND="release-ci v1.2.3 $sha" "${temporary}/ops/ssh/forced-command") == "1|release-ci v1.2.3 $sha" ]]

mkdir -p "${temporary}/ops/k8s/production"
cp "${temporary}/helper" "${temporary}/ops/k8s/production/production.py"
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
