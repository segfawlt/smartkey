# Findings: TUI UX/UI Audit (2026-11-30)

> **Status:** Verified against the working tree after the `smartkey-ui` extraction (`ops.rs`, `types.rs`, and label helpers moved out of `crates/smartkey-cli/src/tui/`).
> **Scope:** `crates/smartkey-cli/src/tui/*.rs`, `crates/smartkey-ui/src/{types,labels,ops}.rs`, `docs/tui.md`. No files were changed by the audit.
> **Method:** Code reading plus live runs of `target/debug/smartkey tui` in a tmux pty at 20×6, 24×8, 60×16, 70×8, 80×24 and 110×32; injected SGR mouse events and synthetic `events-*.jsonl` / `learner_state.json` fixtures. `cargo test -p smartkey-cli --bin smartkey`: 24 passed — none of the items below are covered by tests.

## TL;DR

Thirteen user-visible problems were reproduced at runtime. The four highest-leverage ones are: keys still mutate config while the "window too small" screen is shown; the 4-second auto-refresh silently moves the selected row; the status toast never expires and permanently hides environment warnings; and mouse click targets are computed with hardcoded offsets that disagree with the rendered labels. Two further issues are confirmed from code only.

---

## High severity — reproduced at runtime

### 1. Undersized window still accepts mutating keys
- **Where:** `app.rs:2030-2040` (render bails below 24×8) vs `app.rs:849` (`handle_key` has no size guard).
- **Symptom:** The only visible text is "Window too small for SmartKey. Make it bigger or press q.", yet screen switches, `e`, `u`, `r`, layout keys and modal confirmations still act. A Confirm modal can be accepted while its prompt is invisible.
- **Verified:** tmux 20×6, pressed `1` then `e`; after resizing back, the header showed `● off` and `rules.toml` contained `enabled = false`.

### 2. Auto-refresh silently moves the selected row
- **Where:** `app.rs:171-217`, `app.rs:283-317`, `app.rs:456`, `mod.rs:107`.
- **Symptom:** `refresh()` rebuilds `activity` / `review` from disk and only clamps the index; it never anchors selection to row identity. Every 4 seconds while idle, Details pane, `x`, Enter and the direct `b`/`a`/`w` actions can silently retarget to a different event. `is_idle()` (`app.rs:167`) also ignores `visual_anchor`, so a visual range can shift mid-selection.
- **Verified:** Selected `alpha → beta` (110×32); appended one newer `autocorrect_applied` line to the log; after 4s the Details pane and Actions menu were on `gamma → delta` with no input.

### 3. Toast never expires
- **Where:** `app.rs:620-632`, `types.rs:86-89`, `sidebar.rs:231-246`.
- **Symptom:** `Toast` has no timestamp and is only ever set to `Some`; `render_toast` reads `env_warnings` only in the `None` arm. The first status message stays on the bottom line forever, hiding XMODIFIERS / GTK_IM_MODULE warnings and leaving stale advice such as `· u undo` after the undo stack is empty.
- **Verified:** `r` → "Reloaded from disk" still present 5s later and the XMODIFIERS warning never returned. A stale "Activity: 2×2 split…" also survived navigation to Settings.

### 4. Mouse hit targets disagree with rendered labels
- **Where:** `app.rs:1860-1869` (compact header), `app.rs:1882-1891` (Dictionary tabs), `app.rs:1870-1880` (Review tabs) vs `sidebar.rs:41-77`, `dictionary.rs:18-35`, `review.rs:31-55`.
- **Symptom:** Handlers use hardcoded offsets (`(rel-10)/10`, `rel/14`, `x+18`) while labels have variable widths and counts. `docs/tui.md:72` promises clickable tabs.
- **Verified (injected SGR clicks):**
  - 60×16 short compact header: click on `3 Dict` → opened **Review**.
  - 110×32 with `z` zoom (long labels): click on `3 Dictionary` → opened **Settings**. Long labels occur only when zoomed; narrow compact mode always uses short labels.
  - Dictionary: click on `Snippets` → selected **Fixes**; only the right half of the label mapped correctly.
  - Review: click on the closing `)` of `Queue (0)` → switched to Recent changes.

---

## Medium severity — reproduced at runtime

### 5. Help / Info modals clip at the documented 24×8 minimum
- **Where:** `modals.rs:345-348`, `modals.rs:370-412`, `modals.rs:20-27`, `app.rs:1799`.
- **Symptom:** `height = (lines+2).min(area.height-2)` gives 4 inner rows for 12 help lines; `Help` ignores every key except Esc/Enter/q/? and mouse wheel is ignored while a modal is open. Screen-specific bindings are unreachable.
- **Verified:** 24×8, `?` showed only `1-4, tab` and part of `esc / C-h l`.

### 6. Sidebar Status panel disappears at 70×8
- **Where:** `app.rs:2044-2058`, `sidebar.rs:82-85`, `sidebar.rs:123`.
- **Symptom:** With two banners the body is 4 rows; nav gets `Length(6)` and status `Min(0)`, so nav inner height is 2 and the Status box has height 0.
- **Verified:** 70×8, no banners: only the four nav rows rendered; `Fcitx5`, `Lotus`, `Updated`, `Mode`, `Undo`, `Last app`, 24-hour stats, `Brain` and `Watching` were all absent.

### 7. Hints, banners and compact header are clipped, not reflowed
- **Where:** `sidebar.rs:342-355`, `sidebar.rs:41-77`, `app.rs:2092`.
- **Symptom:** `render_hints` emits one 109-character line; `Paragraph` without `.wrap()` truncates.
- **Verified:** 80 cols → line ended `… <> resize   esc` (`sidebar`/`help`/`quit` invisible); 24×8 → only `j k move` and `⏎ actions`; compact header at 24 cols omitted `3 Dict` and `4 Set` entirely; parse error text cut to ~24 chars.

