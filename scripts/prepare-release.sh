#!/usr/bin/env bash
# Build and check both Linux packages locally. No tags, pushes or uploads.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
if (( $# )) || [[ -n "${WUWA_REGION:-}${CARGO_TARGET_DIR:-}${TAURI_CONFIG:-}" ]]; then
  echo 'Use a clean build environment. This command always checks both regions.' >&2
  exit 1
fi

npm run contract:check:all
npm test
cargo fmt --check --manifest-path src-tauri/Cargo.toml
for region in cn global; do
  npm run build -- --region "$region"
  (
    export WUWA_REGION="$region"
    if [[ "$region" == global ]]; then
      export CARGO_TARGET_DIR="$PWD/src-tauri/target/global"
    fi
    cargo clippy --locked --all-targets --manifest-path src-tauri/Cargo.toml
    cargo test --locked --manifest-path src-tauri/Cargo.toml
  )
done
npm run package -- --both
