# CanvasForge Architecture (v0.1.0)

Single binary crate `canvasforge` (`src/main.rs` wires modules and opens the window).

## Module layout

| Module | File | Owns |
|---|---|---|
| `common` | `src/common.rs` | `ForgeError`/`ForgeResult`, `validate_dimensions` (`MAX_DIMENSION = 16384`, `MAX_PIXELS = 256M`), `IRect`, sRGB hex helpers |
| `document` | `src/document.rs` | `Document`, `Layer`, `BlendMode` (9 modes), full-composite, `get_rect`/`put_rect`, layer ops |
| `brush` | `src/brush.rs` | `BrushTool`, `BrushConfig`, presets, `interpolate_points`, `smooth_point`, `apply_dab`, `build_dabs`, `flood_fill` |
| `history` | `src/history.rs` | `UndoStack` (`Pixels` rect-diffs + `Structure` snapshots, 50-entry / 512 MB bounds) |
| `formats` | `src/formats.rs` | `.cfp` save/load, PNG/JPEG export, raster import |
| `input` | `src/input.rs` | `DeviceKind`, `PointerSample`, `egui_pressure()` (currently `None`) |
| `platform` | `src/platform.rs` | App dirs, autosave/recovery/recent paths, `atomic_replace`, `rfd` dialogs |
| `app` | `src/app.rs` | `CanvasForgeApp`: menus, panels, viewport, stroke loop, shortcuts, autosave tick |
| `main` | `src/main.rs` | `pressure_available()` (currently `false`), window setup, icon |

## Dependency direction

```text
app -> { document, brush, history, formats, input, platform, common }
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

## Undo model (`history.rs`)

- `Cmd::Pixels { layer_id, rect, before, after }` — one entry per finished stroke. `rect` is
  the stroke's dab-bounds union, **canvas-clamped**; only those bytes are stored (typically KB).
  No-op strokes (`before == after`, empty rect) are dropped at push time.
- `Cmd::Structure { before, after }` — full `DocSnapshot` (all layers + active + dims) for
  layer add/remove/duplicate/move/merge/flatten, fills, clears, flips, visibility/rename/
  opacity/blend edits. Infrequent, so correctness wins over bytes.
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

- Spacing = `size·spacing` clamped to 0.75–64 px; pressure curves: size `0.15+0.85·p`,
  opacity `0.08+0.92·p` (1.0 when toggles off). Hardness shapes a radial mask
  (hard disc + AA rim, cosine-soft, smoothstep middle); Pencil bypasses falloff (binary).
- Fill is `flood_fill` (4-connected, tolerance 12 on RGBA) recorded as one structure entry.

## Save safety (`formats.rs`, `platform.rs`)

- Dimensions validated **before** allocation; manifest capped at 4 MiB; per-entry
  512 MiB cap; PNG dims cross-checked against the manifest; layer count 1–256.
- Writes go to a same-filesystem temp file (`tempfile::NamedTempFile`) then
  `atomic_replace` (Windows: remove-then-rename since rename won't overwrite).
- A failed save never truncates the destination (covered by
  `does_not_truncate_on_failed_save` test). Imports cap source files at 256 MiB.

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
