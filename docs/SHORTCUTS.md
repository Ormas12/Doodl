# Keyboard Shortcuts

Source of truth: `handle_shortcuts` in `src/app.rs`, plus the File / Edit / Layer / View
menus and the canvas handlers in `canvas_area`. Shortcuts are ignored while typing in a
text field (`egui_wants_keyboard_input` guard), except where noted.

## Tools

| Keys | Action | Notes |
|---|---|---|
| `B` | Brush | — |
| `P` | Pencil | — |
| `E` | Eraser | — |
| `G` | Fill | Click canvas to flood-fill active layer with FG (tolerance 12) |
| `I` | Eyedropper / Picker | Click canvas to pick composite color; auto-switches back to Brush |
| `H` | Hand | Drag to pan (same as middle-drag) |

## Color / brush

| Keys | Action |
|---|---|
| `X` | Swap foreground / background (also the “Swap (X)” button) |
| `[` | Brush size − 4 px (min 0.5) |
| `]` | Brush size + 4 px (max 500) |

## Edit

| Keys | Action |
|---|---|
| `Ctrl+Z` | Undo |
| `Ctrl+Shift+Z` | Redo (menu label; `Shift` detected via modifiers) |
| `Ctrl+Y` | Redo (alternate binding, not shown in menus but handled) |

## File

| Keys | Action |
|---|---|
| `Ctrl+N` | New document dialog |
| `Ctrl+O` | Open (`.cfp` / `.png` / `.jpg` / `.jpeg` / `.webp`) |
| `Ctrl+S` | Save (prompts for path when none; deletes recovery file on success) |
| `Ctrl+Shift+S` | Save As |

## View

| Keys | Action |
|---|---|
| `Ctrl++` (`+` or `=`) | Zoom in (×1.2, max 1600%) |
| `Ctrl+-` | Zoom out (÷1.2, min 5%) |
| `Ctrl+0` | Actual size (100%, pan reset) |
| `Ctrl+wheel` | Zoom toward cursor |
| Fit (button / View menu) | Fit whole canvas in view |

## Canvas / pan

| Input | Action |
|---|---|
| Left-drag | Paint (brush/pencil/eraser), if active layer is visible |
| Middle-drag | Pan |
| `Space` + left-drag | Pan (pan wins over painting while `Space` is held) |
| Hand-tool drag | Pan |
| Left-click with Fill / Picker | Fill / pick at cursor |

## Dialogs

| Keys | Action |
|---|---|
| `Esc` | Close dialog (listed in the in-app shortcuts window; handled by egui window behavior — there is no explicit `Esc` handler in `handle_shortcuts`) |

## Gaps / mismatches vs the in-app shortcuts window

- The in-app window omits `Ctrl+Y` (works, handled in code).
- The in-app window lists `Esc` to close dialogs, but no explicit handler exists in code.
- Menus label redo as `Ctrl+Shift+Z`; `Ctrl+Y` is the equally valid alternative.
