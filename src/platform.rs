//! Windows platform integration: paths, dialogs, DPI helpers.

use std::path::PathBuf;

use crate::common::ForgeResult;

/// Per-user roaming root: `%APPDATA%\CanvasForge\CanvasForge`. The folder name
/// is deliberately still "CanvasForge": it already holds imported presets,
/// settings and recovery data. Renaming it with the product would look like a
/// fresh install and silently drop the user's brushes.
fn app_root() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("CanvasForge").join("CanvasForge"))
}

fn data_dir() -> Option<PathBuf> {
    app_root().map(|r| r.join("data"))
}

fn config_dir() -> Option<PathBuf> {
    app_root().map(|r| r.join("config"))
}

pub fn autosave_dir() -> PathBuf {
    if let Some(d) = data_dir() {
        d.join("autosave")
    } else {
        std::env::temp_dir().join("canvasforge-autosave")
    }
}

/// Directory where imported brush-tip source files are kept (original bytes,
// loaded on startup). Cap enforced by the caller.
pub fn tips_dir() -> PathBuf {
    if let Some(d) = data_dir() {
        d.join("brush_tips")
    } else {
        std::env::temp_dir().join("canvasforge-tips")
    }
}

/// Autosave snapshot. Falls back to a `recovery.cfp` left by an older build
/// so a crash snapshot from before the rename is still offered.
pub fn recovery_file() -> PathBuf {
    let current = autosave_dir().join("recovery.doodl");
    let legacy = autosave_dir().join("recovery.cfp");
    if !current.exists() && legacy.exists() {
        legacy
    } else {
        current
    }
}

pub fn recent_file() -> PathBuf {
    if let Some(d) = config_dir() {
        d.join("recent.json")
    } else {
        std::env::temp_dir().join("canvasforge-recent.json")
    }
}

/// Imported brush presets (with their source pack), persisted so
/// downloaded brushes survive restarts.
pub fn presets_file() -> PathBuf {
    if let Some(d) = config_dir() {
        d.join("presets.json")
    } else {
        std::env::temp_dir().join("canvasforge-presets.json")
    }
}

/// App settings (theme, checkerboard, renderer, preferred GPU).
pub fn settings_file() -> PathBuf {
    if let Some(d) = config_dir() {
        d.join("settings.json")
    } else {
        std::env::temp_dir().join("canvasforge-settings.json")
    }
}

pub fn ensure_dirs() {
    let _ = std::fs::create_dir_all(autosave_dir());
    if let Some(d) = config_dir() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Some(d) = data_dir() {
        let _ = std::fs::create_dir_all(d);
    }
}

/// Atomically replace `dest` with `tmp` (same-directory temp + rename).
pub fn atomic_replace(tmp: &std::path::Path, dest: &std::path::Path) -> ForgeResult<()> {
    #[cfg(windows)]
    {
        // Remove-then-rename is atomic enough for our purposes; Windows
        // `rename` fails if dest exists, so remove first only after tmp is
        // fully flushed and closed by the caller.
        if dest.exists() {
            std::fs::remove_file(dest)
                .map_err(|e| crate::common::ForgeError::Io(format!("cannot replace file: {e}")))?;
        }
        std::fs::rename(tmp, dest).map_err(|e| {
            crate::common::ForgeError::Io(format!("cannot move file into place: {e}"))
        })?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(tmp, dest).map_err(|e| {
            crate::common::ForgeError::Io(format!("cannot move file into place: {e}"))
        })?;
        Ok(())
    }
}

pub fn pick_open_image() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Open image or Doodl project")
        .add_filter("All supported", &["doodl", "cfp", "png", "jpg", "jpeg", "webp"])
        .add_filter("Doodl project", &["doodl", "cfp"])
        .add_filter("PNG", &["png"])
        .add_filter("JPEG", &["jpg", "jpeg"])
        .pick_file()
}

pub fn pick_save_project() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Save Doodl project")
        .add_filter("Doodl project", &["doodl"])
        .save_file()
}

pub fn pick_export_png() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Export PNG")
        .add_filter("PNG", &["png"])
        .save_file()
}

pub fn pick_export_jpeg() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Export JPEG")
        .add_filter("JPEG", &["jpg", "jpeg"])
        .save_file()
}

#[allow(dead_code)]
pub fn pick_open_palette() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Import palette")
        .add_filter("GIMP palette", &["gpl"])
        .pick_file()
}

#[allow(dead_code)]
pub fn pick_save_palette() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Export palette")
        .add_filter("GIMP palette", &["gpl"])
        .save_file()
}

/// Pick a PNG to import as a brush tip (alpha stamp). Any raster the
/// `image` crate decodes is accepted; the tip builder decides how to
/// derive the mask.
pub fn pick_brush_tip() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Import brush tip (PNG stamp)")
        .add_filter("Images", &["png", "jpg", "jpeg", "webp", "bmp", "tga"])
        .pick_file()
}

/// Pick a brush file: `.dbrush` bundle (legacy `.cfbrush` too), Krita `.kpp`,
/// Photoshop `.abr` pack, or Procreate `.brush`/`.brushset`.
/// Legacy Clip Studio `.sut`/`.tos` are proprietary binaries
/// with no open reader - see formats::unsupported_brush_error.
pub fn pick_brush_bundle() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Import brush (.dbrush / .kpp / .abr / .brush / .brushset / .sut)")
        .add_filter(
            "Supported brushes",
            &["dbrush", "cfbrush", "kpp", "abr", "brush", "brushset", "sut"],
        )
        .add_filter("Doodl brush", &["dbrush", "cfbrush"])
        .add_filter("Preset", &["kpp"])
        .add_filter("ABR brush pack", &["abr"])
        .add_filter("Brush set", &["brush", "brushset"])
        .add_filter("SUT sub-tool", &["sut"])
        .pick_file()
}

pub fn pick_save_brush_bundle() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Export brush as .dbrush bundle")
        .add_filter("Doodl brush", &["dbrush"])
        .save_file()
}

pub fn app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
