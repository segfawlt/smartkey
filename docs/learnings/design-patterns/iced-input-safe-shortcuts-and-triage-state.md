---
title: Iced Input-Safe Single-Key Shortcuts, Scrollable Footer Layout, and Triage State
category: design-patterns
module: crates/smartkey-gui/src/app.rs
tags: [gui, iced, shortcuts, scrollable, review, batch, state]
problem_type: design-decision
date: 2026-11-29
last_updated: 2026-11-30
---

# Iced Input-Safe Single-Key Shortcuts, Scrollable Footer Layout, and Triage State

## Context

Adding keyboard triage (`↑`/`↓`, `Space`, `K`, `D`), search, sort, row checkboxes, and batch Keep/Remove to `smartkey-gui`'s Review screen exposed three `iced 0.14` interaction and state traps: raw keyboard subscriptions firing while typing in search boxes, `Length::Fill` footer spacing collapsing inside vertical `scrollable`, and array-index selection/checks drifting across live refreshes and filters.

## Guidance

1. **Use `iced::event::listen_with` with `Status::Captured` for bare-key shortcuts AND `Esc`:** `iced::keyboard::listen()` receives events without widget capture status, so unmodified single keys hijack search inputs. Subscribe via `iced::event::listen_with` and ignore BOTH unmodified bare keys AND `Named::Escape` when `status == iced::event::Status::Captured` (`iced_widget`'s `TextInput` calls `shell.capture_event()` on `Esc` when unfocusing itself; firing `EscapePressed` alongside it wipes selections or closes tool drawers). Conversely, route `Tab`/`Shift+Tab` to `operation::focus_next()`/`focus_previous()` before the `captured` gate (since `TextInput` leaves `Tab` uncaptured), keep `Ctrl+...` commands global, and remember `iced_core::widget::Id::new` is `const fn` taking only `&'static str`.
2. **Pin inspector footers outside `scrollable`, never via `height(Fill)` inside it:** A vertical `iced::widget::scrollable` measures children under infinite max height, collapsing `space::vertical()` / `.height(Fill)` layouts. Wrap the scrollable body in `container(styled_scroll(p, inspect)).height(Fill)` inside an outer `column![..., footer_notes].height(Fill)` instead, and keep any bottom toast/undo bar at fixed height so auto-expiring toasts never shift rows under the cursor.
3. **Key selections and checks by stable identity across live `refresh()` ticks and filters:** Newest-first Activity logs insert at index `0` every 4 seconds (`Tick`), silently shifting raw array indices (`activity_selected`, `review_selected`, `dict_selected`). Snapshot each selected row's stable key before replacing `self.snapshot`, restore by identity lookup in `*_view` afterwards, pause background `Tick` reloads while forms/pickers/drafts/overlays are open, keep `review_checked` keyed by `ReviewItem::id` scoped to `review_view`, and use `smartkey_ui::ops::is_change_superseded` so Recent changes blocks out-of-order reverts that would erase newer writes and desync `undo_stack`/`redo_stack`.
4. **Preserve cursor position across single-item triage and keep `scroll_to` synchronized:** Capture `review_view` position `pos` before mutating so triage steps forward smoothly, and return `operation::snap_to(id, RelativeOffset { x: None, y: Some(ratio) })` when stepping selection with arrow keys so rows stay inside the viewport.

## Why This Matters

Prevents silent data loss (triage keys firing during search or batch actions mutating off-filter rows) and keeps inspector footers reliably anchored across window sizes.

## When to Apply

Apply whenever adding unmodified keyboard shortcuts, scrollable detail panes with pinned footers, or multi-select batch lists in `crates/smartkey-gui`.

## Examples

```rust
iced::event::listen_with(|event, status, _| {
    let iced::Event::Keyboard(kb) = event else {
        return None;
    };
    handle_shortcut(kb, status == iced::event::Status::Captured)
})
```

## References

0
