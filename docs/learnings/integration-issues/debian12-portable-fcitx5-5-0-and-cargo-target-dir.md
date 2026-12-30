---
title: Debian 12 Portable Container Build (`CARGO_TARGET_DIR`, Fcitx5 5.0.21 ABI, and `glibc` Ceiling)
category: integration-issues
module: adapters/fcitx5-smartkey/CMakeLists.txt
tags: [debian, glibc, cmake, fcitx5, portable, packaging, docker]
problem_type: integration-issue
date: 2026-11-27
last_updated: 2026-12-28
---

# Debian 12 Portable Container Build (`CARGO_TARGET_DIR`, Fcitx5 5.0.21 ABI, and `glibc` Ceiling)

## Problem

Portable Linux tarballs built via `./scripts/package-portable.sh --container` (in `debian:12`) still failed or leaked host `GLIBC_2.39` symbols for two separate reasons:

1. `scripts/package-portable.sh` set `CARGO_TARGET_DIR=/tmp/smartkey-target` inside the container, while `adapters/fcitx5-smartkey/CMakeLists.txt` hardcoded `${SMARTKEY_ROOT}/target/release/libsmartkey_ffi.a`. CMake linked the Arch host's `target/release/libsmartkey_ffi.a` (`GLIBC_2.39`) instead of the Debian 12 build in `/tmp/smartkey-target`.
2. Debian 12 ships Fcitx5 `5.0.21`, while `smartkey-addon.h` and `smartkey-addon.cpp` used three Fcitx5 `5.1+` additions (`<fcitx-utils/eventloopinterface.h>`, `InputContext::frontendName()`, and `FCITX_ADDON_FACTORY_V2_BACKWARDS`).

## Symptoms

- `readelf -V` on `dist/fcitx5-smartkey-0.4.1-linux-x86_64.tar.zst` showed `GLIBC_2.39` even when `--container` was used, breaking Debian 12 (`glibc 2.36`) targets despite `install.sh` enforcing `glibc >= 2.36`.
- Compiling inside `debian:12` failed with missing `<fcitx-utils/eventloopinterface.h>`, missing `fcitx::InputContext::frontendName()`, and undefined `FCITX_ADDON_FACTORY_V2_BACKWARDS`.

## Solution

1. **Honor `CARGO_TARGET_DIR` in CMake:** `adapters/{fcitx5-smartkey,ibus-smartkey,android-fcitx5}/CMakeLists.txt` normalize `$ENV{CARGO_TARGET_DIR}` with `get_filename_component(SMARTKEY_CARGO_TARGET_DIR "$ENV{CARGO_TARGET_DIR}" ABSOLUTE BASE_DIR "${SMARTKEY_ROOT}")` before falling back to `${SMARTKEY_ROOT}/target`, so relative paths match Cargo's `WORKING_DIRECTORY "${SMARTKEY_ROOT}"` instead of the CMake build directory. Android's CMake also forwards `CARGO_TARGET_DIR` through `cmake -E env`.
2. **Preserve Fcitx5 5.0.20+ source compatibility without breaking 5.1+ ABI:**
   - Removed redundant `#include <fcitx-utils/eventloopinterface.h>` from `smartkey-addon.h` (`<fcitx-utils/event.h>` already defines `EventSourceTime` on 5.0.21 and includes `eventloopinterface.h` on 5.1+).
   - Added `contextFrontendName(const InputContext *)` over pure-virtual `ic->frontend()` (vtable slot 1 on both 5.0.21 and 5.1.23).
   - Guarded `FCITX_ADDON_FACTORY_V2_BACKWARDS` with an `#else` block using `FCITX_ADDON_FACTORY` plus an exported `fcitx_addon_factory_instance_smartkey()` alias.
3. **Enforce the ceiling mechanically:** `scripts/package-portable.sh` adds `--max-glibc <X.Y>` (`readelf -V` check failing above `GLIBC_2.36`), `--container` defaults `--max-glibc 2.36` and `chown`s `dist/` files back to `HOST_UID:HOST_GID`, and `scripts/release.sh` invokes `package-portable.sh --container`.

## Prevention

- Never run `release.sh` without `--container` for portable builds; keep the `docker`/`podman` requirement and `--max-glibc 2.36` verification gate active.
- Test Fcitx5 C++ changes against `debian:12` headers (`./scripts/package-portable.sh --container`) before cutting releases, grep for `frontendName(` so new call sites (`replayNextPacedKey`, `onKeyEvent` in `v0.4.2`) use `contextFrontendName(ic)` instead, and verify cross-version loading on the host via `addon_load_smoke`.

## References

2
