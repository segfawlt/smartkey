# SmartKey TUI Guide

The SmartKey terminal UI (`smartkey tui`) lets you inspect live autocorrect activity, audit learned rules, edit your personal dictionary, and adjust settings from one keyboard- and mouse-driven interface.

Every edit saved inside the TUI updates `~/.config/smartkey/rules.toml` (and `learner_state.json` when reviewing) under a sidecar file lock, then immediately tells the running Fcitx5 daemon to reload.

## Launching and CLI options

Run either `smartkey tui` or its alias `smartkey ui` inside an interactive terminal:

```bash
smartkey tui [--dir <PATH>] [--log-dir <PATH>]
```

| Flag | Default | Purpose |
|---|---|---|
| `--dir <PATH>` | `~/.config/smartkey` | Directory containing `rules.toml` and `learner_state.json`. |
| `--log-dir <PATH>` | `~/.local/state/smartkey/logs` | Directory containing daily `events-*.jsonl` activity logs. |
| `-h`, `--help` | — | Print CLI usage, screen overview, and key summary. |

**Runtime behavior:**
- **Auto-refresh:** Reloads disk state every 4 seconds when idle (no modal open, not typing a search filter, and not dragging a border). Press `r` anytime to force an immediate reload.
- **Minimum terminal size:** Requires at least `24×8` cells; smaller windows display a size warning until enlarged or closed with `q`.
- **Live Fcitx5 sync:** Saved edits trigger `fcitx5-remote -r` (falling back to DBus `ReloadConfig`). If Fcitx5 is offline, changes still save and the toast notes `(saved; Fcitx5 is not running)`.

---

## Interface layout and responsive modes

The TUI adapts its layout to your terminal width and zoom state (`z`):

- **Left sidebar (`width >= 70`, enough vertical rows for navigation and status, and unzoomed):**
  - **Navigation box (top):** Lists `1 Activity`, `2 Review`, `3 Dictionary`, and `4 Settings`, with a yellow badge showing how many items await review.
  - **Status panel (bottom):** On Fcitx5 sessions displays `Fcitx5` (`running` / `stopped`) and `Lotus` (`vi off` / `vi on` / `vi missing`); on IBus-primary sessions displays `IBus` (`running` / `stopped`) and omits `Lotus`. Also shows `Updated` age, `Mode` (strength + spelling dialect), `Undo` mode and window, `Last app`, `Last 24 hours` fix/undo counts and acceptance rate, `Brain` totals (`<words>w <fixes>f <blocks>b`), `Watching` staged count, and unsaved/session `Changes` (using a compact layout when vertical space is tight).
- **Compact header (`width < 70`, short terminals, or zoomed):** Replaces the left sidebar with a single top bar showing engine status (`● on` / `● off`), numbered screen tabs, pending review count, and `[zoom]` when zoomed.
- **Side-by-side detail pane (`width >= 84` and unzoomed):** Splits the main workspace between the list on the left (default `58%`) and a contextual detail, inspect, or help pane on the right.
- **Bottom bars:** Reserves up to 2 lines for critical status banners (read-only parse lock, stopped Fcitx5/IBus daemon, or missing `fcitx5-lotus` on Fcitx5 sessions), 1 line for action toasts (`· u undo`) or environment warnings, and 1 line for context-sensitive key hints.

---

## Global controls, vim motions, and mouse support

### Global keys

