---
title: Iced 0.14 Text Wrapping Limits, Unified Row Selection, and Review Detail Formatting
category: design-patterns
module: crates/smartkey-gui/src/views/
tags: [gui, iced, wrapping, layout, review, dictionary, ergonomics]
problem_type: framework-constraint
date: 2026-11-29
---

# Iced 0.14 Text Wrapping Limits, Unified Row Selection, and Review Detail Formatting

## Context

While de-cluttering `crates/smartkey-gui` for a half-screen Niri tile (`~675 px` main canvas at `1.10x`), several subtle `iced 0.14.0` framework constraints and multi-widget layout bugs surfaced across Review, Activity, Dictionary, and the global footer.

## Guidance

1. **Do not assume `text::Wrapping::Ellipsis` exists in `iced 0.14.0`:** `iced_core 0.14.0` (`src/text.rs`) only defines `Wrapping::{None, Word, Glyph, WordOrGlyph}`. Prevent awkward single-word wrapping in narrow panes by shortening source copy semantically (e.g., `compact_review_detail` turning `"Typed 3× without fixing"` into `"Typed 3× · unused"`) and capping free-form metadata with `smartkey_ui::labels::truncate`.
2. **Check `ReviewSection::Almost` before substring source matching:** Staged items may still carry graduated-style `source` phrasing in backend metadata or test fixtures. Check `item.section == ReviewSection::Almost` before `source.contains("without fixing")` / `"unfixed"` so almost-learned rules never display as `"Typed 3×"`.
3. **Unify multi-widget row selection under a single container:** Placing a `checkbox` beside a styled `button` leaves only the button highlighted while the checkbox sits outside the highlight pill. Style the outer row container with `row_container_style(p, selected)` (`p.selection_bg` + `1px p.hairline`), set `row_inner_button_style(p, selected)` to a transparent active background (hover only when unselected), and match outer list padding (`[4, 8]`) + row left padding (`10`) to the top select-all utility bar (`left = 18`) and section headers (`left = 10` inside `[4, 8]` = `18`) for exact vertical checkbox alignment.
4. **Prevent row jitter when showing row actions only on selection:** Hiding repetitive per-row trash buttons in Dictionary reduces visual noise, but omitting the slot shifts row alignment when selecting. Render a `26×26` `space::horizontal().width(26).height(26)` placeholder on unselected rows so selection swaps in the icon button without layout jumps.
5. **Auto-hide idle footer toolbars and keep utility panes on demand:** Render the bottom Undo/Redo toast bar only when `self.toast.is_some() || can_undo || can_redo` (avoiding permanently disabled Undo/Redo chrome), keep the live status + refresh control in one borderless sidebar footer row, and gate secondary Dictionary tools (`Explain | Playground`) behind a toggleable `dict_tool_open` split (`FillPortion(11)` / `FillPortion(9)`) so Dictionary browsing gets full canvas width by default.

## Why This Matters

- Attempting to use non-existent `Wrapping::Ellipsis` fails compilation; uncontrolled verbose metadata wraps orphan words (`"since"`) onto a second line in narrow split panes.
- Misaligned checkboxes, split highlights, and repeating per-row delete icons create visual clutter typical of unpolished templates.

## When to Apply

Apply when authoring `iced 0.14` list views, multi-select queues, inline action slots, or narrow split panes under `crates/smartkey-gui/src/`. See also [Monotonic Surface Elevation Ladder and Segmented Control Contrast in Iced](./iced-monotonic-surface-ladder-and-segment-contrast.md).

## Examples

- Verified in `crates/smartkey-gui/src/app.rs` unit tests (`review_filter_sorts_and_search_work`, `dictionary_selection_and_tool_drawer_work`) and live Niri v7 captures (`smartkey-gui-v7-{activity,review,dictionary,settings}.png`).

## References

0
