# Dependencies

Constraints are from `Cargo.toml`; locked versions from `Cargo.lock` at time of writing.
Licenses are per crates.io metadata to the best of knowledge — re-verify with
`cargo license` / `cargo deny` before release. Items marked *(verify)* are uncertain.

| Crate | Constraint | Locked | Purpose in CanvasForge | License | Windows notes / why chosen |
|---|---|---|---|---|---|
| `eframe` | `0.36`, `default-features = false`, `features = ["default_fonts", "glow"]` | 0.36.2 | Native window + app loop (`run_native`, `NativeOptions`) | MIT OR Apache-2.0 | `glow` (OpenGL) backend avoids a WebGPU/`wgpu` dependency chain; lighter, MSVC-friendly. `default_fonts` keeps text working with no asset bundling. |
| `egui` | `0.36` | 0.36.2 | Immediate-mode UI: menus, panels, sliders, dialogs, canvas viewport | MIT OR Apache-2.0 | Pure Rust, no system UI deps; matches `eframe` version 1:1 (must stay in lockstep). |
| `image` | `0.25`, features `png`, `jpeg`, `webp` (+ defaults) | 0.25.10 | PNG layer encode/decode in `.cfp`, PNG/JPEG export, raster + tip import | MIT | MSVC-clean pure-Rust decoders. `webp` enabled deliberately so the Open dialog list is honest. Chosen over `libpng`/`libjpeg` bindings for zero native deps. |
| `serde` | `1.0`, `derive` | 1.0.229 | `Serialize`/`Deserialize` for manifest types, brush presets, `IRect` | MIT OR Apache-2.0 | Standard; derive keeps manifest/layer-meta code small. |
| `serde_json` | `1.0` | 1.0.154 | `manifest.json` in `.cfp`, `recent.json` persistence | MIT OR Apache-2.0 | Human-readable manifest aids debugging/corrupt-file diagnosis. |
| `zip` | `0.6`, default features | 0.6.6 | `.cfp` container (deflated `manifest.json` + `layer_<i>.png`) | MIT | Pure Rust, MSVC-clean. 0.6 (not 2.x) chosen for the `FileOptions`-era API the code targets; `Deflated` balances size/CPU for layer PNGs (already compressed, so zip mostly frames them). |
| `rfd` | `0.15` | 0.15.4 | Native open/save dialogs (project, PNG, JPEG, images) | MIT OR Apache-2.0 | Uses real Windows common dialogs; no custom file picker to maintain. |
| `directories` | `6.0` | 6.0.0 | `ProjectDirs::from("com", "CanvasForge", "CanvasForge")` → autosave, recovery, recent, brush-tip paths | MIT OR Apache-2.0 | Correct per-user `%APPDATA%`/config/data dirs on Windows 10/11 with `%TEMP%` fallback coded in `platform.rs`. |
| `egui_extras` | `0.36`, `default-features = false`, `features = ["image", "svg"]` | 0.36.2 | `install_image_loaders`: resvg-based `.svg` toolbar icons + image loaders | MIT OR Apache-2.0 | Pure-Rust SVG rasterization (no system deps); icons stay crisp at any DPI. |
| `quick-xml` | `0.42` | 0.42.0 | Lenient Krita `.kpp` preset parsing (attribute scan, no schema assumption) | MIT | Zero-unsafe XML; only used on explicit brush import, never on canvas files. |
| `log` | `0.4` | 0.4.34 | `log::warn!` on autosave failure | MIT OR Apache-2.0 | Facade; no backend without `env_logger`. |
| `env_logger` | `0.11` | 0.11.11 | Backend initialized once in `main` (`RUST_LOG=` configurable) | MIT OR Apache-2.0 | Zero-config logging for a v0.1; reconsider (`tracing`) only if diagnostics grow. |
| `uuid` | `1.0`, features `v4`, `serde` | 1.28.0 | Stable layer IDs (history diffs key on them; serialized in manifest) | Apache-2.0 AND MIT | `v4` randomness needs no coordination; `serde` feature stores IDs as strings in JSON. |
| `tempfile` | `3.0` (+ dev-deps) | 3.27.0 | Same-dir temp files for atomic saves/exports; `tempdir` in tests | MIT OR Apache-2.0 | Same-filesystem temp file is what makes `atomic_replace` actually atomic. |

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

## Feature-flag notes

- `eframe` `default-features = false` + `glow` keeps the dependency tree small (no `wgpu`,
  no WebGL baggage a Windows-only raster app doesn't need).
- `image` `default-features = true` pulls in more decoders than the two explicitly listed;
  if binary size matters, flip to `default-features = false` + exactly `png`/`jpeg`
  (and drop `.webp` from the Open dialog unless `webp` is added back deliberately).
