---
title: Pure-Rust SVG Icons and Zero-Extra-Deps Packaging in Iced 0.14
category: design-patterns
module: crates/smartkey-gui/src/icons.rs
tags: [gui, iced, svg, packaging, ldd, pure-rust]
problem_type: design-decision
date: 2026-11-29
last_updated: 2026-11-29
---

# Pure-Rust SVG Icons and Zero-Extra-Deps Packaging in Iced 0.14

## Context

To replace plain Unicode glyphs (`+`, `x`, `->`, text badges) with crisp vector icons while keeping `smartkey-gui` a standalone pure-Rust binary with zero new system library or JS/CSS runtime dependencies (no WebKitGTK, GTK C bindings, or Electron/Tauri stack), `smartkey-gui` uses `iced`'s built-in SVG widget.

## Guidance

1. **Enable `"svg"` on `iced` in `crates/smartkey-gui/Cargo.toml` only:** `"svg"` pulls pure-Rust `usvg`/`resvg` statically into `smartkey-gui`. Keep the GUI crate excluded from the root Cargo workspace and build via `--manifest-path crates/smartkey-gui/Cargo.toml` so root `Cargo.lock` never picks up GUI dependencies (`! grep -q '^name = "iced"' Cargo.lock`), and verify `ldd ~/.local/bin/smartkey-gui` still links only `libgcc_s.so.1`, `libm.so.6`, `libc.so.6`, and `ld-linux-x86-64.so.2`.
2. **Tint monochrome white strokes dynamically:** Author 24x24 Lucide-style icons with `stroke='#ffffff'` and pass the semantic foreground color via `svg::Style { color: Some(color) }` so the same asset renders cleanly on dark surfaces, danger pills, and light accent primary buttons.
3. **Use `svg::Svg::new(...)` when importing `svg` module:** `use iced::widget::svg::{self, Handle};` shadows the `iced::widget::svg(...)` helper function in scope; call `svg::Svg::new(Handle::from_memory(bytes))`.
4. **Use single-quoted XML attributes inside `b"..."`:** Defining inline SVG byte slices with single-quoted attributes (`b"<svg ... stroke='#ffffff' ...>"`) avoids delimiter collisions (`br#"..."#` tripped `rustc` lexing on `stroke="#ffffff"` at `src/icons.rs:16`).
5. **`button::Style::text_color` does not override child SVG color:** Because `svg::Style { color: Some(color) }` locks the stroke tint on each `Svg` widget, icon-only hover actions (`ghost_icon_danger_style`) should communicate hover with a soft tinted background and border (`blend(bg, danger, 0.16)` fill + `blend(surface, danger, 0.40)` border) while keeping the resting SVG `p.muted`.

## Why This Matters

Statically linking `resvg`/`usvg` delivers resolution-independent vector icons and semantic dynamic recoloring while preserving zero-install Linux desktop distribution portability.

## When to Apply

Apply when adding vector icons to `crates/smartkey-gui/src/icons.rs`, updating `crates/smartkey-gui/Cargo.toml`, or checking binary dependency constraints before release.

## Examples

```rust
use iced::widget::svg::{self, Handle};
use iced::{Color, Element};

pub fn icon<'a, Message: 'a>(bytes: &'static [u8], size: f32, color: Color) -> Element<'a, Message> {
    svg::Svg::new(Handle::from_memory(bytes))
        .width(size)
        .height(size)
        .style(move |_, _| svg::Style { color: Some(color) })
        .into()
}
```

## References

0
