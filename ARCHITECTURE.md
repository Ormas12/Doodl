# Doodl Architecture (v0.1.0)

Single binary crate `canvasforge` (`src/main.rs` wires modules and opens the window).

## Module layout

| Module | File | Owns |
|---|---|---|
| `common` | `src/common.rs` | `ForgeError`/`ForgeResult`, `validate_dimensions` (`MAX_DIMENSION = 16384`, `MAX_PIXELS = 256M`), `IRect`, sRGB hex helpers |
| `document` | `src/document.rs` | `Document`, `Layer`, `BlendMode` (9 modes), full-composite, `get_rect`/`put_rect`, layer ops |
| `brush` | `src/brush.rs` | `BrushTool`, `BrushConfig`, presets, `interpolate_points`, `smooth_point`, `apply_dab`, `build_dabs`, `flood_fill` |
| `history` | `src/history.rs` | `UndoStack` (`Pixels` rect-diffs + `Structure` snapshots, 50-entry / 512 MB bounds) |
| `perspective` | `src/perspective.rs` | Pure quad homography, quad validity, and coverage-masked warp (no UI) |
| `perspective` | `src/perspective.rs` | Pure quad homography, quad validity, and coverage-masked warp (no UI) |
| `filters` | `src/filters.rs` | Pure pixel filters (`FilterKind`, `apply`, `is_pointwise`) and gradient fills (`gradient`); adjustment layers reuse `apply` |
| `liquify` | `src/liquify.rs` | Pure liquify displacement field and warp (Push, Twirl CW/CCW, Bloat, Pucker) |
| `smudge` | `src/smudge.rs` | Pure smudge brush: blends each stamp toward a pickup buffer carried along the stroke |
| `magic_wand` | `src/magic_wand.rs` | Pure colour-similarity selection (`select` → `WandSelection`) |
| `text` | `src/text.rs` | Text rasterization (`rasterize`, fontdue) and `composite_over` onto the layer |
| `palette_io` | `src/palette_io.rs` | `.gpl` palette parse and write, hex helpers (not wired to the UI) |
| `keymap` | `src/keymap.rs` | Rebindable shortcuts: `Action` defaults, `Binding`, overrides saved in settings |
| `formats` | `src/formats.rs` | `.doodl` save/load (legacy `.cfp` read), PNG/JPEG export (including scaled and quality options), raster import |
| `input` | `src/input.rs` | `DeviceKind`, `PointerSample`, `egui_pressure()` (currently `None`) |
| `platform` | `src/platform.rs` | App dirs, autosave/recovery/recent paths, `atomic_replace`, `rfd` dialogs |
| `discord` | `src/discord.rs` | Discord Rich Presence: worker thread owns the IPC pipe; the UI only publishes changes |
| `app` | `src/app.rs` | `DoodlApp`: menus, panels, viewport, stroke loop, shortcuts, autosave tick |
| `main` | `src/main.rs` | `pressure_available()` (currently `false`), window setup, icon |

## Dependency direction

```text
app -> { document, brush, history, formats, input, platform, common, discord }
formats -> { document, common, platform }
history -> { document, common }
document -> common
brush -> (serde only; standalone — no document/common imports)
input -> (egui + serde only)
platform -> common
common -> { image (error conversion), serde, zip (error conversion) }
```

No cycles. `brush` is deliberately standalone so a future threaded/pipeline renderer can use
it without dragging in the document. `common`'s conversions from `image`/`zip` errors are the
only upward-looking convenience and introduce no module cycle.

## Key invariants (`Document::check_invariants`)

- `width`/`height` always pass `validate_dimensions`.
- Every layer's `pixels.len() == width * height * 4` (straight-alpha sRGB `RGBA8`, row-major).
- At least one layer always exists; `active` is always a valid index.
- Layer opacity in `0.0..=1.0`. Structural mutations go through `history.transact` (or
  explicit before/after snapshots) so undo can restore them; `mark_dirty` on every mutation.
- **Groups**: a group is a marker `Layer` (`is_group = true`, transparent, never painted).
  Its members are the contiguous layers directly beneath it whose `parent` is the marker's
  id. Only one nesting level. `normalize_groups` runs after every structural op and on load,
  clearing orphaned parents. Deleting a marker removes its members; ungroup keeps them.
  `move_layer(from, to)` takes the final index of the moved block's top layer.
