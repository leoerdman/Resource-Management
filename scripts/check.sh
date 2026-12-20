#!/usr/bin/env bash
# Полная проверка workspace одной командой: fmt → clippy → test.
#
# apps/rmon-app/src-tauri не собирается без sidecar (tauri.conf.json externalBin), поэтому
# сначала готовим его из rmon-cli тем же способом, что и сборка бандла (prepare-sidecar.mjs).
# Проверка не трогает исходники src-tauri и не собирает сам бандл.
set -euo pipefail
cd "$(dirname "$0")/.."

node scripts/prepare-sidecar.mjs

cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace