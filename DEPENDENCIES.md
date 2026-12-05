# Dependencies

Constraints are from `Cargo.toml`; locked versions from `Cargo.lock` at time of writing.
Licenses are per crates.io metadata to the best of knowledge — re-verify with
`cargo license` / `cargo deny` before release. Items marked *(verify)* are uncertain.

| Crate | Constraint | Locked | Purpose in Doodl | License | Windows notes / why chosen |
|---|---|---|---|---|---|
| `eframe` | `0.36`, `default-features = false`, `features = ["default_fonts", "glow"]` | 0.36.2 | Native window + app loop (`run_native`, `NativeOptions`) | MIT OR Apache-2.0 | `glow` (OpenGL) backend avoids a WebGPU/`wgpu` dependency chain; lighter, MSVC-friendly. `default_fonts` keeps text working with no asset bundling. |
| `egui` | `0.36` | 0.36.2 | Immediate-mode UI: menus, panels, sliders, dialogs, canvas viewport | MIT OR Apache-2.0 | Pure Rust, no system UI deps; matches `eframe` version 1:1 (must stay in lockstep). |
| `image` | `0.25`, features `png`, `jpeg`, `webp` (+ defaults) | 0.25.10 | PNG layer encode/decode in `.doodl`, PNG/JPEG export, raster + tip import | MIT | MSVC-clean pure-Rust decoders. `webp` enabled deliberately so the Open dialog list is honest. Chosen over `libpng`/`libjpeg` bindings for zero native deps. |
| `serde` | `1.0`, `derive` | 1.0.229 | `Serialize`/`Deserialize` for manifest types, brush presets, `IRect` | MIT OR Apache-2.0 | Standard; derive keeps manifest/layer-meta code small. |
| `serde_json` | `1.0` | 1.0.154 | `manifest.json` in `.doodl`, `recent.json` persistence | MIT OR Apache-2.0 | Human-readable manifest aids debugging/corrupt-file diagnosis. |
| `zip` | `0.6`, default features | 0.6.6 | `.doodl` container (deflated `manifest.json` + `layer_<i>.png`) | MIT | Pure Rust, MSVC-clean. 0.6 (not 2.x) chosen for the `FileOptions`-era API the code targets; `Deflated` balances size/CPU for layer PNGs (already compressed, so zip mostly frames them). |
| `rfd` | `0.15` | 0.15.4 | Native open/save dialogs (project, PNG, JPEG, images) | MIT OR Apache-2.0 | Uses real Windows common dialogs; no custom file picker to maintain. |
| `discord-rich-presence` | `1.1` | 1.1.0 | Discord Rich Presence (`src/discord.rs`): shows the open file name, tool and brush | MIT | Talks to the local Discord client over its IPC named pipe. Blocking I/O runs on one worker thread so the UI never waits. Pulls in `serde_repr` and `uuid` 0.8 (both MIT OR Apache-2.0). Toggle: Settings → Discord. |
| `egui_extras` | `0.36`, `default-features = false`, `features = ["image", "svg"]` | 0.36.2 | `install_image_loaders`: resvg-based `.svg` toolbar icons + image loaders | MIT OR Apache-2.0 | Pure-Rust SVG rasterization (no system deps); icons stay crisp at any DPI. |
| `fontdue` | `0.9` | 0.9.5 | Rasterizes Text-tool glyphs from the bundled UI font (`src/text.rs`) | MIT OR Apache-2.0 OR Zlib | Pure Rust, no system font APIs. Placed text becomes pixels on the layer, so `.doodl` files keep no live text. Font licence is covered by the Ubuntu entry below. |
| `quick-xml` | `0.42` | 0.42.0 | Lenient `.kpp` preset parsing (attribute scan, no schema assumption) | MIT | Zero-unsafe XML; only used on explicit brush import, never on canvas files. |
| `brushkit` | `0.7` | 0.7.3 | `.abr` (v1/2/6/7/9/10) tip-bitmap + descriptor reader and `.brush`/`.brushset` `Shape.png` tip preview (`brushkit-abr` + `brushkit-preview`) | MIT (© 2026 Paweł Woźniak; upstream `pmwoz/brushkit`). Crate ships no licence file; text is in `THIRD_PARTY_LICENSES.md`. Its default `text` feature also embeds Inter (OFL-1.1). | Pure Rust, no unsafe; used only on explicit brush import. ABR descriptor dynamics map to our engine; `.brush` bplist paint settings are honestly reported as not transferred. |
| `rusqlite` | `0.40`, `bundled` | 0.40.2 | Read-only access to `.sut` sub-tool files (SQLite databases): brush name, tar-embedded tip PNGs, Variant-table parameter columns | MIT (SQLite: Public Domain) | `bundled` builds the SQLite amalgamation with the toolchain's C compiler (MSVC `cc`); read-only flags, file header validated before any query. |
| `tar` | `0.4` | 0.4.44 | Pure-Rust tar archive reading for `MaterialFile.FileData` blobs inside `.sut` files | MIT OR Apache-2.0 | No native deps; handles the standard uncompressed-tar container CSP wraps tip PNGs in. |
| `byteorder` / `flate2` (via brushkit) | `1` / `1` | — | ABR 16-bit tip decoding and RLE/zip decompression inside `brushkit-abr` | MIT OR Apache-2.0 | Transitive through `brushkit`; listed for completeness. |
| `log` | `0.4` | 0.4.34 | `log::warn!` on autosave failure | MIT OR Apache-2.0 | Facade; no backend without `env_logger`. |
| `env_logger` | `0.11` | 0.11.11 | Backend initialized once in `main` (`RUST_LOG=` configurable) | MIT OR Apache-2.0 | Zero-config logging for a v0.1; reconsider (`tracing`) only if diagnostics grow. |
| `uuid` | `1.0`, features `v4`, `serde` | 1.28.0 | Stable layer IDs (history diffs key on them; serialized in manifest) | Apache-2.0 AND MIT | `v4` randomness needs no coordination; `serde` feature stores IDs as strings in JSON. |
| `tempfile` | `3.0` (+ dev-deps) | 3.27.0 | Same-dir temp files for atomic saves/exports; `tempdir` in tests | MIT OR Apache-2.0 | Same-filesystem temp file is what makes `atomic_replace` actually atomic. |

