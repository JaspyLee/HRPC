#!/usr/bin/env bash
set -euo pipefail

# Build ultralite headless static ARM64 binaries for hrpc-rpi-os (Zero 2 W / RPi 4 / RPi 5).
# Includes pure-Rust Bluetti Elite 300 telemetry & off-grid policy (zero C/BlueZ/OpenSSL deps).

TARGET="${TARGET:-aarch64-unknown-linux-musl}"
OUT_DIR="${OUT_DIR:-target/${TARGET}/release}"

if command -v cargo-zigbuild >/dev/null 2>&1; then
  BUILDER=(cargo zigbuild)
elif command -v cross >/dev/null 2>&1; then
  BUILDER=(cross build)
else
  BUILDER=(cargo build)
fi

echo "[hrpc-rpi-os] Building hrpc-edge, hrpcctl, and hrpcd (rpi-minimal) for ${TARGET}..."
"${BUILDER[@]}" --release --target "${TARGET}" -p hrpc-edge -p hrpcctl
"${BUILDER[@]}" --release --target "${TARGET}" -p hrpcd --no-default-features --features rpi-minimal

echo "[hrpc-rpi-os] Built artifacts:"
for bin in hrpc-edge hrpcd hrpcctl; do
  path="${OUT_DIR}/${bin}"
  if [[ -f "${path}" ]]; then
    ls -lh "${path}"
    if command -v file >/dev/null 2>&1; then
      file "${path}"
    fi
  fi
done
