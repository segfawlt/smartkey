---
title: "IBus C++20 GObject Subclassing, Floating Refs, and Construct-Only `has-focus-id`"
category: integration-issues
module: adapters/ibus-smartkey/src/ibus-smartkey.cpp
tags: [ibus, gobject, glib, cpp, gnome, wayland, testing]
problem_type: integration-issue
date: 2026-12-03
---

# IBus C++20 GObject Subclassing, Floating Refs, and Construct-Only `has-focus-id`

## Problem

Subclassing `IBusEngine` in C++20 (`adapters/ibus-smartkey`) against `libibus-1.0` (`1.5.27` on Debian 12) and driving `SmartKeyIBusEngine` in `engine_smoke` over a live `dbus-run-session` exposed four non-obvious GObject/IBus traps:

1. `G_DECLARE_FINAL_TYPE(SmartKeyIBusEngine, ..., IBusEngine)` fails to compile because `libibus` does not define `glib_autoptr_clear_IBusEngine`.
2. `G_DEFINE_TYPE` forward-declares `*_init` and `*_class_init` as `static` in the global namespace, causing `-Wunused-function` and linkage failures when definitions sit inside `namespace { ... }` (plus missing out-of-line symbols when `SmartKeyIBusRuntime::instance()` is defined inline inside a struct header/TU shared with `engine_smoke` under `Release`).
3. Calling `klass->set_surrounding_text` directly with `ibus_text_new_from_static_string(...)` in tests leaks or double-frees if `g_object_ref_sink` is omitted before `g_object_unref`, because `IBusText` inherits `GInitiallyUnowned`.
4. Enabling `focus_in_id` requires passing `"has-focus-id", TRUE` at `g_object_new` construction time inside `IBusFactory::create-engine` (it is `CONSTRUCT_ONLY`), and `--xml` discovery must pass `nullptr` for `rules_path`/`state_path` so `ibus-daemon` startup scanning never initializes `~/.config/smartkey/rules.toml`.

## Symptoms

- `error: 'glib_autoptr_clear_IBusEngine' was not declared in this scope` during Debian 12 build.
- `warning: '..._init' declared 'static' but never defined` and `undefined reference to SmartKeyIBusRuntime::instance()` when linking `engine_smoke` (`Release`).
- In `engine_smoke` Case A (`Preset::Balanced`, `UndoMode::Step`), expecting `BackSpace` right after `"teh "` -> `"the "` to immediately revert ignored `trailing_boundaries` (`" "`): the first `BackSpace` returns `FALSE` (`PassThrough` to delete `' '`) and only the second `BackSpace` emits `DeleteSurroundingText(-3, 3)` + `CommitText("teh")`.

## What Didn't Work

- Using `G_DECLARE_FINAL_TYPE` or placing `smartkey_ibus_engine_init` / `smartkey_ibus_engine_class_init` inside an anonymous C++ namespace.
- Leaving `SmartKeyIBusRuntime::instance()` inline inside the class definition when `engine_smoke` links `ibus-smartkey.cpp` compiled with `-DSMARTKEY_IBUS_NO_MAIN`.

## Solution

1. **Declare the GObject subclass without `G_DECLARE_FINAL_TYPE` ([ibus-smartkey.cpp](file:///home/domixi/Projects/smartkey/adapters/ibus-smartkey/src/ibus-smartkey.cpp#L266-L286)):** Define `struct _SmartKeyIBusEngine` (holding a heap-allocated `EngineCppState *cpp` initialized in `*_init` and deleted in `*_finalize`) and `struct _SmartKeyIBusEngineClass`, forward-declare `static void smartkey_ibus_engine_init` / `*_class_init` in global scope before `G_DEFINE_TYPE`, and place `SmartKeyIBusRuntime::instance()` out-of-line.
2. **Respect `GInitiallyUnowned` floating refs & construct-only `has-focus-id`:**
   - Sink persistent `IBusPropList*` / `IBusProperty*` with `g_object_ref_sink` (releasing with `g_clear_object` in `dispose`), let `ibus_engine_commit_text` sink the temporary `IBusText*`, and in direct-dispatch tests ([engine_smoke.cpp](file:///home/domixi/Projects/smartkey/adapters/ibus-smartkey/tests/engine_smoke.cpp#L389-L407)) call `g_object_ref_sink` before `klass->set_surrounding_text` and `g_object_unref` after.
   - Construct the engine in `onFactoryCreateEngine` with `"has-focus-id", TRUE` and normalize `"gnome-shell"` / `"wayland"` / `"gtk4-im"` client strings to `""` ([ibus-smartkey.h](file:///home/domixi/Projects/smartkey/adapters/ibus-smartkey/src/ibus-smartkey.h#L186-L228)) so `unknown_app_policy` governs instead of treating `"gnome-shell"` as a named prose app.
3. **Keep `--xml` strictly read-only:** Pass `nullptr` for `rules_path` and `state_path` in `runXmlDiscovery()`.

## Why This Works

- Manual GObject struct typedefs match `libibus-1.0` C headers without requiring `G_DEFINE_AUTOPTR_CLEANUP_FUNC(IBusEngine, ...)`, and allocating `EngineCppState` via `new`/`delete` avoids C++ non-POD lifetime hazards under GLib zero-initialization.
- Passing `nullptr` for `rules_path` prevents `RuleStore::load_or_init` from writing `~/.config/smartkey/rules.toml` during passive `ibus-daemon` XML probing.

## Prevention

- Keep [adapters/ibus-smartkey/tests/engine_smoke.cpp](file:///home/domixi/Projects/smartkey/adapters/ibus-smartkey/tests/engine_smoke.cpp) running under `dbus-run-session` via `./adapters/ibus-smartkey/scripts/build-debian12.sh`: it asserts `--xml` creates zero files in `XDG_CONFIG_HOME`, excludes `vi`, verifies `has-focus-id == TRUE`, and tests live D-Bus `DeleteSurroundingText`/`CommitText`, Stepwise 2-step undo, capability/content-type bypass, and `org.smartkey.IBus1.Reload`.
- Related: [Stepwise BackSpace Undo Across `fcitx5-lotus` `PreInputMethod` and `PostAutocorrectOrigin`](./stepwise-undo-lotus-preinput-and-pending-punct.md).

## References

0
