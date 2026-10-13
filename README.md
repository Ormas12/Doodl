# CanvasForge

CanvasForge is a focused raster painting studio for **Windows 10/11**, written in Rust.
Single binary crate (`canvasforge`), immediate-mode UI via `eframe`/`egui` 0.36 with the
`glow` (OpenGL) backend. Working space is straight-alpha sRGB `RGBA8` per layer.

## Features in v0.1.0

**Painting**

- Tools (SVG icon bar + shortcuts): Brush (`B`), Pencil (`P`), Eraser (`E`),
  Line (`L`), Rectangle (`U`), Ellipse (`O`), Fill (`G`, 4-connected flood fill,
  tolerance 12), Eyedropper/Picker (`I`, samples the composite and switches back to Brush),
  Select (`M`: rectangle, ellipse, lasso, polygon, smooth-curve modes),
  Move (`V`), Crop (`C`), Hand (`H`).
- Shapes paint with the current brush size/color; optional solid fill; `Shift`
  constrains rectangles to squares and ellipses to circles. Live preview + undoable commit.
- Selection: marching-ants for every shape; Select All (`Ctrl+A`), Delete,
  copy/cut/paste (`Ctrl+C/X/V`, paste lands on a new layer with Move active),
  move masked selections or whole layers with `V`. Polygon/smooth close with
  `Enter` or by clicking near the start point. All edits are single undo steps.
- Crop (`C`): drag a rect on canvas or type X/Y/W/H in the top bar, then Apply.
  Undoable, clamped to the canvas.
- Fifteen presets: Soft/Hard Brush, Pencil, Pixel Pen, Ink Pen, Marker, Watercolor,
  Airbrush, Spray, Chalk, Dry Brush, Grain, Rough Ink, Eraser, Soft Eraser — each
  sets size + behavior, with active-preset highlight, quick size buttons (2–128 px),
  and a live pressure-taper stroke preview.
  Per-dab Texture (jitter) slider randomizes position/size/opacity for grain.
- Brush tips: import any PNG as an alpha stamp (left panel → Tips → Import PNG).
  Transparency is used when present, otherwise dark-on-light art is inverted.
  Tips persist across restarts; free PNG tip sets from the web work.
- Brush bundles: save/load shareable `.cfbrush` files (settings + tip), and import
  Krita `.kpp` presets with a printed mapping report (size/opacity/spacing/hardness
  + referenced tip; Krita-only dynamics are counted, never silently mis-mapped).
  Proprietary formats (`.abr`, `.brush`/`.brushset`, `.sut`, `.tos`) have no open
  spec — the app rejects them with per-format PNG workarounds instead of corrupt
  imports.
- Brush controls: size (0.5–500 px, `[` / `]` steps of 4), opacity, hardness, spacing,
  pressure→size and pressure→opacity toggles driven by the live Windows pen hook
  (pressure 0..1, tilt readout, inverted-eraser end); mouse reads 1.0.
- FG/BG colors with swap (`X`): quick swatches bottom-left plus a full editor with
  Wheel / Square / Triangle picker models, HEX, RGB, and alpha.
- Stabilizer section (left sidebar): Off/Low/Med/High + slider. Windowed-trail
  averaging — uniform at any brush size; higher values trade slight delay for smoothness.
- Status bar with canvas coordinates, pressure readout, layer position,
  selection readout, undo depth, and a performance overlay (frame/composite/
  upload ms + debug/release tag; toggle in View menu).

**Layers**

- Thumbnail rows (live previews), visibility eye, blend + opacity readout.
- Add / Delete buttons; Duplicate, Merge down, Raise, Lower, Rename, Delete in the
  right-click menu; drag rows to reorder. All undoable.
- Per-layer visibility, opacity, rename, and 9 blend modes: Normal, Multiply, Screen,
  Overlay, Darken, Lighten, Difference, Add, Subtract.
- Clear layer, fill layer with FG, flip horizontal/vertical (whole document).
- Canvas limits enforced everywhere: 16384 px per side, 256 MP total.

**History**

- Unlimited-feeling undo/redo (`Ctrl+Z`, `Ctrl+Shift+Z` / `Ctrl+Y`): strokes stored as
  clamped bounding-rect before/after diffs; structural ops (layers, fills, flips, …)
  stored as full snapshots. Bounded at 50 entries / 512 MB with oldest-first eviction.
  No-op strokes are not recorded.

**View**

- Zoom 5%–1600% (`Ctrl++` / `Ctrl+-` / `Ctrl+0`, `Ctrl+wheel` zooms toward cursor),
  Fit to View, pan via middle-drag, `Space+drag`, or the Hand tool.

**Files**

- New document dialog (HD / QHD / 4K / Square presets, white or transparent background).
- Open `.cfp`, `.png`, `.jpg`/`.jpeg`, `.webp` (all decoded via the `image` crate build).
- Save / Save As native `.cfp`; Export PNG (alpha preserved) / JPEG (quality 90,
  flattened over white unless a background is set).