- **Masks**: `Layer::mask` is an optional bounds-sized `Vec<u8>` in canvas coordinates
  (255 = visible), with `mask_enabled`. Effective Normal opacity is
  `(eff_opacity × mask + 127) / 255`. A mask on a group marker applies to the whole group
  buffer. Pixel strokes write only `pixels`. Paint-on-mask (`App::mask_edit`) routes a
  stroke through `ActiveStroke::mask_px`: an RGBA scratch with R=G=B=mask value and A=255,
  stamped by `stamp_stroke` and copied back to `mask` on each motion. It commits as
  `Cmd::Mask` via `UndoStack::push_mask`; `Document::mask_rect` and `put_mask_rect` read
  and write the plane for undo and redo. The layer row's mask thumbnail (`App::mask_thumbs`,
  rebuilt when `gen` changes) toggles `mask_edit`; clicking the pixel thumbnail or name clears it.
- **Clipping**: `Layer::clip_to_below` makes `blend_rect` multiply the layer's mask factor
  by the base layer's pixel alpha (`Src::clip`). `clip_base` picks the valid base: the
  plain layer directly beneath with the same parent. With no valid base the layer is hidden
  (`layer_src` returns None), so the flag stays set until the base returns or it is turned off.


## Undo model (`history.rs`)

- `Cmd::Pixels { layer_id, rect, before, after }` — one entry per finished stroke. `rect` is
  the stroke's dab-bounds union, **canvas-clamped**; only those bytes are stored (typically KB).
  No-op strokes (`before == after`, empty rect) are dropped at push time.
- `Cmd::Structure { before, after }` — full `DocSnapshot` (all layers + active + dims) for
  layer add/remove/duplicate/move/merge/flatten, fills, clears, flips, visibility/rename/
  opacity/blend edits. Infrequent, so correctness wins over bytes. Scrub gestures (the
  context-menu opacity slider) snapshot once on press and push one entry on release —
  a per-tick push would clone the whole document dozens of times per drag.
- Bounds: default 50 undo entries, `MAX_BYTES = 512 MB` total (undo + redo); oldest-first
  eviction; any new push clears redo. Undo/redo of `Pixels` fails honestly if the layer
  was deleted since (`"layer no longer exists"`).
- Strokes clone the full layer at `begin_stroke` but only the clamped rect is extracted and
  pushed at `end_stroke` — simple at the cost of one transient full-layer copy per stroke.

## Compositing (`document.rs`)

- Straight-alpha sRGB, **bottom→top** over transparent black; per-pixel:
  `out_a = sa + da·(1−sa)`, color channels use the layer's `BlendMode::blend_channel`
  against the accumulator, then un-premultiply. `merge_down` reuses the same math onto the
  layer below. `sample_composite` replays the stack for a single pixel (eyedropper).
  Groups are composited into their own buffer (`draw_plan` / `layer_src`), then blended
  once with the marker's opacity, blend mode and mask. Masks are applied per layer in
  `blend_layer_full` / `blend_rect`.
- **Adjustment layers**: `Layer::adjust` is `Some(FilterKind)` for a layer with a transparent
  buffer and no painting. Its filter is applied to the composite beneath it in
  `composite_rect` / `blend_layer_full` via `apply_adjust_rect`, which lerps RGB by
  `opacity × mask` and leaves alpha alone. Only pointwise kinds (`filters::is_pointwise`) are
  allowed. Clip, merge and group runs cannot cross an adjustment layer (`normalize_groups`).
- Full-document `composite()` runs on every stroke end / structural edit and uploads the
  whole texture (`TextureOptions::NEAREST`) — correct and simple, but O(w·h·layers) per
  refresh with no tiling or partial upload yet.

## Brush pipeline (`app.rs` + `brush.rs`)

```text
pointer event -> screen_to_canvas -> smooth_point (stabilizer EMA)
  -> build_dabs (interpolate to spacing, pressure curves)
  -> apply_dab per dab (radial mask, src-over; eraser = dst-out alpha scale)
  -> accumulate IRect bounds -> end_stroke clamps bounds, diffs rect, pushes history
```

