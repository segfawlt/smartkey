#!/usr/bin/env bash
set -euo pipefail

export PATH="$HOME/.cargo/bin:$PATH"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

echo "Building smartkey-gui release binary..."
cargo build --release --manifest-path "${ROOT}/crates/smartkey-gui/Cargo.toml"

BIN_DIR="${XDG_BIN_HOME:-$HOME/.local/bin}"
APP_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
mkdir -p "${BIN_DIR}" "${APP_DIR}"

CARGO_OUT_DIR="${CARGO_TARGET_DIR:-${ROOT}/crates/smartkey-gui/target}"
install -m 755 "${CARGO_OUT_DIR}/release/smartkey-gui" "${BIN_DIR}/smartkey-gui"
install -m 644 "${ROOT}/packaging/linux/smartkey-gui.desktop" "${APP_DIR}/smartkey-gui.desktop"

echo "Installed smartkey-gui locally:"
echo "  Binary:  ${BIN_DIR}/smartkey-gui"
echo "  Desktop: ${APP_DIR}/smartkey-gui.desktop"
