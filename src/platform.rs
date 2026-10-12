//! Windows platform integration: paths, dialogs, DPI helpers.

use std::path::PathBuf;

use crate::common::ForgeResult;

pub fn app_dirs() -> Option<directories::ProjectDirs> {
    directories::ProjectDirs::from("com", "CanvasForge", "CanvasForge")
}

pub fn autosave_dir() -> PathBuf {
    if let Some(d) = app_dirs() {
        d.data_dir().join("autosave")
    } else {
        std::env::temp_dir().join("canvasforge-autosave")
    }
}

pub fn recovery_file() -> PathBuf {
    autosave_dir().join("recovery.cfp")
}

pub fn recent_file() -> PathBuf {
    if let Some(d) = app_dirs() {
        d.config_dir().join("recent.json")
    } else {
        std::env::temp_dir().join("canvasforge-recent.json")
    }
}

pub fn ensure_dirs() {
    let _ = std::fs::create_dir_all(autosave_dir());
    if let Some(d) = app_dirs() {
        let _ = std::fs::create_dir_all(d.config_dir());
        let _ = std::fs::create_dir_all(d.data_dir());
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
        .set_title("Open image or CanvasForge project")
        .add_filter("All supported", &["cfp", "png", "jpg", "jpeg", "webp"])
        .add_filter("CanvasForge", &["cfp"])
        .add_filter("PNG", &["png"])
        .add_filter("JPEG", &["jpg", "jpeg"])
        .pick_file()
}

pub fn pick_save_project() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Save CanvasForge project")
        .add_filter("CanvasForge", &["cfp"])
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

pub fn app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
