---
title: Monotonic Surface Elevation Ladder and Segmented Control Contrast in Iced
category: design-patterns
module: crates/smartkey-gui/src/theme.rs
tags: [gui, iced, gtk4, theme, contrast, dark-mode, segmentation]
problem_type: design-decision
date: 2026-11-29
last_updated: 2026-11-30
---

# Monotonic Surface Elevation Ladder and Segmented Control Contrast in Iced

## Problem

Adopting upstream GTK4/Dank CSS tokens (`window_bg_color`, `sidebar_bg_color`, `card_bg_color`, `view_bg_color`) directly produced an inverted elevation ladder in `smartkey-gui` dark mode:

- `@define-color sidebar_bg_color #1c2024` made the sidebar lighter than `window_bg_color #161a1d`.
- Segmented tracks used `surface_alt` (`#242a33`), while the active segment used `surface` (`#1c2027`), making the selected option **darker** than its surrounding track and indistinguishable except by a thin border.
- Inspector panes used a brighter `surface` background than the adjacent list (`bg`), creating a patchwork `[light | dark | light]` column layout amplified by nested `diff_card` boxes.

## Symptoms

- Active segmented buttons (`All`, `Queue`, `Typing`, `Eager`, `US`, `Stepwise`) appeared sunken instead of raised in dark mode.
- Sidebar and right inspector competed visually with the primary list surface inside narrow half-screen Niri tiles (`~872 px` logical width).

## Solution

Derive the entire elevation ladder monotonically from the resolved `(bg, text)` pair in `AppPalette::from_base()` (`crates/smartkey-gui/src/theme.rs`), preserving desktop hue/accent tokens while discarding mismatched upstream surface overrides:

- **Dark mode (`luminance(bg) < 0.45`):** `sidebar = blend(bg, BLACK, 0.14)`, `track_bg = blend(bg, BLACK, 0.22)`, `surface_alt = blend(bg, BLACK, 0.10)`, `surface = blend(bg, WHITE, 0.045)`, `elevated = blend(bg, WHITE, 0.10)`.
- **Light mode:** Use `bg = #F6F7F9` in `neutral_light()` instead of `#FFFFFF` so cards and active pills lift cleanly above the canvas. Derive `sidebar = blend(bg, text, 0.045)`, `track_bg = blend(bg, text, 0.075)`, `surface_alt = blend(bg, text, 0.035)`. Lift `surface = blend(bg, WHITE, 0.60)` and `elevated = WHITE` whenever `luminance(bg) <= 0.99` (weighted-RGB `luminance(#F6F7F9)` is `~0.968`, so a `0.96` threshold wrongly puts soft-grey canvases in the pure-white fallback), and step downward subtly (`0.022` / `0.045`) only when an upstream palette supplies near-pure-white `bg` (`> 0.99`).
- **Startup mode parity:** Initialize `App::new`'s fallback `system_mode` to `Mode::Light` matching `--print-theme` (`main.rs`), avoiding a dark first-frame flash on light desktops lacking parseable GTK/KDE/qt6ct files.
- Keep `pane_surface_style(p)` on `p.bg` and flatten inspector headers directly onto the pane without nested `diff_card` containers.
- Draw segmented tracks on `p.track_bg` and active segment pills with `p.elevated` (zero border on dark, `1px p.hairline` on light).
- Reserve segmented tracks for tight mutually exclusive switches (`Queue | Changes`, `Explain | Playground`, `Careful | Balanced | Eager`); use underline tab strips (`tab_button_style` + `tab_indicator_style`) flush on a hairline for section/filter navigation.

## Why This Matters

- Enforcing `luminance(sidebar) <= luminance(bg) < luminance(surface) < luminance(elevated)` and `luminance(track_bg) < luminance(elevated)` prevents inverted active states across GTK4, KDE, qt6ct, and fallback palettes.
- Sharing `p.bg` across split panes eliminates patchwork contrast and keeps the user's eye on the actual list and action controls.

## Prevention

Keep `dark_palette_is_monotonic`, `light_palette_is_monotonic`, and the luminance assertions inside `parses_gtk4_import_and_define_color_refs` (`crates/smartkey-gui/src/theme.rs`), and see [Iced GTK Scale Detection, Adwaita Sans Weights, and Niri Tiled Layouts](./iced-gtk-scale-and-tiled-typography.md) for layout width budgets (`SIDEBAR_W = 196.0`, `HEADER_H = 48.0`).

## References

0
