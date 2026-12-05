---
title: fcitx5-android Out-of-Tree Plugin Build Wiring and cargo ndk Invocation
category: integration-issues
module: adapters/android-fcitx5
tags: [android, fcitx5-android, gradle, cmake, cargo-ndk, packaging]
problem_type: build-error
date: 2026-11-27
---

# fcitx5-android Out-of-Tree Plugin Build Wiring and cargo ndk Invocation

## Problem

Building an out-of-tree `fcitx5-android` native plugin APK inside the SmartKey monorepo hit three toolchain traps: an unpublished upstream `:lib:fcitx5` Maven module, Gradle 9 multi-project validation failures, and CMake invoking `cargo-ndk` directly.

## Symptoms

- `gradle wrapper --gradle-version 9.6.1` failed immediately when `settings.gradle.kts` included `:lib:fcitx5` before `lib/fcitx5/` existed on disk (`include_existing_projects_only`).
- Invoking `/usr/sbin/cargo-ndk` directly from CMake exited with code 1 and printed `This binary may only be called via cargo ndk.`
- `fcitx5-android` `0.1.3` only publishes `build-logic:convention`, `lib:common`, and `lib:plugin_base` on `maven.fcitx.workers.dev`; `lib:fcitx5` returns 404.

## What Didn't Work

- Using `find_program(CARGO_NDK_EXECUTABLE cargo-ndk)` and calling `${CARGO_NDK_EXECUTABLE}` directly omitted `ndk` as `argv[1]`, causing `cargo-ndk` to abort before invoking `rustc`.
- Generating the Gradle wrapper before running the SDK fetch script failed under Gradle 9.9.0 because `:lib:fcitx5` did not exist yet.

## Solution

1. **Fetch `:lib:fcitx5` at the exact convention path first:** `fetch-fcitx5-sdk.sh` checks out `lib/fcitx5` from `fcitx5-android` `0.1.3` (plus pinned `fcitx5` and `prebuilt` SHAs) into `adapters/android-fcitx5/lib/fcitx5/` before Gradle runs, matching `NativeBaseConventionPlugin`'s hardcoded `rootProject.projectDir.resolve("lib/fcitx5/src/main/cpp/prebuilt")`.
2. **Invoke `cargo ndk` through `cargo`:** CMake checks that both `cargo` and `cargo-ndk` exist on `PATH`, then executes `"${CARGO_EXECUTABLE}" ndk --platform 23 -t "${ANDROID_ABI}" build --release --locked --no-default-features -p smartkey-ffi`.
3. **Pin JDK and APK packaging invariants:** `build-apk.sh` pins `JAVA_HOME` to JDK 17 (`< 27`), `app/build.gradle.kts` excludes `**/libc++_shared.so` and `**/libFcitx5*`, CMake builds `SHARED` with `-Wl,--exclude-libs,ALL -Wl,-z,max-page-size=16384`, and `addon/smartkey.conf` sets `OnDemand=False` so `InputMethodManager::loadDynamicEntries` calls `listInputMethods()`.

## Why This Works

Cargo subcommands inspect `argv[1]` for the subcommand name when dispatched through `cargo <subcommand>`. Keeping `--no-default-features` omits embedded `.skdict` bytes from `libsmartkey_ffi.a` so `en.skdict` ships once as a compressed asset verified by `descriptor.json`.

## Prevention

- Always run `fetch-fcitx5-sdk.sh` before generating Gradle wrappers or running `./gradlew` when `adapters/android-fcitx5/lib/` is clean.
- Always invoke `"${CARGO_EXECUTABLE}" ndk` from CMake and verify built APKs with `unzip -l`, `llvm-readelf --dyn-syms -l`, and `apksigner verify`.

## References

0
