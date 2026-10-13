# Roadmap — next iteration

Ordered by user value vs. effort. Effort scale: **S** (< 1 day), **M** (days), **L** (weeks).
No benchmark numbers are claimed; measure before/after with the target canvas sizes in
`ARCHITECTURE.md` (HD → 4K, multi-layer).

## 1. Selections + transforms (M remaining)

Rect/ellipse/lasso/polygon/smooth-curve select, masked move/copy/cut/paste/delete,
and crop-to-rect shipped (marching ants, rect-diff undo). Still open: selection
scale/rotate.
- Depends on: transform gizmo in `canvas_area` reusing the mask pipeline.
- Effort: **M**.

## 2. Canvas resize UI (S)

Crop shipped (drag or typed X/Y/W/H + Apply, undoable). Remaining: scale-canvas
(resample) for the existing document.
- Depends on: `Document` resample op + `Structure` history entry (patterns already exist).
- Effort: **S**.

## 3. Canvas rotation (M)

Arbitrary view rotation (display-only first, e.g. `R`-drag), later destructive rotate/flip ops.
- Depends on: viewport transform in `canvas_area`; destructive path reuses resize machinery (#2).
- Effort: **M**.

## 4. Finer partial refresh (S–M, follow-up)

Dirty-rect composite + `set_partial` texture upload shipped. Remaining: below-cache
already skips untouched layers on full refreshes; move whole-layer drags and flood
fills still take the full path — acceptable, revisit with 4K measurements from the
in-app perf overlay.

## 5. Background save threads (M)

Move `.cfp`/PNG/JPEG writes (and the 60 s autosave) off the UI thread with a save queue and
busy indicator; keep temp-file + `atomic_replace` protocol unchanged.
- Depends on: snapshot-or-clone handoff to worker (layer bytes are already owned `Vec<u8>`).
- Effort: **M**.

## 6. Windows pen pressure / tilt (shipped, extend)

Bypassed `winit` with a `GWLP_WNDPROC` pointer hook (`platform_win.rs`): real
pressure (size + opacity curves), tilt readout, and inverted-eraser end. Remaining:
tilt-driven dynamics (size/opacity/rotation), per-monitor pen calibration notes.
- Effort: **S–M**.

## 7. Brush texture / grain (M → S remaining)

Per-dab jitter (position/size/opacity) and PNG alpha-tip stamps shipped, with tip
persistence. Remaining: tip rotation/scatter controls, spacing jitter, preset
sharing (export/import tip bundles).
- Effort: **S**.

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

- `cargo deny`/`cargo license` CI gate.
- JPEG quality option in the export path (currently fixed at 90).
- (Done) Removed unused `chrono` dependency; enabled `webp` decode in the `image`
  feature build so the Open dialog list is honest.
- (Done) Explicit `Esc` handling (cancels drags, clears selection).
