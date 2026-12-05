# Doodl

Doodl is a focused raster painting studio for **Windows 10/11**, written in Rust.
Single binary crate (`canvasforge`), immediate-mode UI via `eframe`/`egui` 0.36 with the
`glow` (OpenGL) backend. Working space is straight-alpha sRGB `RGBA8` per layer.

## Features in v0.1.0

**Painting**

- Tools (SVG icon bar + shortcuts): Brush (`B`), Pencil (`P`), Eraser (`E`),
  Line (`L`), Rectangle (`U`), Ellipse (`O`), Fill (`G`, 4-connected flood fill with a
  Tolerance slider in the tool options, default 5%), Eyedropper/Picker (`I`, samples the
  composite on press and switches back to Brush; clicks on menus never reach the canvas),
  Select (`M`: rectangle, ellipse, lasso, polygon, smooth-curve modes),
  Move (`V`), Crop (`C`), Hand (`H`).
- Shapes paint with the current brush size/color; optional solid fill; `Shift`
  constrains rectangles to squares and ellipses to circles. Live preview + undoable commit.
- Selection: marching-ants for every shape; Select All (`Ctrl+A`), Delete,
  copy/cut/paste (`Ctrl+C/X/V`, paste lands on a new layer with Move active),
  move masked selections or whole layers with `V`. Polygon/smooth close with
  `Enter` or by clicking near the start point. All edits are single undo steps.
- Crop (`C`): drag a rect on canvas, drag its edge/corner handles to resize, drag inside
  to move, or type X/Y/W/H in the top bar. `Enter` applies, `Esc` cancels. Undoable,
  clamped to the canvas.
- Transform: the box appears automatically when a rectangle selection exists (no key
  needed). It scales and rotates the selected pixels. Drag a corner to scale (Shift
  keeps the aspect ratio), drag an edge to stretch one axis, drag inside to move, drag
  the top knob to rotate (Shift snaps to 15°). Pressing outside the box applies the
  transform and starts a new selection. `Enter` applies as one undo step. `Esc` resets
  an in-progress transform, and a second `Esc` clears the selection. Delete removes the
  transformed pixels. Switching tool or layer, or pressing Ctrl+Z, applies the open
  transform first.
- Perspective (Edit → Perspective): the selection is warped to a free quad. Drag a corner
  to move it, drag inside the quad to move the whole shape. `Enter` applies as one undo
  step, `Esc` cancels. The result keeps a selection matching the warped shape.
- Fifteen presets: Soft/Hard Brush, Pencil, Pixel Pen, Ink Pen, Marker, Watercolor,
  Airbrush, Spray, Chalk, Dry Brush, Grain, Rough Ink, Eraser, Soft Eraser — each
  sets size + behavior, with active-preset highlight, quick size buttons (2–128 px),
  and a live pressure-taper stroke preview.
  Per-dab Texture (jitter) slider randomizes position/size/opacity for grain.
- Brush tips: import any PNG as an alpha stamp (left panel → Tips → Import PNG).
  Transparency is used when present, otherwise dark-on-light art is inverted.
  The imported tip becomes the active stamp; "No tip" returns to the procedural dab.
  Tips that come with a bundle or pack are removed inside their pack; free PNG tip sets from the web work.
