# Keyboard Shortcuts

Source of truth: the `Action` defaults in `src/keymap.rs`, dispatched by `handle_shortcuts` in `src/app.rs`, plus the File / Edit / Layer / View
menus and the canvas handlers in `canvas_area`. Shortcuts are ignored while typing in a
text field (`egui_wants_keyboard_input` guard), except where noted. Users can rebind them (see Rebinding below).

## Tools

| Keys | Action | Notes |
|---|---|---|
| `B` | Brush | — |
| `P` | Pencil | — |
| `E` | Eraser | — |
| `L` | Line | Drag to preview, release to commit; uses brush size/color |
| `U` | Rectangle | Drag to preview; `Fill` checkbox for solid; `Shift` = square |
| `O` | Ellipse | Drag to preview; `Fill` checkbox for solid; `Shift` = circle |
| `G` | Fill | Click canvas to flood-fill active layer with FG (tolerance 12) |
| `I` | Eyedropper / Picker | Click canvas to pick composite color; auto-switches back to Brush |
| `M` | Select (mode in top bar: Rectangle / Ellipse / Lasso / Polygon / Smooth) |
| `V` | Move | Drag inside selection to move it, otherwise moves the whole active layer |
| `C` | Crop | Drag a rect, or type X/Y/W/H in the top bar, then Apply |
| `Enter` | Close polygon / smooth-curve selection |
| `H` | Hand | Drag to pan (same as middle-drag) |
| `D` | Gradient | Drag for a linear or radial gradient; click the gradient preview in the options bar to edit its colours |
| `W` | Magic wand | Click to select by colour similarity on the active layer |
| `F` | Smudge | Drag to smear pixels along the stroke (strength in the options bar) |
| `Q` | Liquify | Drag to warp pixels (Push, Twirl CW/CCW, Bloat, Pucker) |
| `T` | Text | Click to place a text block, type (Enter starts a new line), then Escape or click elsewhere to commit |

## Selection / clipboard

| Keys | Action |
|---|---|
| `Ctrl+A` | Select all (also Edit menu) |
| `Esc` | Cancel move/shape/select drag, then clear selection |
| `Delete` / `Backspace` | Delete selected pixels (undoable, selection kept) |
| `Ctrl+C` | Copy selection to internal clipboard |
| `Ctrl+X` | Cut selection (copy + delete, one undo step) |
| `Ctrl+V` | Paste clipboard as a new layer, selected, with Move active |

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
| `Ctrl+wheel` | Zoom toward cursor (plain wheel works too) |
| Fit (button / View menu) | Fit whole canvas in view |

## Canvas / pan

| Input | Action |
|---|---|
| Left-drag | Paint (brush/pencil/eraser), if active layer is visible |
| Left-drag with Line/Rect/Ellipse | Shape preview; release commits (Shift constrains) |
| Left-drag with Rect select | Define selection (tiny drag clears) |
| Left-drag with Move | Move selection (press inside it) or whole active layer |
| Middle-drag | Pan |
| `Space` + left-drag | Pan (pan wins over painting while `Space` is held) |
| Hand-tool drag | Pan |
| Left-click with Fill / Picker | Fill / pick at cursor |

## Dialogs

| Keys | Action |
|---|---|
| `Esc` | Cancel move/shape/select drag, clear selection (explicit handler in `handle_shortcuts`; window dialogs still close via their own buttons) |

## Rebinding

**Help → Keyboard shortcuts** lists every action with Change and Reset buttons, plus Reset all.
Only changed bindings are saved, in `%APPDATA%\CanvasForge\settings.json`. Binding a key that
another action uses unbinds that action. Matching is exact on modifiers, so `Shift+B` does not
trigger Brush. Escape, Delete, Enter, Backspace and Tab are fixed. Plain-key shortcuts are blocked
while typing. Ctrl shortcuts are blocked only while a text field has focus.