| Key | Action |
|---|---|
| `1` – `4` | Jump directly to Activity (`1`), Review (`2`), Dictionary (`3`), or Settings (`4`). |
| `Tab` / `Shift+Tab` | Cycle to the next or previous screen. |
| `Ctrl+h` / `Ctrl+l` | Move focus between the left sidebar and the main pane. |
| `Esc` | Cancel visual selection, clear an active `/` filter, or move focus to the sidebar. |
| `j` / `k` or `↓` / `↑` | Move selection down or up one row. |
| `Ctrl+d` / `Ctrl+u` | Jump down or up 10 rows. |
| `Ctrl+f` / `Ctrl+b` or `PgDn` / `PgUp` | Jump down or up 20 rows (or one page). |
| `gg` / `G` | Jump to the first or last row. |
| `v` / `V` | Toggle visual range selection on supported screens (`Review` Queue and `Dictionary`). |
| `u` | Undo the last TUI change (except on `Review → Recent changes`, where `u` reverts/reapplies the selected history row). |
| `Ctrl+r` | Redo the last undone change. |
| `r` | Reload `rules.toml`, `learner_state.json`, and logs from disk. |
| `<` / `>` | Shrink or widen the focused split: sidebar width (`16–34`), Activity 2×2 grid columns (`25–75%`), or list/detail split (`35–80%`). |
| `+` / `-` | Resize vertical splits: Activity 2×2 grid rows (`25–75%`) or Review `Inspect` / `Actions` height (`35–80%`). |
| `=` | Reset all split sizes and zoom back to defaults. |
| `z` | Toggle zoom mode (hides the sidebar and detail pane to maximize the active list). |
| `?` | Open the context-aware keybinding help modal. |
| `q` / `Ctrl+c` | Quit the TUI (`Ctrl+c` exits immediately even inside modals or search input). |

**When the sidebar is focused (`Ctrl+h`):** Use `j`/`↓` and `k`/`↑` to cycle screens, `G` to jump to Settings, and `Enter`, `l`, `→`, or `Esc` to return focus to the main window.

### Mouse controls

Mouse capture is enabled automatically (clicks and drags are ignored while a modal or `/` filter input is active; scroll wheel still scrolls Help and Explain modals):

- **Left-click:** Click sidebar items or compact header tabs to switch screens, click `Queue` / `Recent changes` or Dictionary section headers to switch tabs, or click any row to select it.
- **Drag borders:** Drag the divider between the sidebar and main area, between list and detail panes, or between Activity 2×2 grid quadrants to resize.
- **Scroll wheel:** Scroll over the navigation box to switch screens, or scroll over any list or quadrant to move selection by 3 rows.

---

## Screen 1 — Activity (`1`)

Activity shows up to 400 events from the last 3 days of `events-*.jsonl` logs. Consecutive `AppBypass` events for the same app collapse into a single row with a repeat counter (`×N`).

### Views and filtering

- **List view (default):** Shows `When`, `Change`, `Why`, `App` (tagged with `[lang]` for non-English), and `Note` (`App` and `Note` hide automatically on narrow terminals under 70 inner columns). The right `Details` pane shows the full explanation, timestamp, app name, and available row hotkeys.
- **2×2 Split view (`m`):** Groups events into four live quadrants (`Auto-fixes`, `Telex / VI`, `Edits & undos`, and `Learning & missed`), excluding `AppBypass` entries. On terminals under `64×12` or when zoomed, one quadrant shows at a time with an `[N/4 · h/l]` indicator.
- **Live search (`/`):** Filters rows as you type across `Change`, `Why`, and `App`. Press `Enter` to keep the filter and browse results, or `Esc` to clear it.
- **Category filter (`f` in List view):** Cycles through `everything` → `fixes` → `undos and hand fixes` → `missed words` → `app focus`.

### Screen-specific keys

| Key | Action |
|---|---|
| `m` | Toggle between List view and 2×2 Split view. |
| `h` / `l` or `←` / `→` | Move between left and right quadrants in Split view. |
| `J` / `K` | Move between top and bottom quadrants in Split view. |
| `[` / `]` | Cycle backward or forward through Split view quadrants. |
| `/` | Open live substring filter. |
| `f` | Cycle category filter (List view only). |
| `e` | Toggle SmartKey autocorrect on or off globally (`[settings].enabled`). |
| `x` | Open the **Explain** modal prefilled with the selected event's token(s). |
| `Enter` | Open the **Actions** menu for the selected event. |

### Direct row actions (when valid for the selected event)

| Key | Action |
|---|---|
| `b` | Block this correction permanently (`blocklist`). |
| `a` | Save as a permanent fix (`[corrections]`) or phrase fix (`[context_corrections]`). |
| `w` | Add the word to your personal dictionary (`personal_dict` / `[lang.<id>].personal_dict`). |
| `p` | Open the **App profile** picker (`Built-in`, `Off`, `Browser`, `Chat`, `Prose`) for that event's app. |
| `v` | Jump straight to the `Review` screen (shown on newly learned rules). |

