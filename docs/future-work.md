# SmartKey — Future Work & Backlog

Consolidated roadmap of open engineering work after `v0.2.0` (core engine, `fcitx5-smartkey` Wayland/Lotus bridge, and `.skdict` v3 multi-language packs).

---

## 1. Stress Testing & Host Simulation (Current Polishing Phase)

Detailed design & invariants: [Stress Simulator & Host Protocol Fuzzing Plan](./stress-simulator-plan.md).

- **Tier A — Stateful bilingual session soak simulator (Rust, build 1st):**
  - Replay thousands of deterministic seeded sentences (~80% English / ~20% Vietnamese Telex + unswitched-IM bilingual mistakes) across `rules.toml` + `learner_state.json` persistence, reloads, typos, `BackSpace` / `Ctrl+BackSpace` undos, and manual fixes (`crates/smartkey-core/tests/soak_sim.rs` + optional `smartkey-dev sim` CLI).
  - Assert zero poisoning of `personal_dict` (no ordinary prose `TitleCase`, no known typos, no `>= 4`-char raw Telex syllables, no toneless `vi` words), strict `[corrections]` EN-scoping, and zero ghost `staged_undo_keep` shields after `blocklist` edits.
- **Tier B — Deterministic `MockInputContext` Fcitx5 protocol simulator (C++, build 2nd):**
  - Add a thin virtual clock/timer/IM seam to `SmartKeyAddon` (`adapters/fcitx5-smartkey/src/smartkey-addon.{h,cpp}`) and drive an in-process `MockClientContext` (`wayland_v2`, `xcb`, `dbus`) in `adapters/fcitx5-smartkey/tests/` (wired into `ctest`).
  - Phase 1 covers English Wayland/GTK timing races (`15 ms` post-`BackSpace` delayed commit interleaving, `150 ms` `InputContextReset` storms, stale `SurroundingTextUpdated`, GTK4 DBus guard); Phase 2 covers `fcitx5-lotus` `Pause` bursts, `pendingPostBoundaryChars`, and `LotusWlrVirtualKeyboard` keycode `10..21` echoes.
- **Explicit non-goal:** Skip headless Wayland + `/dev/uinput` GUI bot harnesses (low ROI, flaky wall-clock timing, and CI privilege overhead compared to Tier B).

---

## 2. Documentation & Onboarding

- **`README.md` simplification & approachable landing rewrite (done):** Shipped concise user-first onboarding with `v0.4.2` links and separated contributor/pack-builder commands into `docs/`.

---

## 3. Modular Dictionaries & Pack Distribution

- **Layered domain overlays in `LexiconRegistry`:** Support loading multiple packs/overlays per language (e.g., `en-core.skdict` + `en-dev.skdict`) instead of taking only the first `<lang>.skdict` found.
- **Standalone `.skdict` releases (CalVer data drops):** Publish prebuilt packs on GitHub releases with independent pack versioning (`PackHeader::pack_version` / CalVer release tags) and end-to-end `smartkey dict install/update` verification.
- **Optional `Norvig count_2w.txt` replacement (done):** `dicts/en/pack.toml` now uses MIT-licensed SymSpell bigrams; keep the golden corpus recall gate (`95/95` Must-Fix, `141/141` Must-Not-Touch) pinned in `smartkey-dev eval`.

---

## 4. UI & Configuration Experience

- **Proper desktop UI (shipped):** `crates/smartkey-gui` (`iced`) now provides graphical rule review, dictionary editing, activity logs, and settings alongside the TUI. Keep both surfaces sharing `crates/smartkey-ui` ops and snapshots.

---

## 5. Packaging, CI & Cross-Platform (`architecture-and-plan.md` Milestone 5)

- **Packaging & CI:**
  - Document Fcitx5 ABI compatibility for prebuilt `libsmartkey.so` bundles (container builds already target Debian 12 `glibc 2.36` via `scripts/package-portable.sh --container`).
  - Add a CI matrix (Debian 12 `glibc` floor, `aarch64`, `cargo test --workspace`, `ctest`).
  - Keep desktop IM environment preconditions (`XMODIFIERS`, Wayland `GTK_IM_MODULE`) clearly documented in the simplified `README.md` (Section 2).
- **Android (`docs/architecture-and-plan.md` Milestone 5):** `adapters/android-fcitx5` (`fcitx5-android` native C++ plugin) is now in-tree alongside future standalone `heliboard-smartkey` JNI work (`cargo-ndk`, `--no-default-features`).
