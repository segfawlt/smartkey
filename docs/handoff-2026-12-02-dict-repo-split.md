# Handoff: Separating Dictionaries into `segfawlt/smartkey-dicts` (Linux First)

> **Source:** Imported from `precision@dell` session *Smartkey Vietnamese Dict Check* (`2026-12-01`).  
> **Companion docs:** [rfc-multilang-dict-packs.md](./rfc-multilang-dict-packs.md), [usage.md](./usage.md), [future-work.md](./future-work.md).

## 1. Purpose & Current Baseline

This handoff captures the investigation and agreed Linux-desktop architecture for moving all dictionary sources and compiled `.skdict` packs out of `segfawlt/smartkey` into `segfawlt/smartkey-dicts`.

### Verified Current Layout (`v0.4.1`)

| Artifact or Repo | Current Contents | Notes |
| --- | --- | --- |
| `segfawlt/smartkey` ([dicts/vi/pack.toml](../dicts/vi/pack.toml)) | `vietnamese.cm.dict` (46.3K), `shorthand.tsv` (2.0K), `slang.txt` (1.3K), `pack.toml` (788B), plus `en`, `es`, `fr`, `spec` | All dictionary sources are currently tracked in the main repository. |
| Compiled Rust binaries ([lexicon.rs](../crates/smartkey-core/src/lexicon.rs)) | Embedded `en_lexicon.skdict` (5.1 MB) and `vi_lexicon.skdict` (72.4 KB) via `include_bytes!` | Controlled by default `bundled-en` and `bundled-vi` features in [Cargo.toml](../crates/smartkey-core/Cargo.toml). |
| Arch Linux & portable packages | Install external `en.skdict` and `vi.skdict` | Both [PKGBUILD](../packaging/arch/PKGBUILD) and [package-portable.sh](../scripts/package-portable.sh) ship `en` and `vi` packs. |
| Windows `.zip` ([build-windows.ps1](../scripts/build-windows.ps1)) | Embedded EXE/DLL lexicons only (0 external `.skdict` files) | Relies 100% on `bundled-en` and `bundled-vi`. |
| `segfawlt/smartkey-dicts` (`v0.1.0`) | English overlay only (`dicts/en/{dev_terms.txt,pack.toml,proper_nouns.tsv,slang.txt}` and `en.skdict`) | Frozen at `.skdict` v2 (`SKDICT02`), which SmartKey v3 rejects as `LegacyFormat`. |

### Why Dicts Were Merged Earlier & Current Breakage

- **Historical context ([rfc-multilang-dict-packs.md](./rfc-multilang-dict-packs.md)):** Dictionaries were merged into `smartkey` on `2026-11-16` so `dicts/<lang>/rules.toml`, `pack_builder`, and corpus tests evolved atomically without mirror drift.
- **Broken live updater:** `smartkey dict update <lang>` in [main.rs](../crates/smartkey-cli/src/main.rs) points to `segfawlt/smartkey` GitHub releases, which never uploaded standalone `.skdict` assets.

---

## 2. Settled Architecture Decisions

### Scope: Linux Desktop First (Windows Deferred)

- Focus implementation on Linux desktop packaging and runtime resolution first.
- Leave Windows TSF delivery for a later decision, updating only compile references to removed `bundled-*` Cargo features so `cargo check` stays green.

### Repository Split & Ownership

| Repo | Owns | Drops / Changes |
| --- | --- | --- |
| **`segfawlt/smartkey`** (engine) | Rust workspace (`smartkey-core`, `smartkey-ffi`, `smartkey-cli`, `smartkey-dev`), `adapters/fcitx5-smartkey`, `fcitx5-smartkey` `PKGBUILD`, portable tarball & `install.sh`, `tests/corpus/` | Deletes `dicts/` and `crates/smartkey-core/assets/{en,vi}_lexicon.skdict`; removes `bundled-en` and `bundled-vi` features (0 MB dicts in binary and git). |
| **`segfawlt/smartkey-dicts`** (packs) | `dicts/{en,vi,es,fr,spec}/` (migrated verbatim from `smartkey`), v3 CI builder (`.github/workflows/build-packs.yml`), Arch split-package `packaging/arch/PKGBUILD` (`pkgbase=smartkey-dicts`) | Upgrades from frozen v2 (`SKDICT02`, English-only) to v3 (`SKDICT03`), building and releasing `{en,vi,es,fr}.skdict`, checksums, and Arch `any` packages. |