**Using the Explain modal (`x`):** Edit the prefilled text and press `Enter` to inspect how Layer 1 scores that token, including thresholds and top 5 candidates. You can pass a preceding word (`"over ther"`) or language prefix (`"vi:nuowcss"`, `"es:porblema"`, `"fr:..."`).

---

## Screen 2 — Review (`2`)

Review helps you audit automatic learning and inspect or revert changes made in the current TUI session. Switch between its two tabs — **`Queue`** and **`Recent changes`** — with `h`/`l`, `←`/`→`, or `[`/`]`.

### Queue tab

SmartKey assigns learned items confidence tiers (`Suspect`, `Provisional`, `Confirmed`, `Manual`) and stages repeated manual fixes in `learner_state.json`. The `Queue` surfaces items that need your eyes across up to three sections (jump between sections with `{` and `}`):

1. **Learned rules to check:** Auto-learned words, fixes, and Telex passthroughs marked `Suspect` or `Provisional`, sorted with `Suspect` items and highest undo strikes first.
2. **Fixes blocked after you undid them:** Auto-created blocklist pairs that are still `Suspect` or `Provisional`.
3. **Almost learned (most repeated first):** Up to 20 staged candidates observed at least twice (`>= 2×`) before graduation. Single-observation (`1×`) staged candidates are counted in the sidebar under `Watching`.

The right side splits into **`Inspect`** (type badge, rule details, diagnosis, source, usage hits/strikes, and apps seen over the last 3 days) and **`Actions`**.

| Key | Action |
|---|---|
| `{` / `}` | Jump to the previous or next Queue section. |
| `Space` | Toggle `[x]` mark on the current row (or mark the active visual range) and step down. |
| `v` / `V` | Toggle visual range selection (`Esc` clears). |
| `a` | **Keep / Promote:** Locks a rule at `Manual` confidence in `rules.toml`, or immediately promotes an `Almost learned` entry into `rules.toml`. |
| `d` / `Del` | **Remove / Dismiss:** Deletes a learned rule or dismisses a staged candidate immediately for one item (opens confirmation when 2+ visual items are selected). |
| `A` | Keep / promote all `[x]`-marked items in batch. |
| `D` | Remove / dismiss all `[x]`-marked items (after confirmation). |

### Recent changes tab

Lists up to 200 mutations made during the current TUI session newest-first (`+ Added`, `✓ Kept`, `× Removed`, `⊘ Blocked`, `~ Changed`) alongside a `Change details` pane.

- Press **`u`** or **`Enter`** on any row to revert an active change — or reapply a row already marked `reverted`.

---

## Screen 3 — Dictionary (`3`)

Dictionary manages every personal list stored in `rules.toml` across five tabs, sorted case-insensitively by the first column. Switch tabs with `h`/`l`, `←`/`→`, or `[`/`]`.

| Tab | Columns shown | Purpose |
|---|---|---|
| **Words** | `Word`, `Language`, `Added by`, `Used`, `Last used` | Personal words shielded from autocorrect and eligible as targets. |
| **Fixes** | `Typed`, `Becomes`, `Only after`, `Language`, `Added by`, `Used` | Direct word replacements and context-only phrase fixes (`Only after`). |
| **Snippets** | `Trigger`, `Expands to` | Text shortcuts expanded on word boundaries (`[snippets]`). |
| **Never fix** | `Typed`, `Never change to`, `Added by` | Blocked correction pairs (`blocklist`). |
| **Telex keep** | `Keys typed`, `Added by` | Raw ASCII words preserved untouched in `vi-lotus` mode. |

### Keys and adding entries

- **`/`:** Filter rows live across all columns of the active tab (`Esc` clears).
- **`n`:** Open the **Add** form for the active tab (`Tab` / `↓` and `Shift+Tab` / `↑` move between fields; `Enter` jumps to the first missing required field or saves; `Esc` cancels). Optional `Only after word` in **Fixes** creates a `[context_corrections]` entry.
- **`v` / `V` + `d` / `Del`:** Delete a single entry immediately, or select a visual range and press `d` / `Del` to confirm batch removal.

**CLI-only rule operations:** Pruning stale low-hit rules (`smartkey rules prune`), pinning curated capitalization (`smartkey rules add pin <word>`), and managing `.skdict` language packs (`smartkey dict ...`) are handled in the CLI; see [Usage & CLI reference](./usage.md).