- Wintab is the live pressure path for Intuos pens. Raw Wintab pressure is
  normalised by the axis read with `WTInfo(WTI_DEVICES+device, DVC_NPRESSURE)` (re-read
  on each proximity event), defaulting to span 32767 until read. A sample above the span
  widens it (`normalise_raw`), so a stale axis cannot saturate light touch. WM_POINTER
  pressure uses the pen device's own axis max (`pen_pressure_max`, cached per device).
- Spacing = `size·spacing` clamped to 0.5–64 px; pressure is mapped by the response
  curve (`raw^sensitivity`, default 0.85; 1.0 is linear) then scaled
  between `min_size` (default 0.1) / `min_opacity` and 1.0 (both toggles off = 1.0).
  Pressure→opacity is off by default, and the pressure controls only appear when
  `AppSettings.show_pressure_controls` is on (Settings → Brushes). Hardness shapes a radial mask
  (hard disc + AA rim, cosine-soft, smoothstep middle); Pencil bypasses falloff (binary).
  Color dynamics (hue/sat/val jitter) perturb each dab's color in HSV,
  deterministically from the dab position. Tip rotation is the authored angle
  plus, only for tips whose file authored a rotation (non-zero `Angl` or saved
  `rotation`), the stroke direction `atan2(dy, dx)`. Those tips turn with the
  stroke automatically; tips without an authored angle stay fixed.
  Non-square tips keep their aspect ratio: the longest side spans the dab size.
  Each dab's footprint comes from `dab_extent`, the rotated tip's own bounds, which
  also drives the display dirty rect.
- Stroke ends ease (`ActiveStroke` in `app.rs`): `extend_stroke` scales each dab's size and opacity by
  `stroke_ease_factor(arc, ease_len)` (0.3 at the first dab, smoothstep to 1), where
  `ease_len = stroke_ease_len(size)`. `end_stroke` calls `stroke_tail_dabs` along
  `stroke_heading(trail)` (the raw trail direction; no tail when the pen has stopped) to
  shrink and fade the last dab to nothing. Both use `stamp_dabs`.
- Stroke opacity uses a per-stroke coverage buffer (`stamp_dab` with `cover`, one byte
  per canvas pixel). Overlapping dabs take the max alpha per pixel and only the increment
  is composited, so a stroke settles at the opacity slider value instead of compounding toward opaque.
- Fill is `flood_fill` (4-connected, per-channel RGBA tolerance from the Tolerance slider,
  0–100% mapped to 0–255, default 5%) recorded as one structure entry.

## Save safety (`formats.rs`, `platform.rs`)

- Dimensions validated **before** allocation; manifest capped at 4 MiB; per-entry
  512 MiB cap; PNG dims cross-checked against the manifest; layer count 1–256.
