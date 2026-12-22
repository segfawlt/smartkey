#!/usr/bin/env bash
# Backwards-compatible Arch release installer wrapper.
# Delegates to the unified installer (`scripts/install.sh --method pacman`).
set -euo pipefail

REPO="segfawlt/smartkey"

if [ -n "${BASH_SOURCE[0]:-}" ] && [ -f "${BASH_SOURCE[0]}" ]; then
    SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
    if [ -x "${SCRIPT_DIR}/install.sh" ] || [ -f "${SCRIPT_DIR}/install.sh" ]; then
        exec bash "${SCRIPT_DIR}/install.sh" --method pacman "$@"
    fi
elif [ -f "${PWD}/scripts/install.sh" ] && grep -q 'segfawlt/smartkey' "${PWD}/scripts/install.sh" 2>/dev/null; then
    exec bash "${PWD}/scripts/install.sh" --method pacman "$@"
fi

TMP_DIR="$(umask 077 && mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT
INSTALLER_URL="https://github.com/${REPO}/releases/latest/download/install.sh"
curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 --retry 3 -o "${TMP_DIR}/install.sh" -- "${INSTALLER_URL}"
curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 --retry 3 -o "${TMP_DIR}/install.sh.sha256" -- "${INSTALLER_URL}.sha256"
(cd "${TMP_DIR}" && sha256sum -c install.sh.sha256 >/dev/null)
bash "${TMP_DIR}/install.sh" --method pacman "$@"