---

## Screen 4 — Settings (`4`)

Settings edits `[settings]`, `[learning]`, `[plugins]`, `[app_profiles]`, and `[diagnostics]` directly in `rules.toml`, with live descriptions in the right (or bottom on narrow terminals) **`About this setting`** pane. Jump between groups with `{` and `}`.

| Group | Setting | Values / Range |
|---|---|---|
| **Correction** | `Strength` | `careful` (conservative), `balanced`, `eager` (aggressive) |
| | `Spelling` | `US + UK` (`mixed`), `US` (`en_US`), `UK` (`en_GB`) |
| | `Fix missed spaces` | `on` / `off` (splits clipped pairs like `ofthe`) |
| | `Add apostrophes` | `on` / `off` (`dont` → `don't`) |
| | `Fix Shift slips` | `on` / `off` (`THis` → `This`) |
| | `Capitalise names` | `on` / `off` |
| | `Expand shorthand` | `on` / `off` (`w/` → `with`) |
| | `Capitalise "i"` | `on` / `off` |
| | `Capitalise sentences` | `on` / `off` |
| **Undo** | `Backspace undo` | `stepwise`, `instant`, `off` |
| | `Undo window` | `100–60000 ms` (`0.1s–60.0s`, step `500 ms`) |
| **Learning** | `Learning mode` | `full`, `fixes only` (`fixes_only`), `off` |
| | `Learn new words in` | `everywhere`, `skip browsers` (`skip_browsers`), `prose only` (`prose_only`) |
| | `Fixes before learning` | `1–5 x` (step `1`) |
| | `Uses before saving word` | `0–10 x` (step `1`, `0` disables) |
| | `Undos before blocking` | `1–5 x` (step `1`) |
| | `Forget pending counts` | `0–365 days` (step `1`, `0` keeps forever) |
| **Vietnamese** | `Work with fcitx5-lotus` | `on` / `off` (`plugins.vi_lotus`) |
| **Apps you typed in recently** | Recent apps (up to 15) + overridden apps | `Built-in`, `Off` (bypass), `Browser`, `Chat`, `Prose` |
| | `Unlisted apps` | `built-in` (auto-classify), `prose`, `off` (strict bypass), `browser`, `chat` |
| **Logs and diagnostics** | `Activity log` | `on` / `off` |
| | `Log detail` | `important only` / `every word` |
| | `Keep logs` | `0–3650 days` (step `1`, `0 = forever`) |
| | `Near-miss range` | `0.00–1.00` (step `0.05`) |
| | `Key trace` | `on` / `off` |
| | `Comment learned rules` | `on` / `off` |

### Keys

- **`←` / `→` or `h` / `l`:** Toggle booleans, cycle options, step numeric values, or cycle app modes inline.
- **`Enter` / `Space`:** Advance booleans/choices, open the numeric input modal (`EditNumber`) on number settings, or open the **App profile** picker on app rows.

> [!TIP]
> Turn **Key trace** (`Key trace: off`) back off once you finish debugging an input issue. Tracing writes verbose per-keystroke JSONL logs (rotated daily at 16 MiB) that can grow around 20 MiB per day during active typing.

---

## Troubleshooting and safety guards

- **Syntax error in `rules.toml` (red banner):** If a manual edit breaks TOML syntax, the TUI enters read-only parse-lock mode and shows `rules.toml can't be read, so changes are blocked`. You can still browse Activity, inspect logs, and run `Explain`, while every write or undo is safely refused before touching disk. Fix `rules.toml` in your editor and wait up to 4 seconds (or press `r`) to unlock automatically.
- **`Fcitx5 is not running` (yellow banner):** SmartKey is not receiving keystrokes. Start `fcitx5 -d` (or `fcitx5 -r -d`) and verify routing with `smartkey status`.
- **`Vietnamese support is on, but fcitx5-lotus is not installed` (yellow banner):** Either install `fcitx5-lotus` or switch `Work with fcitx5-lotus` off under **Settings**.
- **Environment warnings (bottom toast):** Warnings about missing `XMODIFIERS=@im=fcitx` or `GTK_IM_MODULE=fcitx` on Wayland match `smartkey status`; see [Desktop IM environment](./usage.md#desktop-im-environment) for fixes.