### Three-Layer Linux Package Split

Model Linux distribution after `fcitx5` / `hunspell` / `tesseract`, with zero network calls during package-manager installs:

1. **`fcitx5-smartkey` (main package from `segfawlt/smartkey`):** Ships `libsmartkey.so`, Fcitx5 addon config, `smartkey`, and `smartkeyctl`. Zero GUI toolkits and zero `.skdict` files.
2. **`smartkey-gui` (optional package):** Ships the native settings/management GUI separately so minimal and tiling-WM users do not pull GUI toolkit dependencies.
3. **`smartkey-dict-{en,vi,es,fr}` (language packs from `segfawlt/smartkey-dicts`):** Single `PKGBUILD` with `arch=('any')` (since `.skdict` v3 is endian-explicit and arch-independent) installing `/usr/share/smartkey/dicts/<lang>.skdict`. `makepkg` fetches pinned assets via `source=()` and `sha256sums=()` at build time so `pacman -S` / `pacman -U` stays offline.

### No Background Dict Auto-Updates

SmartKey will **not** check for or download dictionary updates in the background:

- **IME privacy trust:** SmartKey hooks every keystroke and positions itself as privacy-first and offline. Background GitHub HTTP requests from an input method erode user trust.
- **Package-manager shadowing:** `resolve_dict_path()` checks `~/.local/share/smartkey/dicts/` before `/usr/share/smartkey/dicts/`. Engine downloads to `~/.local` silently shadow future `pacman`/`apt`/`dnf` upgrades in `/usr`.
- **Smaller runtime surface:** Dropping HTTP downloads lets `packaging/arch/PKGBUILD` drop `curl` from `depends` and avoids TLS, proxy, and GitHub rate-limit failures inside the CLI.

---

## 3. Open Decisions Before Editing

Resolve these two choices before starting implementation:

| **#** | **Decision** | **Option A** | **Option B** |
| --- | --- | --- | --- |
| **1** | **`smartkey dict update` CLI command** | **Drop `dict update` and `curl` completely** on PM-first Linux; keep `dict list`, `dict dir`, `dict install <lang> <local-file>`, and `dict remove <lang>` offline-only. | **Keep manual-only `dict update <lang>`** pointing to `segfawlt/smartkey-dicts` releases for portable-tarball or future Windows users (warn if `/usr` pack exists). |
| **2** | **How `fcitx5-smartkey` declares dict deps** | **Virtual `depends=('smartkey-dict')`** with `provides=('smartkey-dict')` on each `smartkey-dict-*` (like Arch `tesseract` -> `tesseract-data`); forces picking at least one pack, though manual `pacman -U` must pass both `.pkg.tar.zst` files together. | **`optdepends` on `smartkey-dict-{en,vi,es,fr}`**; allows clean zero-dict install, but `pacman -S fcitx5-smartkey` alone starts with no dictionaries until the user installs one. |

---

## 4. Cold-Start, Installers, Tests & CI Details