### 8. `x` Explain shortcut uses the wrong language
- **Where:** `app.rs:1246-1256` vs `ops.rs:1318-1328`, `ops.rs:1130-1142`, `labels.rs:17-25`.
- **Symptom:** The direct `x` path prefills from `explain_target()` (which returns only `(prev, token)`) with no language prefix, so `split_lang_prefix()` defaults to `en`. The Actions-menu Explain passes `row.lang`. On a Vietnamese row the two paths disagree, and neither path explains the Telex rescue (both report "leaves hocj as typed").
- **Verified:** VI event `hocj → học`: `x` → "Reason: skipped"; Enter→`x` → "Reason: real word", both with English thresholds.

### 9. Category filter is ignored in Activity 2×2 split
- **Where:** `app.rs:283-303` vs `app.rs:305-313`, `activity.rs:239-250`.
- **Symptom:** `activity_view` applies `activity_filter`, but `split_views` is rebuilt from all rows using only `matches_search`. Quadrant titles show search text but no filter indicator.
- **Verified:** Filter `fixes`, then `m`: `Edits & undos (1)` still displayed the manual-fix row.

### 10. Settings app rows skip "Built-in" on ←/→
- **Where:** `app.rs:1693-1707` vs `app.rs:1640-1645`.
- **Symptom:** Unconfigured app → `chosen = None` → `position().unwrap_or(0)` → `(0+1)%5` = `Off`/bypass. One arrow key silently disables SmartKey in that app; Built-in is only reachable through the Enter picker although hints advertise `←→ change`.
- **Verified:** On `obsidian  prose · default`, pressing `l` produced `off · your choice` and wrote `bypass = ["obsidian"]`.

### 11. "Marked 0 item(s)" when re-marking
- **Where:** `app.rs:1330-1337`.
- **Symptom:** `n` increments only inside `if review_marked.insert(...)`, so re-marking an already-marked range reports zero.
- **Verified:** Two staged items, `v`+`j`+Space → "Marked 2 item(s)"; repeat → "Marked 0 item(s)" while both rows showed `[x]`.

### 12. "active on disk" is stale in Recent changes
- **Where:** `app.rs:785-831`, `review.rs:443-452`.
- **Symptom:** A change is marked `reverted` only by explicit undo/revert. A later change that supersedes the same setting leaves the older row labelled "active on disk", and its inverse action is still offered.
- **Verified:** Strength `balanced → eager → balanced`; selecting the older `Strength: eager` row showed `Status  active on disk` and "Revert this change".

### 13. Numeric modal has no inline validation or visible range
- **Where:** `modals.rs:99-148`, `types.rs:608-614`, `store.rs:4135-4143`.
- **Symptom:** The modal shows "Now 5.0 s. Type a new value in milliseconds" with no range. Any digit/dot string is accepted and the modal closes; the backend then rejects it, discarding input and leaving a sticky red toast. UI spec says 500–60000 ms, store accepts 100–60000.
- **Verified:** Typed `999999999` into Undo window → `undo_window_ms 999999999 out of range (expected 100..=60000)`, input lost.

---

## Code-confirmed, not runtime-reproduced

- `+`/`-` adjusts `review_inspect_pct` on every screen, including screens where that pane is invisible (`app.rs:1023-1036`).
- Choosing "Built-in" in the AppPicker for an already-default app reports success although `apply()` returns no inverse (`ops.rs:142-149`, `app.rs:683-691`).
- `env_warnings` is computed once at startup (`app.rs:123`); fixing XMODIFIERS externally does not clear it.
- `Ctrl+f` moves 20 rows while `PageDown` moves 10 (`app.rs:889`, `app.rs:1215`); zoom shows `[zoom]` rather than `[N/4]` (`activity.rs:170-174`); `docs/tui.md:70` claims mouse capture is disabled in modals/filters but it is enabled once at `mod.rs:85`.

---

## Fix priority

1. Gate `handle_key` on the same minimum-size predicate as `render`, and refuse Confirm/Enter while the size warning is shown.
2. Anchor `activity_idx` / `review_idx` (and `visual_anchor`) to row identity across `refresh()`, or pause auto-refresh while a selection is active.
3. Add a timestamp/TTL to `Toast` and fall back to `env_warnings` when it expires.
4. Derive mouse hit rects from the same span widths used to render the compact header, Dictionary tabs and Review tabs; cover all five tabs with a test that clicks each label.
5. Make Help/Info modals scrollable (keys and wheel) and size them against content at 24×8.
6. Preserve the sidebar Status panel at 70×8 by shortening/collapsing rows rather than dropping the panel.
7. Carry `row.lang` through the `x` shortcut (prefix `vi:` / `es:` / `fr:`), and state in the Explain modal that Telex rescues are not scored by Layer 1.
8. Apply `activity_filter` to `split_views` and show the active filter in quadrant titles.
9. Start app-row `←/→` from the current effective profile or include "Built-in" as the first step forward.
10. Give `EditNumber` inline min/max feedback and keep the entered value on rejection.
</think:6124c78e><tool_call:6124c78e>shell<arg_key:6124c78e>command</arg_key:6124c78e><arg_value:6124c78e>cd /home/domixi/Projects/smartkey && git status --short docs/findings-2026-11-30-tui-ux-audit.md && wc -l docs/findings-2026-11-30-tui-ux-audit.md