#!/usr/bin/env bash
# Run the tests of our patch to the vendored songbird (vendor/README.md).
#
# vendor/ sits outside the workspace, so `cargo nextest run` never reaches
# these tests. They build songbird on its own, with its own Cargo.lock. The
# published crate leaves out upstream's test media, and one of its unit tests
# embeds resources/loop.wav at compile time, so the tests run from a copy that
# has an empty stand-in for it. Only the patch's tests run; none of them reads
# media.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "${work}"' EXIT

cp -a "${repo_root}/vendor/songbird" "${work}/songbird"
mkdir -p "${work}/songbird/resources"
: >"${work}/songbird/resources/loop.wav"

# Run from the repository root so rustup picks the pinned toolchain from
# rust-toolchain.toml. The copy is its own workspace, so its own lockfile
# applies.
cd "${repo_root}"
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${repo_root}/target/vendor-songbird}" \
  cargo test \
  --manifest-path "${work}/songbird/Cargo.toml" \
  --locked \
  --lib \
  --features receive \
  -- driver::tasks::message driver::dave_drops driver::tasks::udp_rx