- Brush bundles: save/load shareable `.dbrush` files (full settings + the real
  brush tip, so export -> import restores the brush exactly). Legacy `.cfbrush` bundles still import. Import
  Import `.kpp` presets with a printed mapping report (size/opacity/spacing/hardness
  + referenced tip; dynamics the engine can't express are counted, never silently mis-mapped).
- `.abr` packs (v1/2/6/7/9/10) and `.brush`/`.brushset` files
  import directly (pure-Rust `brushkit` reader): sampled tip bitmaps become
  brush tips. Procedural ABR presets (no bitmap, e.g. soft round or ellipse
  brushes) are synthesized as a soft disc or ellipse from their diameter,
  hardness, roundness and angle, capped at 500 px. ABR descriptor dynamics (diameter, spacing, size/opacity
  pressure gates, scatter/noise, wet edges, color dynamics hue/saturation/
  brightness variation) map onto our engine — anything without an engine
  equivalent (dual brush, airbrush flow; `.brush` bplist settings) is reported as not
  transferred, never silently mis-mapped.
  Up to 32 brushes per file; extras join the preset list automatically.
- `.sut` sub-tools import too: `.sut` is a SQLite database
  (`rusqlite`, bundled) — the brush name comes from the Node table, the tip
  from the MaterialFile table's tar-embedded PNG, and size/spacing/opacity
  are discovered leniently from the Variant table (column sets differ between
  versions). Effector blobs with the pressure flag map to the
  pressure toggles; dynamics the engine lacks (dual brush, texture, mixer) are
  reported as not transferred. Legacy `.tos` tool sets have no open reader —
  rejected with a PNG workaround.
- Brush controls: size (0.5–500 px, `[` / `]` steps of 4), opacity, hardness, spacing,
  pressure→size and pressure→opacity toggles driven by the live Wintab pen path
  (pressure 0..1 normalised by the tablet's own axis, read from the driver and
  widened if a sample exceeds it; tilt readout, inverted-eraser end);
  mouse strokes and shapes keep the configured size.
  Pressure controls are hidden by default. Turn on **Settings → Brushes → Show pressure
  controls** to reveal them. Defaults: pressure→size on, pressure→opacity off, **Min size**
  10% (the smallest size at zero pressure), **Min opacity** 0%, and **Response** 0.85.
  The configured size is reached at 75% pressure, and a full press grows the brush to
  1.6× it.
  Response bends the pressure curve: below 1.0 boosts light contact, above 1.0 makes the
  light end finer, and 1.0 is raw 1:1 pressure.
  Strokes also ease in and out: over the first few px of a stroke the dabs grow and
  fade in from 30%, and at lift a short tail (about 0.6× the brush size, following the
  hand's direction) shrinks and fades to nothing, so tapered ends blend into the stroke
  rather than being cut off. A stationary stroke gets no tail.
- Per-dab **Hue / Sat / Val jitter** sliders add color variation to every dab
  (the engine side of ABR colour dynamics; ABR imports map onto them).
- Brush library (start screen or left panel → Library…): every built-in and imported
  brush in one scrolling list with a large stroke preview, a one-line summary of its
  dynamics, and Use / Remove. Install packs straight from that window.
- FG/BG colors with swap (`X`): FG/BG chips bottom-left plus a full editor with
  Square / Triangle picker models, R/G/B/A sliders, and HEX at the bottom. The hue wheel is always
  shown as a ring around the picker — it has no mode of its own to hide — and the
  editor keeps its own hue/saturation/value state, so the ring and square stay
  live even at pure white or black.
- Stabilizer section (left sidebar): Off/Low/Med/High + slider. Windowed-trail
  averaging — uniform at any brush size; higher values trade slight delay for smoothness.
- Status bar with canvas coordinates, pressure readout, layer position,
  selection readout, undo depth, and a performance overlay (frame/composite/
  upload ms + debug/release tag; toggle in View menu).

**Layers**

- Layer rows: checked thumbnail, bold name, italic kind (or the blend +
  opacity once they differ from Normal/100%), visibility eye on the right, and a
  full-row selection highlight.
- Layers get their own dock at the bottom of the right sidebar: the rows fill it
  and the 30 px Add / Duplicate / Delete buttons sit on its bottom edge. Blend and
  Opacity sliders plus Merge down, Raise, Lower, Rename and Delete live in the
  right-click menu; drag rows to reorder. All undoable.
- The right sidebar's color controls scroll above the dock, so a short window never
  pushes the layer buttons off-screen.
- Per-layer visibility, opacity, rename, and 9 blend modes: Normal, Multiply, Screen,
  Overlay, Darken, Lighten, Difference, Add, Subtract.
- Clear layer, fill layer with FG, flip horizontal/vertical (whole document).
- Canvas limits enforced everywhere: 16384 px per side, 256 MP total.
- **Groups:** right-click a layer → New group. A group is a marker row; the layers
  directly beneath it that belong to it are indented. Use "Add to group" on a layer
  just below a marker, or "Remove from group" / "Ungroup". Deleting a group deletes its
  members. The group's opacity and mask apply to the whole group. Only one level of
  nesting; painting always targets the active layer, even inside a group.
- **Masks:** right-click → Mask → Add (reveal all) or Add from selection. A mask hides
  pixels where it is dark. You can toggle, invert, bake (Apply) or Remove it. A second
  greyscale thumbnail appears beside the layer thumbnail. Click it to paint on the mask
  with a brush, pencil or eraser selected: white reveals, black hides, and the eraser
  reveals. Click it again, or click the layer thumbnail or name, to go back to painting
  pixels. Delete, cut and paste shortcuts still act on pixels while mask painting is on.
- **Clipping masks:** right-click → Clip to layer below. The layer is drawn only where the
  layer directly beneath it (same group) has pixels, using that layer's alpha. The checkbox
  is greyed out when no plain layer is beneath. Without a valid base layer the clipped layer
  is hidden until the base is back or clipping is turned off.
- **Mirror painting:** View → Mirror painting → Vertical axis / Horizontal axis / Both axes
  (or Off). Drag the red grip at the top (vertical) or left (horizontal) canvas edge to move
  an axis, or set the Axis X / Axis Y fields, or "Centre axes". Strokes reflect across those
  lines. The axis is display-only and is not saved or undoable.
- **Rulers and grid:** View → Show rulers, Show grid, and Grid size (defaults to 32 px).
  Both are display-only and are never saved or exported.
- **Reference image:** File → Import reference image… opens a floating window with opacity,
  scale, Fit/Center and X/Y. It is display-only (never saved, exported, or composited).
  Tick "Move mode" to drag it on the canvas. "Lock position and size" stops moves and
  scaling. View → Reference image panel toggles it.

**History**

- Unlimited-feeling undo/redo (`Ctrl+Z`, `Ctrl+Shift+Z` / `Ctrl+Y`): strokes stored as
  clamped bounding-rect before/after diffs; structural ops (layers, fills, flips, …)
  stored as full snapshots. Bounded at 50 entries / 512 MB with oldest-first eviction.
  No-op strokes are not recorded.
- The **History** panel sits in the right sidebar under the colour picker. It lists every
  undoable step (oldest first) with the current step highlighted and undone steps dimmed.
  Click a row to jump to that point; Undo/Redo buttons sit below the list.

**View**

- Zoom 5%–1600% (`Ctrl++` / `Ctrl+-` / `Ctrl+0`, `Ctrl+wheel` zooms toward cursor),
  Fit to View, pan via middle-drag, `Space+drag`, or the Hand tool.

**Files**

- Start screen shows the bundled artwork (`assets/icons/image 1.png`), decoded once and
  cropped to a banner.
- New document dialog: 25 presets in four tabs (Screens, Social, Print, Art). Each tile is
  drawn to scale with its name and pixel size. Print sizes are at 300 dpi. Width and height
  fields stay editable, and a white or transparent background can be chosen.
- Open `.doodl` (and legacy `.cfp`), `.png`, `.jpg`/`.jpeg`, `.webp` (all decoded via the `image` crate build).
- Save / Save As native `.doodl`; Export PNG (alpha preserved) / JPEG (quality 90,
  flattened over white unless a background is set).
- Recent-files list (10), recovery snapshot, unsaved-changes prompt on exit.

## Tools, layers and export added after v0.1.0

- **Gradient (`D`)**: linear or radial gradient with any number of colour stops. Click the gradient preview in the options bar to open the editor: drag stops along the bar, click the track to add one, set each stop's opacity, colour and location, delete stops, reverse, or pick a preset. Clipped to any selection.
- **Magic wand (`W`)**: selects by colour similarity on the active layer.
- **Smudge (`F`) and Liquify (`Q`)**: pixel-stroke tools. Liquify modes are Push, Twirl CW/CCW,
  Bloat and Pucker.
- **Text (`T`)**: places a text block, rasterized onto its own new layer ("Text: …") as one undo
  step. Once committed it is plain pixels, not editable text.
- **Filters** (Edit → Filters): blur, sharpen, noise, hue/saturation, brightness/contrast, levels,
  invert and desaturate, as presets.
- **Adjustment layers** (Layer menu → Add adjustment layer): non-destructive. The filter applies to
  everything beneath it, and opacity and mask work on it. Edit adjustment reopens its settings.
  Only colour adjustments (brightness/contrast, hue/saturation, levels, invert, desaturate) can be
  adjustment layers. Blur, sharpen and noise stay one-off filters.
- **Alpha lock**: per-layer lock in the Layer menu. Painting and filters then change only existing
  pixels.
- **Export dialog**: PNG at a chosen scale, or JPEG with a quality slider. Saves and exports run
  on a background thread, so the UI stays responsive.
- **History panel**: shows the step count and memory use. Right-click a step to name a checkpoint.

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
$pkg = "Doodl-0.1.0-windows-x64"
New-Item -ItemType Directory $pkg | Out-Null
Copy-Item target\release\doodl.exe "$pkg\"
Copy-Item README.md, ARCHITECTURE.md, DEPENDENCIES.md, THIRD_PARTY_LICENSES.md, LICENSE-MIT, LICENSE-APACHE "$pkg\"
Copy-Item docs "$pkg\docs" -Recurse
Compress-Archive -Path $pkg -DestinationPath "$pkg.zip" -Force
```

Unzip anywhere and run `doodl.exe`. Per-user data (autosave, recovery,
recent files) lives under `%APPDATA%\CanvasForge\CanvasForge\` (`data\` and `config\`);
nothing is written to Program Files or HKLM. A signed installer (MSI/MSIX) is
deferred to a later iteration (see `docs/ROADMAP.md`). The licence texts are compiled into
`doodl.exe` and shown under **Help → About Doodl → View licences**.

## Keyboard shortcuts (summary)

| Keys | Action |
|---|---|
| `B` / `P` / `E` | Brush / Pencil / Eraser |
| `L` / `U` / `O` | Line / Rectangle / Ellipse (Shift constrains) |
| `M` / `V` / `C` | Select / Move / Crop |
| `Enter` | Close polygon / smooth selection / apply transform or crop |
| `Del` / `Ctrl+C/X/V` | Delete / copy / cut / paste selection |
| `G` / `I` / `H` | Fill / Picker / Hand |
| `D` / `W` / `F` / `Q` / `T` | Gradient / Magic wand / Smudge / Liquify / Text |
| `[` / `]` | Brush size down / up |
| `X` | Swap FG / BG |
| `Ctrl+Z` / `Ctrl+Shift+Z` (or `Ctrl+Y`) | Undo / redo |
| `Ctrl+N` / `Ctrl+O` | New / open |
| `Ctrl+S` / `Ctrl+Shift+S` | Save / save as |
| `Ctrl++` / `Ctrl+-` / `Ctrl+0` | Zoom in / out / 100% |
| Middle-drag / `Space+drag` / Hand-drag | Pan |
| Wheel | Zoom toward cursor |

Full reference: `docs/SHORTCUTS.md` (matches `src/app.rs` `handle_shortcuts` + menus).
Every action above can be rebound in **Help → Keyboard shortcuts**. Shortcut matching is exact on
modifiers, so `Shift+B` no longer triggers Brush. Escape, Delete, Enter, Backspace and Tab stay fixed.

## File formats

- **`.doodl` (native, v1):** zip archive with `manifest.json`
  (`{version, app, width, height, layers[]}`) plus one RGBA PNG per layer
  (`layer_<i>.png`, bottom→top). Each layer also records `is_group`, `parent`,
  `has_mask` and `mask_enabled`; a mask is stored as `layer_<i>_mask.png` (8-bit).
  These fields default when missing, so older files still open. Max 256 layers.
  Files saved as `.cfp` by earlier builds use the same container and still open.
  Corrupt archives load as errors, never panics.
- **PNG export:** composited image, alpha preserved.
- **JPEG export:** composited image flattened over white (or `Document::background` if set);
  alpha is baked, not stored.
- **Import:** any raster the `image`-crate build decodes becomes a single-layer document
  named after the file stem; files over 256 MiB are rejected before decode.

All saves (native, PNG, JPEG, autosave) write to a same-directory temp file and are moved
into place atomically (`platform::atomic_replace`).

## Recovery / autosave

- When the document is dirty, a recovery snapshot is written every **60 s** to the
  platform autosave dir as `recovery.doodl`.
- Typical location (`%APPDATA%\CanvasForge\CanvasForge\data\autosave\`):
  `%APPDATA%\CanvasForge\CanvasForge\data\autosave\recovery.doodl`
  (falls back to `%TEMP%\canvasforge-autosave\` if `%APPDATA%` is unset).
- On next launch the status bar offers **File → Open Recovery Snapshot**.
- A successful manual save deletes the recovery file. Recent files (`recent.json`, max 10)
  live in the platform config dir.

## Discord Rich Presence

- **Settings → Discord → "Show what I'm editing in Discord"** (on by default).
- Shows `Editing <file name>` (or `Untitled`), the current tool, the brush name while the Brush
  tool is active, and time since the session started.
- Only the file's name is sent, never its folder. Turning the option off clears the status.
- The Discord desktop app must be running. Without it Doodl retries quietly in the background
  (every 5 s, backing off to 2 min).
- Application ID: `1565369653541478451`. The large image uses the asset key `doodl`; it only
  appears once a 1024×1024 image with that key is uploaded under Rich Presence → Art Assets in
  the Discord developer portal.

## Known limitations (v0.1.0)

- **No tilt support** — reserved in `PointerSample::tilt` (`None` always); the UI offers nothing.
- **sRGB only** — blending/compositing in display space; no linear-light pipeline, no color management.
- **Selection transform is scale + rotate only** (no skew; perspective is a separate Edit command). Ellipse and lasso
  selections work; their transform outline follows the real shape, while the handles stay on the
  bounding box.
- **No canvas rotation** (flips only) and no resize/crop of an existing document (size is set at New).
- **Pressure only when the backend reports it** — `egui_pressure()` currently returns `None`,
  so pressure reads 1.0 on mouse/unsupported tablets; the UI says so honestly.
- All work happens on the **UI thread** except save and export writes, which run on a background
  thread. Save As and saving a new file still show the file dialog on the UI thread. A save clones
  the document, so peak memory roughly doubles while it runs.
- Liquify allocates two `f32` buffers the size of the canvas per stroke (about 128 MB at 4000×4000).
- The Text tool has one font (the bundled UI font). Text is rasterized on commit; it cannot be
  edited after that.
- `.doodl` v1 only; unknown versions are rejected, not migrated.
