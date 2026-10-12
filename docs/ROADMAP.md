# Roadmap — next iteration

Ordered by user value vs. effort. Effort scale: **S** (< 1 day), **M** (days), **L** (weeks).
No benchmark numbers are claimed; measure before/after with the target canvas sizes in
`ARCHITECTURE.md` (HD → 4K, multi-layer).

## 1. Selections + transforms (L)

Rect/ellipse/lasso select with marching-ants overlay, then move/scale/rotate the selection.
- Depends on: new `selection.rs` mask type, `history` `Pixels`-diff reuse for the moved region.
- Effort: **L** — new interaction state machine in `app.rs`, new undo paths, compositing mask.

## 2. Canvas resize / crop UI (S–M)

Scale-canvas and crop-to-rectangle for the existing document (size is currently New-dialog-only).
- Depends on: `Document` resample/crop op + `Structure` history entry (patterns already exist).
- Effort: **S–M**.

## 3. Canvas rotation (M)

Arbitrary view rotation (display-only first, e.g. `R`-drag), later destructive rotate/flip ops.
- Depends on: viewport transform in `canvas_area`; destructive path reuses resize machinery (#2).
- Effort: **M**.

## 4. Tile-based incremental composite + partial texture upload (M–L)

Composite only dirty tiles (`TILE_SIZE = 256` already reserved in `common.rs`) and re-upload
sub-rects instead of full `composite()` + full texture `set` per edit.
- Depends on: dirty-tile tracking from stroke bounds (already accumulated), `egui` partial
  texture updates.
- Effort: **M–L**; biggest perf win for 4K multi-layer work.

## 5. Background save threads (M)

Move `.cfp`/PNG/JPEG writes (and the 60 s autosave) off the UI thread with a save queue and
busy indicator; keep temp-file + `atomic_replace` protocol unchanged.
- Depends on: snapshot-or-clone handoff to worker (layer bytes are already owned `Vec<u8>`).
- Effort: **M**.

## 6. Windows Pointer-API pressure / tilt (M)

Bypass `winit` for pen packets to get real pressure (feeds existing `pressure_size` /
`pressure_opacity` curves) and tilt (reserved `PointerSample::tilt`, currently always `None`).
Then flip `pressure_available()` to report honestly.
- Depends on: `input.rs` backend abstraction (already shaped for it), platform-specific code
  behind `#[cfg(windows)]`.
- Effort: **M**.

## 7. Brush texture / grain (M)

Grain/noise mask and spacing jitter per dab for natural-media feel.
- Depends on: `BrushConfig` extensions + `apply_dab` mask path (standalone `brush` module,
  no document coupling — easy to test).
- Effort: **M**.

## 8. Symmetry + stabilizer presets (S)

Mirror axes (horizontal/vertical/radial) by reflecting dabs; preset stabilizer strengths per
brush preset (the stabilizer slider itself already exists).
- Depends on: dab mirroring in `extend_stroke`; trivial history impact (same rect-diff path).
- Effort: **S**.

## 9. Layer groups (M–L)

Hierarchy in the Layers panel (collapse, group opacity/blend, group-level merge).
- Depends on: `Document` layer-tree model change — touches compositing, history snapshots,
  and `.cfp` manifest versioning (would become v2 with migration).
- Effort: **M–L**; do after #4 (compositing rework) to avoid double migration.

## 10. WebP export (S)

`image`-crate WebP encoder wired as Export WebP, mirroring the PNG/JPEG paths.
- Depends on: confirming WebP support in the `image` feature build (see DEPENDENCIES.md);
  `export_webp` + dialog + menu entry.
- Effort: **S**.

## 11. Plugin API (L, exploratory)

Stable scripting surface (e.g. brush/effect plugins) once document/history APIs settle.
- Depends on: everything above stabilizing; explicit non-goal until v0.2+.
- Effort: **L**.

## Also queued (small)

- Remove unused `chrono` dependency; `cargo deny`/`cargo license` CI gate.
- JPEG quality option in the export path (currently fixed at 90).
- Manual WebP import round-trip test to settle the dialog-vs-decoder question.
- Explicit `Esc`-to-close handling or removal of the row from the shortcuts window.
