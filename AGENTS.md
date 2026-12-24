# SmartKey — Project Instructions (`AGENTS.md`)

## Workspace Architecture

- `crates/smartkey-core`: pure-Rust kernel (`src/kernel/`) and language modules (`src/langs/latin/scorer/`, `src/langs/vi/vi_telex/`) for Layer 1 scoring, Layer 2 learning, event logging, and `toml_edit` `RuleStore`.
- `crates/smartkey-packgen`: offline `.skdict` v3 pack builder, FST compiler, neural/GBDT trainers, and checksum-verified archive extractor.
- `crates/smartkey-adapter-kit`: shared XDG private directory helpers, app/field classification, and redacted JSONL `FlightRecorder` diagnostics.
- `crates/smartkey-ffi`: panic-safe `extern "C"` ABI (`include/smartkey.h`) statically linked into native IME adapters.
- `crates/smartkey-ui`: shared snapshot loader, transactional `StoreOp` runner, labels, and bounded subprocess helpers for TUI and GUI.
- `crates/smartkey-cli`: control CLI (`smartkey`, alias `smartkeyctl`), Ratatui TUI (`smartkey tui`), and pack/eval builder (`smartkey-dev`).
- `crates/smartkey-gui`: standalone `iced` desktop companion app (`crates/smartkey-gui/Cargo.toml`).
- `adapters/fcitx5-smartkey`: C++20 `fcitx5` module addon installed under `~/.local/lib/fcitx5/` and `~/.local/share/fcitx5/addon/smartkey.conf`.
- `adapters/ibus-smartkey`: experimental C++20 IBus engine adapter for GNOME Wayland/X11 (Latin-only).
- `adapters/android-fcitx5`: Android `fcitx5-android` plugin adapter built with CMake and `cargo-ndk`.
- `adapters/windows-smartkey`: experimental Windows TSF adapter crate (`smartkey-tsf`).
- `dicts/`: language pack recipes and curated overlays; fallback v3 packs live in `crates/smartkey-core/assets/{en_lexicon,vi_lexicon}.skdict`.

## Build, Test & Verification Commands

Ensure `$HOME/.cargo/bin` is on `PATH` when invoking `cargo`.

```bash
# 1. Full workspace unit & integration tests (must pass before any commit/deploy)
cargo test --workspace

# 2. Corpus evaluation gate (Layer 1 accuracy & zero false-positive check; supports --lang es|fr and --without-count2w)
cargo run --release -p smartkey-cli --bin smartkey-dev -- eval

# 3. Rebuild embedded English & Vietnamese v3 packs after editing dicts/* recipes/overlays
cargo run --release -p smartkey-cli --bin smartkey-dev -- build-lexicon
# Or build/verify a single Tier A/B pack:
cargo run --release -p smartkey-cli --bin smartkey-dev -- build-pack <lang|all> [--fetch] [--verify]

# 4. Verify version parity across Cargo.toml, CMakeLists.txt, and PKGBUILD
./scripts/check-versions.sh

# 5. Cut and publish a new GitHub release on demand
./scripts/release.sh [patch|minor|major|<X.Y.Z>] [--title "<subtitle>"] [--dry-run]
```

## Automatic Local Deploy After Green Iterations

After completing and verifying a development iteration on `main` (in the primary workspace) that modifies runtime code or pack data (`crates/`, `adapters/`, or `dicts/`), **automatically build, install, and restart the live Fcitx5 addon**:

```bash
./adapters/fcitx5-smartkey/scripts/install-local.sh
~/.local/bin/smartkey status
```

- **Why:** `smartkey reload` only reloads `~/.config/smartkey/rules.toml`. Changes compiled into `smartkey-core`, `smartkey-ffi`, `smartkey-cli`, or `adapters/fcitx5-smartkey` require rebuilding `~/.local/lib/fcitx5/libsmartkey.so` and restarting Fcitx5 in-place over DBus (`org.fcitx.Fcitx.Controller1.Restart`), which `install-local.sh` handles automatically.
- **When to skip auto-deploy:**
  1. Tests are failing or edits are unfinished/unverified WIP.
  2. Working inside an unmerged secondary git worktree (`.worktrees/*`).
  3. Only documentation (`docs/`, `*.md`) changed.

## Domain & Packaging Invariants

- **XDG / Fcitx5 Path Contract:** Keep user-local install paths aligned with Fcitx5 `StandardPaths` and XDG (`~/.local/bin/smartkey`, `~/.local/lib/fcitx5/libsmartkey.so`, `~/.local/share/fcitx5/addon/smartkey.conf`, `~/.local/share/smartkey/dicts/{en,vi}.skdict`, `~/.config/smartkey/rules.toml`, `~/.local/state/smartkey/`).
- **Zero False-Positive Guardrails:** Changes to `crates/smartkey-core/src/langs/latin/scorer/`, `crates/smartkey-core/src/kernel/casing.rs`, or `crates/smartkey-core/src/langs/vi/vi_telex/` must preserve English and Vietnamese valid-word shields (`corpus_eval`, `learning_eval`, `vi_lotus_eval`).
- **Moving the Repository Checkout:** If the repository folder is moved on disk, delete `adapters/fcitx5-smartkey/build/` once before running `install-local.sh` so CMake regenerates its cached absolute source path.

## Documentation Hygiene (`docs/`)

- **Keep in `docs/`:** Living reference guides (`usage.md`, `tui.md`, `architecture-and-plan.md`, `competitor-analysis.md`, `future-work.md`), durable lessons (`docs/learnings/`), and active or paused specs/scouting reports.
- **Keep ephemeral prompts out:** Do not commit one-off delegated worker prompts (`prompt-*.md`) into `docs/`; keep them in session scratch or artifacts.
- **Delete on close-out:** When an audit (`findings-*.md`, `*-audit.md`), handoff (`handoff-*.md`), or completed RFC finishes, extract durable invariants into `docs/learnings/` (via `compound`) and remove the working doc in the same commit—git history preserves the archive without polluting agent search.
