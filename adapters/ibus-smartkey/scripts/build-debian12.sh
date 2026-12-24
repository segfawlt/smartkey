#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
IMAGE="${SMARTKEY_IBUS_IMAGE:-debian:12}"
GLIBC_CAP="${MAX_GLIBC:-2.36}"

if command -v docker >/dev/null 2>&1; then
    RUNTIME="docker"
elif command -v podman >/dev/null 2>&1; then
    RUNTIME="podman"
else
    echo "error: docker or podman is required to run Debian 12 IBus build" >&2
    exit 1
fi

echo "Building and testing ibus-smartkey inside ${IMAGE} via ${RUNTIME} (glibc <= ${GLIBC_CAP})..."

"${RUNTIME}" run --rm \
    -e "GLIBC_CAP=${GLIBC_CAP}" \
    -v "${ROOT}:/work:ro" \
    -v smartkey-deb12-rustup:/root/.rustup \
    -v smartkey-deb12-cargo:/root/.cargo \
    "${IMAGE}" \
    bash -euo pipefail -c '
        export DEBIAN_FRONTEND=noninteractive
        apt-get update -qq
        apt-get install -y -qq --no-install-recommends \
            build-essential cmake pkg-config libibus-1.0-dev dbus ca-certificates curl file binutils
        if ! command -v cargo >/dev/null 2>&1; then
            curl --proto "=https" --proto-redir "=https" --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
        fi
        export PATH="$HOME/.cargo/bin:$PATH"
        export CARGO_TARGET_DIR=/tmp/smartkey-ibus-target
        BUILD_DIR=/tmp/smartkey-ibus-cmake

        cmake -S /work/adapters/ibus-smartkey -B "${BUILD_DIR}" \
            -DCMAKE_BUILD_TYPE=Release \
            -DCMAKE_INSTALL_PREFIX=/usr \
            -DSMARTKEY_CARGO_FLAGS="--locked --no-default-features --features lang-latin,neural-ctx"
        cmake --build "${BUILD_DIR}" -j"$(nproc)"
        dbus-run-session -- ctest --test-dir "${BUILD_DIR}" --output-on-failure

        BIN="${BUILD_DIR}/ibus-engine-smartkey"
        [ -f "${BIN}" ] || { echo "error: missing ${BIN}" >&2; exit 1; }
        bad_glibc="$(readelf -V "${BIN}" | grep -oE "GLIBC_[0-9]+\.[0-9]+(\.[0-9]+)?" | sort -u | while IFS= read -r sym; do
            ver="${sym#GLIBC_}"
            if [ "$(printf "%s\n%s\n" "${GLIBC_CAP}" "${ver}" | sort -V | tail -n1)" != "${GLIBC_CAP}" ]; then
                echo "${sym}"
            fi
        done || true)"
        if [ -n "${bad_glibc}" ]; then
            echo "error: ${BIN} references symbols above GLIBC_${GLIBC_CAP}: ${bad_glibc}" >&2
            exit 1
        fi
        echo "GLIBC check passed (<= ${GLIBC_CAP}) for ${BIN}"
    '