- **Cold-start with zero packs:** Engine starts cleanly because personal `rules.toml` and live `fcitx5-lotus` `vietnamese.cm.dict` still work. Update `smartkey status` and `smartkey dict list` to show an explicit hint to install `smartkey-dict-en` / `smartkey-dict-vi` or place packs in the dict directory.
- **Installer scripts:**
  - `scripts/install.sh` (Arch mode): Downloads `fcitx5-smartkey-*.pkg.tar.zst` plus `smartkey-dict-en-*.pkg.tar.zst` (and `smartkey-dict-vi-*.pkg.tar.zst` when `fcitx5-lotus` is detected or requested), verifies SHA-256, and installs in one `sudo pacman -U` transaction.
  - `scripts/install.sh --method portable` & `scripts/package-portable.sh`: Keep the portable tarball engine-only; download `en.skdict` (and `vi.skdict` if Lotus is detected) into `~/.local/share/smartkey/dicts/` with SHA-256 verification.
  - `adapters/fcitx5-smartkey/scripts/install-local.sh`: Installs engine/addon only, leaves existing `~/.local/share/smartkey/dicts/*.skdict` intact, and warns if none exist.
- **Offline unit tests (`cargo test --workspace --lib`):** Make `--lib` unit tests 100% synthetic by removing file reads of `dicts/*/proper_nouns.tsv` and `assets/en_lexicon.skdict` in `lexicon.rs` and updating the `store.rs` test to a synthetic lexicon.
- **Full-pack integration tests & `smartkey-dev eval`:** Update `corpus_eval`, `learning_eval`, `vi_lotus_eval`, `lotus_dict_authority`, and `dev.rs` to load `en.skdict` and `vi.skdict` via `resolve_dict_path()` (`SMARTKEY_DICT_DIR` -> `~/.local/share/smartkey/dicts` -> `/usr/share/smartkey/dicts`) instead of `from_bundled()`. Add a helper (`scripts/fetch-test-dicts.sh` or `smartkey-dev fetch-dicts`) to fetch pinned v3 packs into `target/test-dicts` for fresh CI checkouts.
- **Code cleanup:** Remove the 5 free helper functions across `scorer.rs`, `casing.rs`, `vi_telex.rs`, and `lexicon.rs` that existed only for `bundled_*` compilation.

---

## 5. Execution Order (Once Open Decisions Are Picked)

1. **Prepare `segfawlt/smartkey-dicts` first:**
   - Clone `segfawlt/smartkey-dicts` locally alongside `smartkey` and migrate `dicts/{en,vi,es,fr,spec}` verbatim.
   - Upgrade `.github/workflows/build-packs.yml` to build v3 packs via `smartkey-dev build-pack all --dicts-dir ... --fetch --verify`, check out `segfawlt/smartkey` to run `SMARTKEY_DICT_DIR=$PWD/dist cargo test --workspace` and `smartkey-dev eval`, and publish `.skdict`, `SHA256SUMS`, and `smartkey-dict-{en,vi,es,fr}-*.pkg.tar.zst` on tag `v*`.
   - Add `packaging/arch/PKGBUILD` (`pkgbase=smartkey-dicts`), build/verify all 4 v3 packs locally, and cut a v3 release (e.g., `v0.2.0` or `v3.0.0`) so installers have live assets immediately.
2. **Decouple `segfawlt/smartkey`:**
   - Remove `bundled-en` / `bundled-vi` Cargo features, `crates/smartkey-core/assets/{en,vi}_lexicon.skdict`, `dicts/`, and the orphaned `bundled_*` helpers.
   - Apply Decision 1 (`dict update` removal or manual-only `smartkey-dicts` URL) and Decision 2 (`depends=('smartkey-dict')` vs `optdepends`).
   - Switch integration tests and `smartkey-dev eval` to `resolve_dict_path()` / `SMARTKEY_DICT_DIR`, keeping `--lib` synthetic.
   - Update `packaging/arch/PKGBUILD`, `scripts/package-portable.sh`, `scripts/install.sh`, `install-local.sh`, `AGENTS.md`, `README.md`, and [rfc-multilang-dict-packs.md](./rfc-multilang-dict-packs.md).
3. **Verify:**
   - Run `SMARTKEY_DICT_DIR=/nonexistent cargo test --workspace --lib`.
   - Run `SMARTKEY_DICT_DIR=<built-v3-packs> cargo test --workspace` and `smartkey-dev eval`.
   - Run `cargo clippy --workspace --all-targets -- -D warnings` and deploy locally to Fcitx5.
