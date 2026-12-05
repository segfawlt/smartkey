---
title: "Fcitx5 Configuration::load Partial Flag, skipSave DBus Trap, and rules.toml Sync"
category: integration-issues
module: adapters/fcitx5-smartkey/src/smartkey-addon.cpp
tags: [fcitx5, config, dbus, rules-toml, ini, ffi]
problem_type: integration-issue
date: 2026-11-27
---

# Fcitx5 Configuration::load Partial Flag, skipSave DBus Trap, and rules.toml Sync

## Context

Exposing all 20 canonical `rules.toml` settings inside `fcitx5-configtool` while keeping `conf/smartkey.conf` strictly for `ToggleKey` and preserving `addon_load_smoke`'s FFI-free header link surfaced four non-obvious Fcitx5 and `RuleStore` invariants.
Related baseline: [Fcitx5 Addon Config, Toggle Hotkey, and Optional Notifications](./fcitx5-addon-config-hotkey-and-optional-notifications.md).

## Guidance

1. **`fcitx::Configuration::load(raw, partial)` is inverted from its header comment:**
   - `/usr/include/Fcitx5/Config/fcitx-config/configuration.h` states *"If partial is true, non-exist option will be reset to default value, otherwise it will be untouched"*, which is backwards relative to `/usr/lib/libFcitx5Config.so` and `Option::unmarshall` (`option.h`).
   - In reality, `partial = true` preserves existing option values when a key is absent from `raw`, whereas `partial = false` calls `Option::reset()` on absent keys and default-initializes nested sub-configs before unmarshalling.
   - Always refresh `config_` from `engine_` first in `SmartKeyAddon::setConfig()` and call `load(raw, true)` on both `SmartKeyIniConfig` and `SmartKeyConfig` so partial payloads (such as `ToggleKey`-only updates) never wipe `rules.toml` or `conf/smartkey.conf` fields.
2. **Do not use `skipSave()` to keep `rules.toml` settings out of INI:**
   - Fcitx5's DBus `GetConfig` handler serializes current form values via `Configuration::save(RawConfig)`, which omits any option whose annotation returns `skipSave() == true`.
   - Keep `skipSave()` false on `SmartKeyConfig` so `fcitx5-configtool` receives live values, and isolate `conf/smartkey.conf` INI persistence into a separate `SmartKeyIniConfig` holding only `ToggleKey`.
3. **Keep `smartkey-addon.h` FFI-free via out-of-line `getConfig()`:**
   - Declare `const Configuration *getConfig() const override;` in `smartkey-addon.h` with `mutable SmartKeyConfig config_{};` and call `smartkey_engine_get_settings` only inside `smartkey-addon.cpp` so `addon_load_smoke` continues linking without `libsmartkey_ffi.a`.
4. **Diff before writing `rules.toml` and watch `salvage_safety_flags_from_broken_toml`:**
   - `smartkey_engine_apply_settings` reloads external `rules.toml` edits first, diffs all 20 fields against `snapshot_settings`, and returns `true` immediately without acquiring writes when nothing changed — so `ToggleKey`-only `setConfig()` calls succeed even when `rules.toml` is `parse_locked`.
   - When `rules.toml` fails to parse, `reload_if_modified()` calls `salvage_safety_flags_from_broken_toml` (updating `compiled.enabled`). Any test verifying `parse_locked` write refusal must modify a non-matching field (such as `undo_window_ms`) so the diff is non-empty and exercises `RuleStore::set_settings_batch`.

## Why This Matters

- Passing `partial = false` on a `ToggleKey`-only `RawConfig` would silently reset all 20 settings in `rules.toml` back to defaults.
- Marking `rules.toml`-backed options `skipSave()` breaks `fcitx5-configtool` value population over DBus `GetConfig`.
- Writing a unified `Configuration` directly via `safeSaveAsIni` leaks `rules.toml` fields into `~/.config/fcitx5/conf/smartkey.conf`, creating split-brain state with the CLI and TUI.

## When to Apply

- Whenever adding, grouping, or persisting options in `SmartKeyConfig` / `SmartKeyAddon::getConfig()` / `SmartKeyAddon::setConfig()`, or adding `parse_locked` refusal tests in `smartkey-ffi` and `addon_load_smoke.cpp`.

## Examples

- `SmartKeyAddon::setConfig()` initializes `SmartKeyIniConfig iniCfg` from `*config_.toggleKey`, calls `iniCfg.load(config, true)` + `safeSaveAsIni(iniCfg, "conf/smartkey.conf")`, calls `syncConfigFromEngine()`, copies `SmartKeyConfig next = config_; next.load(config, true);`, and commits changes through `smartkey_engine_apply_settings(engine_, &desired)`.

## References

0
