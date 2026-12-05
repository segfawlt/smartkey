---
title: Iced GTK Scale Detection, Adwaita Sans Weights, and Niri Tiled Layouts
category: design-patterns
module: crates/smartkey-gui/src/theme.rs
tags: [gui, iced, gtk4, typography, scaling, niri, wayland]
problem_type: design-decision
date: 2026-11-29
last_updated: 2026-11-29
---

# Iced GTK Scale Detection, Adwaita Sans Weights, and Niri Tiled Layouts

## Context

`smartkey-gui` uses pure-Rust `iced 0.14.0` on Linux desktop environments (including GNOME/GTK4 under Niri Wayland). Without explicit desktop integration and typography governance, the window rendered undersized relative to GTK4 apps (`1.0x`), used fallback fonts lacking distinct weights (`Noto Sans` has no `SemiBold`), clipped multi-column tables inside half-screen Niri tiles, and suffered drifting text sizes across view modules.

## Guidance

1. **Detect GNOME/GTK font and scale before KDE/Qt:** Read `~/.config/gtk-4.0/settings.ini`, `~/.config/gtk-3.0/settings.ini` (`gtk-font-name`), and `gsettings get org.gnome.desktop.interface font-name` before checking `kdeglobals` or `qt6ct`. Normalize against a `13.5 px` base so GNOME `11pt` resolves to `1.10x` (`10pt -> 1.00x`, `12pt -> 1.20x`).
2. **Verify font weight coverage on the host:** `Adwaita Sans` provides distinct `Regular`, `Medium`, `SemiBold`, and `Bold` faces (confirmed via `fc-match`). Set `.default_font(typo::default_font())` after probing UI fonts at startup.
3. **Centralize typography and enforce with grep:** Route every text size, weight, color, and button `Wrapping::None` through `src/typo.rs` (`body_14_strong` for primary vs `meta_12` for secondary hierarchy), and keep `! rg -n '\btext\([^)]*\)\.size\(' crates/smartkey-gui/src/app.rs crates/smartkey-gui/src/views/` clean.
4. **Design for half-screen Niri tiles (`~872 px` logical width at `1.10x`):** Keep chrome widths compact (`SIDEBAR_W = 196.0`, `SEARCH_W = 180.0`, `HEADER_H = 48.0`) so headers and underline tab strips fit cleanly on one row (`~675 px` main canvas). Avoid 5–6 column horizontal tables inside split inspector layouts (`sidebar + list + inspector`): use a balanced `FillPortion(11)`/`FillPortion(9)` split for list+inspector views and structured 2-line rows.
5. **Keep chrome flat and monotonically elevated:** See [Monotonic Surface Elevation Ladder and Segmented Control Contrast in Iced](./iced-monotonic-surface-ladder-and-segment-contrast.md) — use `AppPalette::from_base` so `sidebar <= bg < surface < elevated`, use `Shadow::default()`, avoid zebra striping, and organize long settings into a centered (`640 px`) tabbed preference layout.
6. **Focus-verify Niri window captures:** Poll `niri msg -j focused-window` until `id == win_id` and allow `0.5 s` settle delay before running `niri msg action screenshot-window --path ...`; capturing immediately after launch grabs the unfocused window behind it during focus animation.

## Why This Matters

Matching the host toolkit scale factor (`1.10x` on `11pt` GNOME), weight palette, and tiled viewport geometry makes a standalone `iced` binary look native alongside GTK4 apps without requiring a GTK wrapper or manual `--scale` flags.

## When to Apply

Apply whenever modifying `crates/smartkey-gui/src/theme.rs`, `typo.rs`, `app.rs`, or `views/*.rs`, or adding new split-pane screens or automated Niri screenshot verification.

## Examples

- `--print-theme` verification output on GNOME/GTK4 + Niri: `source: GTK4`, `font: Adwaita Sans`, `scale: 1.10x (GNOME 11pt)`.
- Uniformity gate command:
  `! rg -n '\btext\([^)]*\)\.size\(' crates/smartkey-gui/src/app.rs crates/smartkey-gui/src/views/`

## References

0
