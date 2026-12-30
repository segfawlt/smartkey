#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ANDROID_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
LIB_FCITX5_DIR="${ANDROID_ROOT}/lib/fcitx5"

FCITX5_ANDROID_TAG="0.1.3"
FCITX5_SHA="16465b04f675105da9fde14e7087984bdc07a146"
PREBUILT_SHA="86ce2c95d42f1132746fbf60c278193aa1f4b758"
STAMP_FILE="${LIB_FCITX5_DIR}/.fetched-sha"
EXPECTED_STAMP="tag=${FCITX5_ANDROID_TAG};fcitx5=${FCITX5_SHA};prebuilt=${PREBUILT_SHA}"

if [ -f "${STAMP_FILE}" ] && [ "$(cat "${STAMP_FILE}")" = "${EXPECTED_STAMP}" ] && \
   [ -f "${LIB_FCITX5_DIR}/build.gradle.kts" ] && \
   [ -f "${LIB_FCITX5_DIR}/src/main/cpp/CMakeLists.txt" ] && \
   [ -d "${LIB_FCITX5_DIR}/src/main/cpp/cmake" ] && \
   [ -f "${LIB_FCITX5_DIR}/src/main/cpp/fcitx5/CMakeLists.txt" ] && \
   [ -d "${LIB_FCITX5_DIR}/src/main/cpp/prebuilt" ]; then
    echo "fcitx5 Android SDK already fetched (${FCITX5_ANDROID_TAG})"
    exit 0
fi

echo "Fetching pinned fcitx5-android SDK (${FCITX5_ANDROID_TAG})..."
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT
STAGED_SDK_DIR="${TMP_DIR}/lib-fcitx5"

# Sparse checkout of lib/fcitx5 build & cmake glue from fcitx5-android @ 0.1.3
git -C "${TMP_DIR}" clone --depth 1 --filter=blob:none --sparse --branch "${FCITX5_ANDROID_TAG}" \
    https://github.com/fcitx5-android/fcitx5-android.git fcitx5-android
git -C "${TMP_DIR}/fcitx5-android" sparse-checkout set lib/fcitx5
mkdir -p "${STAGED_SDK_DIR}/src/main/cpp"
cp "${TMP_DIR}/fcitx5-android/lib/fcitx5/build.gradle.kts" "${STAGED_SDK_DIR}/build.gradle.kts"
cp "${TMP_DIR}/fcitx5-android/lib/fcitx5/src/main/cpp/CMakeLists.txt" "${STAGED_SDK_DIR}/src/main/cpp/CMakeLists.txt"
cp -R "${TMP_DIR}/fcitx5-android/lib/fcitx5/src/main/cpp/cmake" "${STAGED_SDK_DIR}/src/main/cpp/cmake"

fetch_pinned_tree() {
    local url="$1"
    local sha="$2"
    local dest="$3"
    mkdir -p "${dest}"
    git -C "${dest}" init -q
    git -C "${dest}" remote add origin "${url}"
    git -C "${dest}" fetch --depth 1 origin "${sha}"
    git -C "${dest}" checkout -q FETCH_HEAD
    if [ "$(git -C "${dest}" rev-parse HEAD)" != "${sha}" ]; then
        echo "error: fetched commit SHA mismatch for ${url}" >&2
        exit 1
    fi
    rm -rf "${dest}/.git"
}

fetch_pinned_tree "https://github.com/fcitx/fcitx5.git" "${FCITX5_SHA}" "${STAGED_SDK_DIR}/src/main/cpp/fcitx5"
fetch_pinned_tree "https://github.com/fcitx5-android/prebuilt.git" "${PREBUILT_SHA}" "${STAGED_SDK_DIR}/src/main/cpp/prebuilt"

printf '%s\n' "${EXPECTED_STAMP}" > "${STAGED_SDK_DIR}/.fetched-sha"
mkdir -p "${ANDROID_ROOT}/lib"
rm -rf "${LIB_FCITX5_DIR}"
mv "${STAGED_SDK_DIR}" "${LIB_FCITX5_DIR}"
echo "Fetched fcitx5 Android SDK into ${LIB_FCITX5_DIR}"