- Recent-files list (10), recovery snapshot, unsaved-changes prompt on exit.

## Build / run / test (Windows 10/11)

Requirements: **Rust stable 1.85+** (`rust-version = "1.85"`) and the **MSVC toolchain** —
install [Visual Studio 2022 Build Tools](https://visualstudio.microsoft.com/downloads/)
with *Desktop development with C++* (or full VS2022), then `rustup default stable-x86_64-pc-windows-msvc`.

```powershell
cargo build            # debug build
cargo run --release    # run optimized build
cargo test             # unit tests (common, document, brush, history, formats)
```

Release profile: `opt-level = 3`, thin LTO, `codegen-units = 16`, stripped symbols.

## Packaging (portable, no installer, no admin rights)

```powershell
cargo build --release
$pkg = "CanvasForge-0.1.0-windows-x64-portable"
New-Item -ItemType Directory $pkg | Out-Null
Copy-Item target\release\canvasforge.exe "$pkg\"
Copy-Item README.md, ARCHITECTURE.md, DEPENDENCIES.md "$pkg\"
Copy-Item docs "$pkg\docs" -Recurse
Compress-Archive -Path $pkg -DestinationPath "$pkg.zip" -Force
```

Unzip anywhere and run `canvasforge.exe`. Per-user data (autosave, recovery,
recent files) lives under `%APPDATA%\CanvasForge\` via the `directories` crate;
nothing is written to Program Files or HKLM. A signed installer (MSI/MSIX) is
deferred to a later iteration (see `docs/ROADMAP.md`).

## Keyboard shortcuts (summary)

| Keys | Action |
|---|---|
| `B` / `P` / `E` | Brush / Pencil / Eraser |
| `L` / `U` / `O` | Line / Rectangle / Ellipse (Shift constrains) |
| `M` / `V` / `C` | Select / Move / Crop |
| `Enter` | Close polygon / smooth selection |
| `Del` / `Ctrl+C/X/V` | Delete / copy / cut / paste selection |
| `G` / `I` / `H` | Fill / Picker / Hand |
| `[` / `]` | Brush size down / up |
| `X` | Swap FG / BG |
| `Ctrl+Z` / `Ctrl+Shift+Z` (or `Ctrl+Y`) | Undo / redo |
| `Ctrl+N` / `Ctrl+O` | New / open |
| `Ctrl+S` / `Ctrl+Shift+S` | Save / save as |
| `Ctrl++` / `Ctrl+-` / `Ctrl+0` | Zoom in / out / 100% |
| Middle-drag / `Space+drag` / Hand-drag | Pan |
| Wheel | Zoom toward cursor |

Full reference: `docs/SHORTCUTS.md` (matches `src/app.rs` `handle_shortcuts` + menus).

## File formats

- **`.cfp` (native, v1):** zip archive with `manifest.json`
  (`{version, app, width, height, layers[]}`) plus one RGBA PNG per layer
  (`layer_<i>.png`, bottom→top). Max 256 layers. Corrupt archives load as errors, never panics.
- **PNG export:** composited image, alpha preserved.
- **JPEG export:** composited image flattened over white (or `Document::background` if set);
  alpha is baked, not stored.
- **Import:** any raster the `image`-crate build decodes becomes a single-layer document
  named after the file stem; files over 256 MiB are rejected before decode.

All saves (native, PNG, JPEG, autosave) write to a same-directory temp file and are moved
into place atomically (`platform::atomic_replace`).

## Recovery / autosave

- When the document is dirty, a recovery snapshot is written every **60 s** to the
  platform autosave dir as `recovery.cfp`.
- Typical location (from `directories::ProjectDirs::from("com", "CanvasForge", "CanvasForge")`):
  `%APPDATA%\CanvasForge\CanvasForge\autosave\recovery.cfp`
  (falls back to `%TEMP%\canvasforge-autosave\` if OS dirs are unavailable).
- On next launch the status bar offers **File → Open Recovery Snapshot**.
- A successful manual save deletes the recovery file. Recent files (`recent.json`, max 10)
  live in the platform config dir.

## Known limitations (v0.1.0)

- **No tilt support** — reserved in `PointerSample::tilt` (`None` always); the UI offers nothing.
- **sRGB only** — blending/compositing in display space; no linear-light pipeline, no color management.
- **No ellipse/lasso selections or selection scale/rotate yet** (rect select/move only).
- **No canvas rotation** (flips only) and no resize/crop of an existing document (size is set at New).
- **Pressure only when the backend reports it** — `egui_pressure()` currently returns `None`,
  so pressure reads 1.0 on mouse/unsupported tablets; the UI says so honestly.
- All work happens on the **UI thread** (saves block briefly; background workers deferred).
- JPEG export quality fixed at 90.
- `.cfp` v1 only; unknown versions are rejected, not migrated.
