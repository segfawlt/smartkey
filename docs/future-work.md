# SmartKey: Future Work & Backlog

Consolidated roadmap of open engineering work after `v0.2.0` (core engine, `fcitx5-smartkey` Wayland/Lotus bridge, and `.skdict` v3 multi-language packs).

---

## 1. Stress Testing & Host Simulation (Current Polishing Phase)

Detailed design & invariants: [Stress Simulator & Host Protocol Fuzzing Plan](./stress-simulator-plan.md).

- **Tier A: Stateful bilingual session soak simulator (Rust, shipped):**
  - `crates/smartkey-core/tests/soak_sim.rs` replays 5,000 deterministic seeded bilingual words (`80% en / 20% vi`) with `rules.toml` and `learner_state.json` disk reloads every 250 words.
  - Asserts zero `personal_dict` poisoning, strict English `[corrections]` language scoping, valid UTF-8 delete bounds, and zero residual `staged_undo_keep` shields after `blocklist` edits.
- **Tier B: Deterministic `MockClientContext` Fcitx5 protocol simulator (C++, shipped):**
  - `adapters/fcitx5-smartkey/tests/protocol_sim.cpp` drives `SmartKeyAddon` through `AddonHostHooks` over a virtual microsecond priority queue in `ctest` under ASan and UBSan.
  - Covers `15 ms` Wayland delayed commits, `150 ms` reset guards, `80/180/400 ms` surrounding reconciliation, GTK4 DBus guards, `45/30 ms` Lotus echo-BackSpace filtering, `5 ms` batch pacing, and 10,000+ fuzz events.
- **Tier C: Rootless headless `cage + niri` Wayland E2E harness (Rust, shipped):**
  - `crates/smartkey-e2e` runs 8 core `zwp_text_input_v3` typing scenarios against live `fcitx5` inside an unprivileged `cage -d` and `niri` session with `zwp_virtual_keyboard_v1`, requiring zero root or `/dev/uinput` access.
  - Wired into `.github/workflows/linux-ci.yml` across `debian:12` and `archlinux:latest`.

---

## 2. Documentation & Onboarding

- **`README.md` simplification & approachable landing rewrite:**
  - Trim `README.md` into a shorter, welcoming entry point for normal Linux desktop users rather than an internal architecture spec.
  - Lead with a plain-English introduction to physical-keyboard autocorrect and the everyday loop: Space fixes slips, `1x BackSpace` reverts, `2x` repair teaches, and terminals or code editors stay untouched.
  - Merge/deduplicate overlapping `What is SmartKey?` and `Highlights` sections; move deep internals (`POPCNT`, `levenshtein-automata`, `SKDICT03`, `toml_edit`, `Delta-Span Check`, and exhaustive 40-app / 25-command listings) into `docs/`.
  - Separate end-user setup (updating stale `0.1.2` links to `scripts/install-release-arch.sh` and `v0.2.0+` bundles + concise Wayland/X11 Fcitx5 env preconditions) from contributor/pack-builder commands (`cargo test`, `smartkey-dev`).

---

## 3. Modular Dictionaries & Pack Distribution

- **Layered domain overlays in `LexiconRegistry`:** Support loading multiple packs/overlays per language (e.g., `en-core.skdict` + `en-dev.skdict`) instead of taking only the first `<lang>.skdict` found.
- **Standalone `.skdict` releases (CalVer data drops):** Publish prebuilt packs on GitHub releases with independent pack versioning (`PackHeader::pack_version` / CalVer release tags) and end-to-end `smartkey dict install/update` verification.
- **Optional `Norvig count_2w.txt` replacement:** Find a clearly licensed bigram corpus to replace the `UNVERIFIED` `count_2w.txt` source without losing the missed-space recall (`95/95` vs `92/95`).

---

## 4. UI & Configuration Experience

- **Proper desktop UI:** Build a graphical configuration, rule-review, and diagnostics interface (editing `personal_dict`, `[corrections]`, `blocklist`, `telex_passthrough`, inspecting `events-*.jsonl`, and toggling presets/features without needing CLI commands).

---

## 5. Packaging, CI & Cross-Platform (`architecture-and-plan.md` Milestone 5)

- **Packaging & CI:**
  - Build portable bundles against an older `glibc` baseline (or musl-static CLI) and document Fcitx5 ABI compatibility for prebuilt `libsmartkey.so`.
  - Add a CI matrix (Debian 12 `glibc` floor, `aarch64`, `cargo test --workspace`, `ctest`).
  - Keep desktop IM environment preconditions (`XMODIFIERS`, Wayland `GTK_IM_MODULE`) clearly documented in the simplified `README.md` (Section 2).
- **Android (`docs/architecture-and-plan.md` Milestone 5):** `heliboard-smartkey` Android JNI fork (`cargo-ndk`, `--no-default-features`).