## Bundled assets (`assets/icons/`)

| Asset | Source | Notes |
|---|---|---|
| `logo.jpg` | Supplied by the project owner | App/window icon, centre-cropped to 256×256 and embedded at compile time (`load_icon`). |
| `brush.svg`, `pencil.svg`, `eraser.svg`, `rect.svg`, `ellipse.svg`, `fill.svg`, `picker.svg`, `hand.svg`, `move.svg`, `select.svg`, `copy.svg`, `eye.svg`, `eye-off.svg`, `plus.svg`, `trash-2.svg`, `zoom-in.svg`, `zoom-out.svg`, `x.svg` | Lucide (ISC; Feather-derived glyphs MIT), 24 px stroke set | Imported verbatim except: `stroke="currentColor"` → `stroke="#ffffff"` (egui tints the rasterised texture, so a `currentColor` stroke would come out black) and the `class` / `aria-hidden` attributes removed. `move` is the four-way arrow (a pointer cursor reads as "select"); `copy` is the duplicate-layer button. |
| `crop.svg`, `line.svg` | Written for Doodl in the same 24 px / `stroke-width="2"` style | The set has no crop or line glyph; `crop` follows Lucide's geometry and `line` is a rotated `minus`. |

`assets/icons/*.svg` must stay on the 24 px grid with white strokes — `tool_icons_are_well_formed_svg` asserts both.

## Transitive (via `eframe`)

| Crate | Locked | Role | License |
|---|---|---|---|
| `glow` | 0.17.0 | OpenGL bindings used by the `eframe` glow backend | MIT *(verify)* — re-check via `cargo license` |
| `winit` | 0.30.13 | Window creation, event loop, mouse/pointer input on Windows | Apache-2.0 |
| `egui_glow` | (see lockfile) | Bridges egui paint output to the GL context | MIT OR Apache-2.0 *(verify)* |

## Windows-only (via `target.'cfg(windows)'.dependencies`)

| Crate | Constraint | Role | License |
|---|---|---|---|
| `windows-sys` | `0.61`, `Win32_Foundation` + `Win32_UI_WindowsAndMessaging` + `Win32_UI_Input_Pointer` | `platform_win.rs`: `GWLP_WNDPROC` subclass hook, `GetPointerType`/`GetPointerPenInfo` (pressure 0..1024, tilt, eraser flag) | MIT OR Apache-2.0 |
| `raw-window-handle` | `0.6` | Extract the Win32 `HWND` from eframe's winit window for hook install | MIT OR Apache-2.0 |

Pen input bypasses `winit` 0.30 (which surfaces no pressure): the hook sniffs
`WM_POINTERDOWN/UPDATE/UP` for pen packets only and forwards everything else to
winit untouched. `input::egui_pressure` still reports `None` (egui proper has no
pressure channel); the live path is `platform_win::pen_sample`, polled per frame
with 500 ms freshness. If the hook fails to install, pressure reads 1.0 and the
status bar says so.

## Bundled fonts and pressure API

Full texts and per-crate copyright lines are in [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md), generated from the runtime tree (`cargo tree --locked --target x86_64-pc-windows-msvc -e normal,build`).

| Component | Licence | Where it ships | Notes |
|---|---|---|---|
| Inter (via `brushkit-preview`) | OFL-1.1 | Embedded in `doodl.exe` | Font may not be sold on its own. Licence text included. |
| epaint default fonts: Ubuntu | Ubuntu Font Licence 1.0 | Embedded in `doodl.exe` | Licence text included. |
| epaint default fonts: Hack, emoji-icon-font | MIT | Embedded in `doodl.exe` | Licence text included. |
| Bitstream Vera (egui default glyphs) | Bitstream Vera licence | Embedded in `doodl.exe` | Licence text included. |
| `self_cell` | Apache-2.0 | Binary | Doodl elects Apache-2.0. |
| Wintab constants and structs (`platform_win.rs`) | Wacom `WINTAB.H` notice (free use and distribution; portions LCS/Telegraphics) | Our own transcription; `wintab32.dll` is loaded at runtime from the user's driver | Not linked against any SDK. See `THIRD_PARTY_LICENSES.md`. |

The portable zip must contain `THIRD_PARTY_LICENSES.md` (the packaging recipe in `README.md` copies it).

## Feature-flag notes

- `eframe` `default-features = false` + `glow` keeps the dependency tree small (no `wgpu`,
  no WebGL baggage a Windows-only raster app doesn't need).
- `image` `default-features = true` pulls in more decoders than the two explicitly listed;
  if binary size matters, flip to `default-features = false` + exactly `png`/`jpeg`
  (and drop `.webp` from the Open dialog unless `webp` is added back deliberately).
