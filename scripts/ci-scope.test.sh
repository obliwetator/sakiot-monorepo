#!/usr/bin/env bash
set -euo pipefail

assert_scope() {
  local name="$1"
  local rust="$2"
  local dsp="$3"
  local api_contract="$4"
  local frontend="$5"
  local ops="$6"
  shift 6

  local actual
  local expected
  actual="$(printf '%s\n' "$@" | scripts/ci-scope.sh)"
  expected="$(
    printf 'rust=%s\ndsp=%s\napi_contract=%s\nfrontend=%s\nops=%s' \
      "${rust}" "${dsp}" "${api_contract}" "${frontend}" "${ops}"
  )"

  if [[ "${actual}" != "${expected}" ]]; then
    printf 'scope case failed: %s\nexpected:\n%s\nactual:\n%s\n' \
      "${name}" "${expected}" "${actual}" >&2
    return 1
  fi
}

assert_scope \
  "frontend only" \
  false false false true false \
  "sakiot-stage/src/features/audio-dashboard/AudioEventTimeline.tsx"

assert_scope \
  "rust service only" \
  true false false false false \
  "fbi-agent/src/main.rs"

assert_scope \
  "vendored songbird" \
  true false false false false \
  "vendor/songbird/src/driver/tasks/ws.rs"

assert_scope \
  "vendored songbird test script" \
  true false false false false \
  "scripts/test-vendored-songbird.sh"

assert_scope \
  "web API contract" \
  true false true false false \
  "web-server/src/audio/sessions.rs"

assert_scope \
  "generated frontend API contract" \
  false false true true false \
  "sakiot-stage/src/api/openapi.ts"

assert_scope \
  "protobuf contract" \
  true false true false false \
  "sakiot-proto/proto/voice.proto"

assert_scope \
  "deploy engine" \
  true false false false true \
  "ops/sakiot-deploy/src/deploy.rs"

assert_scope \
  "development CLI" \
  true false false false true \
  "ops/sakiot-dev/src/cli.rs"

assert_scope \
  "env examples feed the deploy engine's tests" \
  true false false false true \
  "ops/production.env.example"

assert_scope \
  "mixed frontend and rust" \
  true false false true false \
  "sakiot-stage/src/index.tsx" \
  "sakiot-storage/src/lib.rs"

assert_scope \
  "shared waveform peaks crate" \
  true false false false false \
  "sakiot-peaks/src/lib.rs"

assert_scope \
  "live HLS crate" \
  true false false false false \
  "sakiot-hls/src/index.rs"

assert_scope \
  "shared permissions crate" \
  true false false false false \
  "sakiot-permissions/src/access.rs"

assert_scope \
  "docs only" \
  false false false false false \
  "README.md" \
  "docs/operations.md"

assert_scope \
  "unknown path fails closed" \
  true true true true true \
  "compose.dev.yml"

assert_scope \
  "workflows run the injection guard" \
  false false false false true \
  ".github/workflows/deploy-staging.yml" \
  ".github/workflows/cache-cleanup.yml"

assert_scope \
  "ci.yml runs every suite its jobs define" \
  true true true true true \
  ".github/workflows/ci.yml"

assert_scope \
  "other GitHub config only" \
  false false false false false \
  ".github/dependabot.yml"

assert_scope \
  "OpenAPI generator toolchain" \
  false false true true false \
  "sakiot-stage/scripts/codegen/package.json" \
  "sakiot-stage/scripts/codegen/bun.lock"

assert_scope \
  "shared DSP" \
  true true false true false \
  "sakiot-dsp/src/lib.rs" \
  "sakiot-dsp/pkg/sakiot_dsp_bg.wasm"

assert_scope \
  "workspace manifest also lints the wasm feature" \
  true true true false false \
  "Cargo.toml" \
  "Cargo.lock"

assert_scope \
  "toolchain also builds the WASM" \
  true true false true false \
  "rust-toolchain.toml"

assert_scope \
  "Cargo config also builds the WASM" \
  true true false true false \
  ".cargo/config.toml"

assert_scope \
  "Clippy config also lints the wasm feature" \
  true true false false false \
  "clippy.toml"

assert_scope \
  "the dependency policy runs with the Rust checks" \
  true false false false false \
  "deny.toml"

assert_scope \
  "Git hooks run the hook tests" \
  false false false false true \
  ".githooks/pre-commit" \
  ".githooks/pre-push"

echo "ci-scope tests passed"
