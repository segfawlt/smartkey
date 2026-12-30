#!/usr/bin/env bash
set -euo pipefail

export PATH="$HOME/.cargo/bin:$PATH"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

PKG_DIR="${ROOT}/packaging/arch"
DIST_DIR="${ROOT}/dist"
PKGBASE="smartkey"
PKGVER="$(sed -n 's/^version = "\(.*\)"/\1/p' "${ROOT}/Cargo.toml" | head -n1)"
TARBALL="${PKG_DIR}/${PKGBASE}-${PKGVER}.tar.gz"

"${SCRIPT_DIR}/check-versions.sh"

mkdir -p "${DIST_DIR}" "${PKG_DIR}"

echo "Packing clean source archive from workspace files..."
git -C "${ROOT}" ls-files --cached --exclude-standard \
    | grep -vE '^(dist/|data/sources/|adapters/[^/]+/build|crates/smartkey-gui/target/)' \
    | while IFS= read -r relpath; do
        if [ -e "${ROOT}/${relpath}" ]; then
            printf '%s\n' "${relpath}"
        fi
      done \
    | tar -C "${ROOT}" --transform "s,^,${PKGBASE}-${PKGVER}/," -czf "${TARBALL}" -T -

# Check if makepkg requires -d (nodeps) because cargo/rust is installed via rustup rather than pacman
MAKEPKG_ARGS=(-f -c)
if ! pacman -T cargo >/dev/null 2>&1 && command -v cargo >/dev/null 2>&1; then
    echo "Detected cargo via rustup/PATH instead of pacman database; skipping pacman dep-check with -d"
    MAKEPKG_ARGS+=(-d)
fi

echo "Building Arch split packages with makepkg..."
(
    cd "${PKG_DIR}"
    export PATH="$HOME/.cargo/bin:$PATH"
    makepkg "${MAKEPKG_ARGS[@]}"
)

echo "Moving packages to ${DIST_DIR}..."
rm -f "${PKG_DIR}"/*-debug-*.pkg.tar.zst
for pkg_pattern in \
    "smartkey-${PKGVER}-"*.pkg.tar.zst \
    "fcitx5-smartkey-${PKGVER}-"*.pkg.tar.zst \
    "smartkey-dict-en-${PKGVER}-"*.pkg.tar.zst \
    "smartkey-dict-vi-${PKGVER}-"*.pkg.tar.zst; do
    for built in "${PKG_DIR}"/${pkg_pattern}; do
        [ -f "${built}" ] || continue
        mv "${built}" "${DIST_DIR}/"
    done
done

# Clean up temporary source tarball
rm -f "${TARBALL}"

echo ""
(
    cd "${DIST_DIR}"
    for pkg in \
        "smartkey-${PKGVER}-"*.pkg.tar.zst \
        "fcitx5-smartkey-${PKGVER}-"*.pkg.tar.zst \
        "smartkey-dict-en-${PKGVER}-"*.pkg.tar.zst \
        "smartkey-dict-vi-${PKGVER}-"*.pkg.tar.zst; do
        [ -f "${pkg}" ] || continue
        sha256sum "${pkg}" > "${pkg}.sha256"
    done
)
echo "Successfully built Arch packages:"
ls -lh "${DIST_DIR}"/*-"${PKGVER}"-*.pkg.tar.zst*
