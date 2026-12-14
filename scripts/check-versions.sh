#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

CARGO_VER="$(sed -n 's/^version = "\(.*\)"/\1/p' "${ROOT}/Cargo.toml" | head -n1)"
GUI_CARGO_VER="$(sed -n 's/^version = "\(.*\)"/\1/p' "${ROOT}/crates/smartkey-gui/Cargo.toml" | head -n1)"
CMAKE_VER="$(sed -n 's/^project(fcitx5-smartkey VERSION \([^ ]*\) .*)/\1/p' "${ROOT}/adapters/fcitx5-smartkey/CMakeLists.txt" | head -n1)"
if [ -f "${ROOT}/adapters/ibus-smartkey/CMakeLists.txt" ]; then
    IBUS_CMAKE_VER="$(sed -n 's/^project(ibus-smartkey VERSION \([^ ]*\) .*)/\1/p' "${ROOT}/adapters/ibus-smartkey/CMakeLists.txt" | head -n1)"
fi
ANDROID_CMAKE_VER="$(sed -n 's/^project(fcitx5-android-plugin-smartkey VERSION \([^ ]*\) .*)/\1/p' "${ROOT}/adapters/android-fcitx5/app/src/main/cpp/CMakeLists.txt" | head -n1)"
ANDROID_CONF_VER="$(sed -n 's/^Version=\(.*\)/\1/p' "${ROOT}/adapters/android-fcitx5/app/src/main/fcitx5/addon/smartkey.conf" | head -n1)"
ANDROID_GRADLE_PROPS_VER="$(sed -n 's/^buildVersionName=\(.*\)/\1/p' "${ROOT}/adapters/android-fcitx5/gradle.properties" | head -n1)"
ANDROID_APK_VER="$(sed -n 's/^export BUILD_VERSION_NAME="\${BUILD_VERSION_NAME:-\([^}]*\)}"/\1/p' "${ROOT}/adapters/android-fcitx5/scripts/build-apk.sh" | head -n1)"
FFI_HEADER_VER="$(sed -n 's/^ \* SmartKey C\/C++ FFI Header (v\([^)]*\)).*/\1/p' "${ROOT}/crates/smartkey-ffi/include/smartkey.h" | head -n1)"
PKGBUILD_VER="$(sed -n 's/^pkgver=\(.*\)/\1/p' "${ROOT}/packaging/arch/PKGBUILD" | head -n1)"
PKGBUILD_GUI_VER="$(sed -n 's/^pkgver=\(.*\)/\1/p' "${ROOT}/packaging/arch/PKGBUILD-gui" | head -n1)"
if [ -f "${ROOT}/packaging/arch/PKGBUILD-ibus" ]; then
    PKGBUILD_IBUS_VER="$(sed -n 's/^pkgver=\(.*\)/\1/p' "${ROOT}/packaging/arch/PKGBUILD-ibus" | head -n1)"
fi

FAIL=0

check_eq() {
    local label="$1"
    local actual="$2"
    if [ "${actual}" != "${CARGO_VER}" ]; then
        echo "error: version mismatch in ${label}: expected '${CARGO_VER}' (from Cargo.toml), found '${actual}'" >&2
        FAIL=1
    fi
}

if [ -z "${CARGO_VER}" ]; then
    echo "error: could not parse workspace version from Cargo.toml" >&2
    exit 1
fi

check_eq "crates/smartkey-gui/Cargo.toml" "${GUI_CARGO_VER}"
check_eq "adapters/fcitx5-smartkey/CMakeLists.txt" "${CMAKE_VER}"
if [ -f "${ROOT}/adapters/ibus-smartkey/CMakeLists.txt" ]; then
    check_eq "adapters/ibus-smartkey/CMakeLists.txt" "${IBUS_CMAKE_VER}"
fi
check_eq "adapters/android-fcitx5/app/src/main/cpp/CMakeLists.txt" "${ANDROID_CMAKE_VER}"
check_eq "adapters/android-fcitx5/app/src/main/fcitx5/addon/smartkey.conf" "${ANDROID_CONF_VER}"
check_eq "adapters/android-fcitx5/gradle.properties" "${ANDROID_GRADLE_PROPS_VER}"
check_eq "adapters/android-fcitx5/scripts/build-apk.sh" "${ANDROID_APK_VER}"
check_eq "crates/smartkey-ffi/include/smartkey.h" "${FFI_HEADER_VER}"
check_eq "packaging/arch/PKGBUILD" "${PKGBUILD_VER}"
check_eq "packaging/arch/PKGBUILD-gui" "${PKGBUILD_GUI_VER}"
if [ -f "${ROOT}/packaging/arch/PKGBUILD-ibus" ]; then
    check_eq "packaging/arch/PKGBUILD-ibus" "${PKGBUILD_IBUS_VER}"
fi

README_VERS="$(grep -oE 'fcitx5-smartkey-[0-9]+\.[0-9]+\.[0-9]+-' "${ROOT}/README.md" | sed -E 's/^fcitx5-smartkey-(.*)-$/\1/' || true)"
if [ -z "${README_VERS}" ]; then
    echo "error: no fcitx5-smartkey-<ver>- references found in README.md" >&2
    FAIL=1
else
    while IFS= read -r ver; do
        check_eq "README.md" "${ver}"
    done <<< "${README_VERS}"
fi

if [ "${FAIL}" -ne 0 ]; then
    exit 1
fi

echo "Version check passed: ${CARGO_VER}"
