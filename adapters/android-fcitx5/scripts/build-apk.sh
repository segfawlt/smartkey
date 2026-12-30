#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ANDROID_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
REPO_ROOT="$(cd "${ANDROID_ROOT}/../.." && pwd)"

export JAVA_HOME="${JAVA_HOME:-/usr/lib/jvm/java-17-openjdk}"
export ANDROID_HOME="${ANDROID_HOME:-$HOME/Android/Sdk}"
export PATH="$HOME/.cargo/bin:$JAVA_HOME/bin:$PATH"

ABIS="arm64-v8a"
BUILD_MODE="both"

while [ $# -gt 0 ]; do
    case "$1" in
        --abi)
            shift
            [ $# -gt 0 ] || { echo "error: --abi requires a value" >&2; exit 2; }
            ABIS="$1"
            ;;
        --all-abis)
            ABIS="armeabi-v7a,arm64-v8a,x86,x86_64"
            ;;
        --debug-only)
            BUILD_MODE="debug"
            ;;
        --release-only)
            BUILD_MODE="release"
            ;;
        -h|--help)
            cat <<'EOF'
Usage: ./adapters/android-fcitx5/scripts/build-apk.sh [OPTIONS]
  --abi <list>      Comma-separated Android ABIs (default: arm64-v8a)
  --all-abis        Build all 4 ABIs (armeabi-v7a,arm64-v8a,x86,x86_64)
  --debug-only      Build only debug APK(s)
  --release-only    Build only signed release APK(s)
EOF
            exit 0
            ;;
        *)
            echo "error: unknown option: $1" >&2
            exit 2
            ;;
    esac
    shift
done

if [ -z "${ABIS}" ]; then
    echo "error: --abi cannot be empty" >&2
    exit 2
fi
IFS=',' read -r -a ABI_ARRAY <<< "${ABIS}"
for abi in "${ABI_ARRAY[@]}"; do
    case "${abi}" in
        armeabi-v7a|arm64-v8a|x86|x86_64) ;;
        *)
            echo "error: unsupported Android ABI '${abi}' (expected armeabi-v7a, arm64-v8a, x86, or x86_64)" >&2
            exit 2
            ;;
    esac
done

"${SCRIPT_DIR}/fetch-fcitx5-sdk.sh"

if [ "${BUILD_MODE}" != "debug" ]; then
    if [ -z "${SIGN_KEY_PWD:-}" ]; then
        echo "error: SIGN_KEY_PWD must be set for release builds (pass --debug-only for debug builds)" >&2
        exit 1
    fi

    KEYSTORE_DIR="${ANDROID_ROOT}/.keystore"
    KEYSTORE_FILE="${SIGN_KEY_FILE:-${KEYSTORE_DIR}/smartkey-plugin.jks}"
    KEY_ALIAS="${SIGN_KEY_ALIAS:-smartkey}"
    KEY_PWD="${SIGN_KEY_PWD}"

    if [ -n "${SIGN_KEY_FILE:-}" ] && [ ! -f "${KEYSTORE_FILE}" ]; then
        echo "error: SIGN_KEY_FILE not found: ${KEYSTORE_FILE}" >&2
        exit 1
    fi

    export SIGN_KEY_PWD="${KEY_PWD}"
    if [ ! -f "${KEYSTORE_FILE}" ]; then
        mkdir -p "$(dirname "${KEYSTORE_FILE}")"
        keytool -genkeypair \
            -keystore "${KEYSTORE_FILE}" \
            -storepass:env SIGN_KEY_PWD \
            -keypass:env SIGN_KEY_PWD \
            -alias "${KEY_ALIAS}" \
            -keyalg RSA \
            -keysize 2048 \
            -validity 10000 \
            -dname "CN=SmartKey Plugin, O=SmartKey, C=US" \
            >/dev/null
    fi

    export SIGN_KEY_FILE="${KEYSTORE_FILE}"
    export SIGN_KEY_ALIAS="${KEY_ALIAS}"
fi
export BUILD_COMMIT_HASH="${BUILD_COMMIT_HASH:-$(git -C "${REPO_ROOT}" rev-parse --short=12 HEAD 2>/dev/null || echo unknown)}"
export BUILD_VERSION_NAME="${BUILD_VERSION_NAME:-0.4.2}"

GRADLE_TASKS=()
case "${BUILD_MODE}" in
    debug) GRADLE_TASKS+=(assembleDebug) ;;
    release) GRADLE_TASKS+=(assembleRelease) ;;
    both) GRADLE_TASKS+=(assembleDebug assembleRelease) ;;
esac

cd "${ANDROID_ROOT}"
./gradlew "${GRADLE_TASKS[@]}" -PbuildABI="${ABIS}"
