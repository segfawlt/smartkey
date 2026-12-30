#!/usr/bin/env bash
set -euo pipefail

BIN_DIR="${XDG_BIN_HOME:-${HOME}/.local/bin}"
DATA_DIR="${XDG_DATA_HOME:-${HOME}/.local/share}"
DICT_DIR="${DATA_DIR}/smartkey/dicts"
rm -f "${BIN_DIR}/smartkey" "${BIN_DIR}/smartkeyctl"
rm -f "${HOME}/.local/bin/smartkey" "${HOME}/.local/bin/smartkeyctl"
rm -f "${HOME}/.local/lib/fcitx5/libsmartkey.so"
rm -f "${DATA_DIR}/fcitx5/addon/smartkey.conf" "${HOME}/.local/share/fcitx5/addon/smartkey.conf"
rm -f "${DICT_DIR}/en.skdict" "${DICT_DIR}/vi.skdict"
rmdir "${DICT_DIR}" 2>/dev/null || true

echo "Removed fcitx5-smartkey and smartkey from ~/.local."

if command -v busctl >/dev/null 2>&1 && command -v fcitx5-remote >/dev/null 2>&1 && fcitx5-remote --check >/dev/null 2>&1; then
    busctl --user call org.fcitx.Fcitx5 /controller org.fcitx.Fcitx.Controller1 Restart >/dev/null 2>&1 || true
    echo "Restarted running Fcitx5 daemon in-place via DBus."
else
    echo "Restart Fcitx5 in your desktop session to unload: fcitx5 -r -d"
fi