- Writes go to a same-filesystem temp file (`tempfile::NamedTempFile`) then
  `atomic_replace` (Windows: remove-then-rename since rename won't overwrite).
- A failed save never truncates the destination (covered by
  `does_not_truncate_on_failed_save` test). Imports cap source files at 256 MiB.

## UI state worth knowing (`app.rs`)

- **Color picker**: `picker_hsv: (f32, f32, f32)` is the authoritative state; the
  RGB foreground is derived from it. RGB alone cannot carry a hue at saturation 0
  or value 0, and round-tripping through it made the hue ring look dead on greys
  and black and snapped the square marker to the left corner at white. Wheel,
  square, triangle and Value drags write HSV and call `set_fg_rgb_keep_hsv`;
  every *other* colour path calls `sync_picker_from_fg`, which re-derives HSV.
- **Sidebar sizing**: each panel's content is wrapped in
  `clipped_panel_content`, which reserves the panel's own rect and draws the real
  content in a clipped child. Panels persist their rendered frame size, so without
  that reservation wide children silently pinned the sidebar open at their width.
  Interactions are clipped too (`interact_rect = clip_rect ∩ rect`), so an
  overflowing widget can never steal a canvas click.
- **Brush lists**: rows are addressed by index and a preset is cloned only when it
  is applied. Deep-cloning the list per frame (tips are tens of KB) was the cause
  of the multi-second-per-frame brush panel. The library dialog also virtualizes:
  only rows near the viewport are laid out, with fixed slot heights so skipped
  rows still advance the scroll content.
- **Layer dock**: the right sidebar splits by measurement (colour ScrollArea on
  top, `layers_panel` below) rather than a nested `Panel::bottom`, whose persisted
  size swallowed the whole sidebar. The action bar is allocated at a fixed height
  from the bottom, so Add / Duplicate / Delete stay on the panel edge.
- **Transforms** (`xform_op`, opened automatically by `auto_open_transform` after a
  rect selection): the selection's pixels are lifted on begin and kept as `src`, while
  `before_full` holds the layer as it was. The origin is cleared once, at begin. While
  the box is dragged the sprite is drawn as a textured mesh in the canvas overlay, so
  the document is not rewritten per frame. Document writes happen at commit (one history
  entry), except for bounds above `XFORM_GPU_MAX_SIDE` (8192 px), which fall back to
  writing per frame. `drive_transform` returns whether a press was grabbed by the box; a
  press elsewhere commits and reaches the active tool. Any operation that touches the
  document (undo, layer ops, flips, selection changes, doc replace, save, export, autosave)
  calls `commit_transform` first, or drops the session when the document is replaced.
  Known caveat: the live preview ignores blend modes and masks on layers above the
  active one; the committed result is correct.
- **Perspective** (`persp_op`, opened from Edit → Perspective; `src/perspective.rs` holds
  the pure math): same lift-and-clear model as transforms. `drive_perspective` moves
  corners or the whole quad, only when `quad_is_valid`. Without GPU the layer is
  rewritten by `perspective::warp` each drag frame, and with GPU a textured 24×24 mesh is
  previewed and the warp runs at commit. `commit_transform` calls `commit_perspective`
  first, so every existing commit path (undo, delete, save, layer ops) also applies it.
- **History panel** (`history_panel` in the right sidebar): reads `UndoStack::undo_labels`
  / `redo_labels` and calls `undo()` / `redo()` repeatedly to jump.
- **Mirror painting**: `brush::mirror_dabs` reflects each dab across the axes (vertical,
  horizontal, or both; `App::mirror_x`/`mirror_y`, None = canvas centre), applied in
  `extend_stroke`/`end_stroke`. The axes are display state and are not saved. `mirror_grip`
  and `drive_mirror_drag` let the user drag them by a grip near the canvas edge.
- **Gradient colours**: `gradient_stops` (position, RGBA) is edited in a popup opened by clicking
  the gradient preview bar in the options bar (`gradient_editor`): draggable stops on a track,
  opacity/colour/location of the selected stop, and a preset grid (`GRADIENT_PRESETS`).
  `filters::gradient_stops` renders any number of stops.
- **Menus**: the top-bar menus use `CloseOnClickOutside`, so clicking a toggle or slider inside
  does not close them; File and Help keep close-on-click.
- **Rulers and grid**: display-only, drawn by `paint_grid_and_rulers` on top of the
  canvas. Never written to pixels, exports, or the `.doodl` file.
- **Reference image**: a `ReferenceImage` held on `App`, shown in its own window and
  moved by `drive_reference_move` (Move mode). It is never part of `Document`.

- **Crop**: the drag offset is measured from a press-time snapshot (`crop_origin`)
  and applied as a total each frame. Applying per frame compounded the delta and
  ran the rectangle to its clamp.

## Threading

**All UI-thread for v0.1**: painting, compositing, texture upload, saves, and the 60 s
autosave tick run inline in the `eframe::App::ui` pass. No worker threads, no channels.
`request_repaint` is only forced while a stroke is active. Background save threads and
incremental compositing are deferred roadmap items.

## Tradeoffs made for velocity

- sRGB display-space blending instead of linear-light (documented, not hidden).
- Full re-composite + full texture upload per edit instead of tiled/partial updates
  (`TILE_SIZE = 256` exists in `common` for history-thinking/future use only).
- Full-layer clone per stroke + full `Document` clones for structure undo instead of
  persistent data structures — bounded by the 50-entry/512 MB cap.
- `u32`-index pixel loops and float-per-pixel compositing: clarity over SIMD.
- `chrono` is listed in `Cargo.toml` but currently unused — candidate for removal.
- JPEG quality fixed at 90; no export options dialog; no plugin API.
