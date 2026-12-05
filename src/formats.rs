//! Native project format (.doodl; legacy .cfp still opens) + PNG/JPEG import/export.
//!
//! Native format (v1): a zip archive containing:
//! - `manifest.json`: { version: 1, width, height, layers: [{id,name,visible,opacity,blend}] }
//! - `layer_<i>.png`: one RGBA PNG per layer, bottom -> top.
//!
//! Safety rules:
//! - Dimensions validated before any allocation.
//! - PNG decode size cross-checked against manifest.
//! - Save goes to a same-directory temp file + atomic rename; the only
//!   valid copy is never truncated before the replacement is complete.
//! - Corrupt zips / manifests / PNGs return `ForgeError::Corrupt`, never panic.

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use image::GenericImageView;
use image::ImageEncoder;
use serde::{Deserialize, Serialize};

use crate::common::{validate_dimensions, ForgeError, ForgeResult};
use crate::document::{default_true, BlendMode, Document, Layer};
use crate::filters::FilterKind;

const NATIVE_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
struct ManifestLayer {
    id: uuid::Uuid,
    name: String,
    visible: bool,
    opacity: f32,
    blend: String,
    #[serde(default)]
    is_group: bool,
    #[serde(default)]
    parent: Option<uuid::Uuid>,
    #[serde(default)]
    has_mask: bool,
    #[serde(default = "default_true")]
    mask_enabled: bool,
    #[serde(default)]
    clip_to_below: bool,
    #[serde(default)]
    alpha_lock: bool,
    #[serde(default)]
    adjust: Option<FilterKind>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Manifest {
    version: u32,
    app: String,
    width: u32,
    height: u32,
    layers: Vec<ManifestLayer>,
}

fn manifest_of(doc: &Document) -> Manifest {
    Manifest {
        version: NATIVE_VERSION,
        app: format!("doodl {}", env!("CARGO_PKG_VERSION")),
        width: doc.width,
        height: doc.height,
        layers: doc
            .layers
            .iter()
            .map(|l| ManifestLayer {
                id: l.id,
                name: l.name.clone(),
                visible: l.visible,
                opacity: l.opacity,
                blend: l.blend.name().to_string(),
                is_group: l.is_group,
                parent: l.parent,
                has_mask: l.mask.is_some(),
                mask_enabled: l.mask_enabled,
                clip_to_below: l.clip_to_below,
                alpha_lock: l.alpha_lock,
                adjust: l.adjust,
            })
            .collect(),
    }
}

pub fn save_native(doc: &Document, path: &Path) -> ForgeResult<()> {
    doc.check_invariants()?;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(p) = parent {
        std::fs::create_dir_all(p)?;
    }
    // Same-directory temp file so rename is atomic on one filesystem.
    let tmp_path = if let Some(p) = parent {
        tempfile::NamedTempFile::new_in(p)
            .map_err(|e| ForgeError::Io(format!("cannot create temp file: {e}")))?
            .into_temp_path()
            .to_path_buf()
    } else {
        tempfile::NamedTempFile::new()
            .map_err(|e| ForgeError::Io(format!("cannot create temp file: {e}")))?
            .into_temp_path()
            .to_path_buf()
    };
    // Write archive to tmp; keep file closed before rename.
    {
        let f = File::create(&tmp_path)?;
        let mut zip = zip::ZipWriter::new(f);
        let opts =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let manifest = manifest_of(doc);
        let json = serde_json::to_string_pretty(&manifest)
            .map_err(|e| ForgeError::Corrupt(e.to_string()))?;
        zip.start_file("manifest.json", opts)?;
        zip.write_all(json.as_bytes())
            .map_err(|e| ForgeError::Io(e.to_string()))?;
        for (i, layer) in doc.layers.iter().enumerate() {
            let img: image::RgbaImage =
                image::RgbaImage::from_raw(doc.width, doc.height, layer.pixels.clone())
                    .ok_or_else(|| ForgeError::Corrupt("layer pixels invalid".into()))?;
            let mut png_bytes = Vec::new();
            {
                let enc = image::codecs::png::PngEncoder::new(&mut png_bytes);
                enc.write_image(&img, doc.width, doc.height, image::ExtendedColorType::Rgba8)
                    .map_err(|e| ForgeError::Image(e.to_string()))?;
            }
            zip.start_file(format!("layer_{i}.png"), opts)?;
            zip.write_all(&png_bytes)
                .map_err(|e| ForgeError::Io(e.to_string()))?;
            if let Some(mask) = layer.mask.as_ref() {
                let img = image::GrayImage::from_raw(doc.width, doc.height, mask.clone())
                    .ok_or_else(|| ForgeError::Corrupt("layer mask invalid".into()))?;
                let mut png_bytes = Vec::new();
                {
                    let enc = image::codecs::png::PngEncoder::new(&mut png_bytes);
                    enc.write_image(&img, doc.width, doc.height, image::ExtendedColorType::L8)
                        .map_err(|e| ForgeError::Image(e.to_string()))?;
                }
                zip.start_file(format!("layer_{i}_mask.png"), opts)?;
                zip.write_all(&png_bytes)
                    .map_err(|e| ForgeError::Io(e.to_string()))?;
            }
        }
        zip.finish()
            .map_err(|e| ForgeError::Io(format!("cannot finalize archive: {e}")))?;
    }
    crate::platform::atomic_replace(&tmp_path, path)?;
    Ok(())
}

pub fn load_native(path: &Path) -> ForgeResult<Document> {
    let f = File::open(path)?;
    let mut zip = zip::ZipArchive::new(f)?;
    // Read manifest first.
    let manifest: Manifest = {
        let mut mf = zip
            .by_name("manifest.json")
            .map_err(|_| ForgeError::Corrupt("missing manifest.json".into()))?;
        if mf.size() > 4 * 1024 * 1024 {
            return Err(ForgeError::Corrupt("manifest too large".into()));
        }
        let mut s = String::new();
        mf.read_to_string(&mut s)
            .map_err(|_| ForgeError::Corrupt("cannot read manifest".into()))?;
        serde_json::from_str(&s)?
    };
    if manifest.version != NATIVE_VERSION {
        return Err(ForgeError::Unsupported(format!(
            "project version {} (this build reads v{NATIVE_VERSION})",
            manifest.version
        )));
    }
    let (w, h) = validate_dimensions(manifest.width as i64, manifest.height as i64)?;
    if manifest.layers.is_empty() || manifest.layers.len() > 256 {
        return Err(ForgeError::Corrupt(format!(
            "invalid layer count {}",
            manifest.layers.len()
        )));
    }
    let expect_pixels = w as usize * h as usize * 4;
    let mut layers = Vec::with_capacity(manifest.layers.len());
    for (i, ml) in manifest.layers.iter().enumerate() {
        let name = format!("layer_{i}.png");
        let mut entry = zip
            .by_name(&name)
            .map_err(|_| ForgeError::Corrupt(format!("missing {name}")))?;
        // Pre-check compressed size to bound allocation.
        if entry.size() > 512 * 1024 * 1024 {
            return Err(ForgeError::Corrupt(format!("{name} too large")));
        }
        let mut buf = Vec::new();
        entry
            .read_to_end(&mut buf)
            .map_err(|_| ForgeError::Corrupt(format!("cannot read {name}")))?;
        drop(entry);
        let img = image::load_from_memory(&buf)
            .map_err(|e| ForgeError::Corrupt(format!("{name}: {e}")))?;
        if img.width() != w || img.height() != h {
            return Err(ForgeError::Corrupt(format!(
                "{name} is {}x{} but manifest says {w}x{h}",
                img.width(),
                img.height()
            )));
        }
        let rgba = img.to_rgba8();
        if rgba.len() != expect_pixels {
            return Err(ForgeError::Corrupt(format!("{name} pixel mismatch")));
        }
        let blend = ml.blend.parse::<BlendMode>().unwrap_or(BlendMode::Normal);
        let mask = if ml.has_mask {
            let mname = format!("layer_{i}_mask.png");
            let mut entry = zip
                .by_name(&mname)
                .map_err(|_| ForgeError::Corrupt(format!("missing {mname}")))?;
            if entry.size() > 512 * 1024 * 1024 {
                return Err(ForgeError::Corrupt(format!("{mname} too large")));
            }
            let mut buf = Vec::new();
            entry
                .read_to_end(&mut buf)
                .map_err(|_| ForgeError::Corrupt(format!("cannot read {mname}")))?;
            drop(entry);
            let img = image::load_from_memory(&buf)
                .map_err(|e| ForgeError::Corrupt(format!("{mname}: {e}")))?;
            if img.width() != w || img.height() != h {
                return Err(ForgeError::Corrupt(format!("{mname} size mismatch")));
            }
            Some(img.to_luma8().into_raw())
        } else {
            None
        };
        layers.push(Layer {
            id: ml.id,
            name: ml.name.clone(),
            visible: ml.visible,
            opacity: ml.opacity.clamp(0.0, 1.0),
            blend,
            pixels: rgba.into_raw(),
            gen: 0,
            is_group: ml.is_group,
            parent: ml.parent,
            mask,
            mask_enabled: ml.mask_enabled,
            clip_to_below: ml.clip_to_below,
            alpha_lock: ml.alpha_lock,
            adjust: ml.adjust,
        });
    }
    let mut doc = Document {
        width: w,
        height: h,
        layers,
        active: 0,
        background: None,
        dirty: false,
        struct_rev: 0,
    };
    doc.normalize_groups();
    // Clamp active to top layer.
    doc.active = doc.layers.len() - 1;
    doc.check_invariants()?;
    Ok(doc)
}

/// Composite the document and resample it by `scale` (1.0 = native size).
fn composite_scaled(doc: &Document, scale: f32) -> ForgeResult<(u32, u32, Vec<u8>)> {
    doc.check_invariants()?;
    let comp = doc.composite();
    if (scale - 1.0).abs() < 1e-4 {
        return Ok((doc.width, doc.height, comp));
    }
    let nw = ((doc.width as f32 * scale).round() as u32).max(1);
    let nh = ((doc.height as f32 * scale).round() as u32).max(1);
    let img: image::RgbaImage = image::RgbaImage::from_raw(doc.width, doc.height, comp)
        .ok_or_else(|| ForgeError::Corrupt("composite invalid".into()))?;
    let resized = image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Lanczos3);
    Ok((nw, nh, resized.into_raw()))
}

/// Export the composited document to PNG (preserves alpha).
pub fn export_png(doc: &Document, path: &Path) -> ForgeResult<()> {
    export_png_scaled(doc, path, 1.0)
}

/// PNG export resampled by `scale` (1.0 = native size).
pub fn export_png_scaled(doc: &Document, path: &Path, scale: f32) -> ForgeResult<()> {
    let (w, h, comp) = composite_scaled(doc, scale)?;
    let img: image::RgbaImage = image::RgbaImage::from_raw(w, h, comp)
        .ok_or_else(|| ForgeError::Corrupt("composite invalid".into()))?;
    // Write via temp + rename. Use an explicit PNG encoder (temp files have
    // no .png extension, so `save` format-guessing would fail).
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    let tmp: std::path::PathBuf = if let Some(p) = parent {
        std::fs::create_dir_all(p)?;
        tempfile::NamedTempFile::new_in(p)
            .map_err(|e| ForgeError::Io(e.to_string()))?
            .into_temp_path()
            .to_path_buf()
    } else {
        tempfile::NamedTempFile::new()
            .map_err(|e| ForgeError::Io(e.to_string()))?
            .into_temp_path()
            .to_path_buf()
    };
    {
        let f = File::create(&tmp)?;
        let enc = image::codecs::png::PngEncoder::new(f);
        enc.write_image(&img, w, h, image::ExtendedColorType::Rgba8)
            .map_err(|e| ForgeError::Image(e.to_string()))?;
    }
    crate::platform::atomic_replace(&tmp, path)?;
    Ok(())
}

/// Export to JPEG (no alpha): composite over white (or doc background).
pub fn export_jpeg(doc: &Document, path: &Path, quality: u8) -> ForgeResult<()> {
    export_jpeg_scaled(doc, path, quality, 1.0)
}

/// JPEG export at `quality` (1..=100) resampled by `scale` (1.0 = native size).
pub fn export_jpeg_scaled(doc: &Document, path: &Path, quality: u8, scale: f32) -> ForgeResult<()> {
    let (w, h, comp) = composite_scaled(doc, scale)?;
    let bg = doc.background.unwrap_or([255, 255, 255]);
    let mut rgb = Vec::with_capacity(w as usize * h as usize * 3);
    for px in comp.chunks_exact(4) {
        let a = px[3] as f32 / 255.0;
        let r = (px[0] as f32 / 255.0 * a + bg[0] as f32 / 255.0 * (1.0 - a)) * 255.0;
        let g = (px[1] as f32 / 255.0 * a + bg[1] as f32 / 255.0 * (1.0 - a)) * 255.0;
        let b = (px[2] as f32 / 255.0 * a + bg[2] as f32 / 255.0 * (1.0 - a)) * 255.0;
        rgb.push(r.round().clamp(0.0, 255.0) as u8);
        rgb.push(g.round().clamp(0.0, 255.0) as u8);
        rgb.push(b.round().clamp(0.0, 255.0) as u8);
    }
    let rgb_img: image::RgbImage = image::RgbImage::from_raw(w, h, rgb)
        .ok_or_else(|| ForgeError::Corrupt("rgb composite invalid".into()))?;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    let tmp: std::path::PathBuf = if let Some(p) = parent {
        std::fs::create_dir_all(p)?;
        tempfile::NamedTempFile::new_in(p)
            .map_err(|e| ForgeError::Io(e.to_string()))?
            .into_temp_path()
            .to_path_buf()
    } else {
        tempfile::NamedTempFile::new()
            .map_err(|e| ForgeError::Io(e.to_string()))?
            .into_temp_path()
            .to_path_buf()
    };
    {
        let f = File::create(&tmp)?;
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(f, quality);
        enc.encode(&rgb_img, w, h, image::ExtendedColorType::Rgb8)
        .map_err(|e| ForgeError::Image(e.to_string()))?;
    }
    crate::platform::atomic_replace(&tmp, path)?;
    Ok(())
}

/// Import a raster image (PNG/JPEG/WebP via `image` crate) as a new
/// single-layer document. Preserves alpha when present.
pub fn import_image(path: &Path) -> ForgeResult<Document> {
    let meta = std::fs::metadata(path)?;
    // 256 MiB file cap to avoid decompression bombs.
    if meta.len() > 256 * 1024 * 1024 {
        return Err(ForgeError::TooLarge { w: 99999, h: 99999 });
    }
    // Decode once; validate dimensions after (file size already capped).
    let reader = image::ImageReader::open(path)
        .map_err(|e| ForgeError::Image(e.to_string()))?
        .with_guessed_format()
        .map_err(|e| ForgeError::Image(e.to_string()))?;
    if reader.format().is_none() {
        return Err(ForgeError::Corrupt("unknown image format".into()));
    }
    let img = reader
        .decode()
        .map_err(|e| ForgeError::Corrupt(format!("cannot decode image: {e}")))?;
    let (w2, h2) = img.dimensions();
    let _ = validate_dimensions(w2 as i64, h2 as i64)?;
    let rgba = img.to_rgba8();
    let mut doc = Document::new(w2, h2)?;
    doc.layers[0].pixels = rgba.into_raw();
    doc.layers[0].name = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "Imported".to_string());
    doc.check_invariants()?;
    Ok(doc)
}

// ---------------------------------------------------------------------------
// Brush bundles (.dbrush, shareable; legacy .cfbrush still reads) + Krita (.kpp) import.
// ---------------------------------------------------------------------------

use crate::brush::{BrushConfig, BrushPreset, BrushTip, BrushTool};

const BRUSH_BUNDLE_VERSION: u32 = 2;

#[derive(Debug, Serialize, Deserialize)]
struct BrushBundleJson {
    version: u32,
    name: String,
    tool: String,
    /// v2+: the complete brush parameters. The tip's *pixels* live in
    /// `tip.png`; the config stored here carries the tip stripped so the
    /// file stays small (its name/rotation are the `tip_*` fields below).
    #[serde(default)]
    config: Option<BrushConfig>,
    /// Tip display name (v2+; v1 bundles fall back to the brush name).
    #[serde(default)]
    tip_name: String,
    /// Tip authored rotation in radians (v2+; v1 bundles read 0.0).
    #[serde(default)]
    tip_rotation: f32,
    // ---- v1 flat parameters: still written, so the first release can
    // read v2 bundles' basics, and still read, so v1 bundles load.
    // Defaulted so a hand-edited or partial brush.json still parses and
    // fails on content, not on a missing key. ----
    #[serde(default)]
    size: f32,
    #[serde(default)]
    opacity: f32,
    #[serde(default)]
    hardness: f32,
    #[serde(default)]
    spacing: f32,
    #[serde(default)]
    stabilizer: f32,
    #[serde(default)]
    jitter: f32,
    #[serde(default)]
    edge_boost: f32,
    #[serde(default)]
    pressure_size: bool,
    #[serde(default)]
    pressure_opacity: bool,
    #[serde(default)]
    has_tip: bool,
}

/// A brush loaded from disk: preset to apply + optional tip.
#[derive(Debug, Clone)]
pub struct ImportedBrush {
    pub preset: BrushPreset,
    pub report: String,
}

fn bundle_tool(s: &str) -> BrushTool {
    match s.to_ascii_lowercase().as_str() {
        "pencil" => BrushTool::Pencil,
        "eraser" => BrushTool::Eraser,
        _ => BrushTool::Brush,
    }
}

/// Save the current brush as a shareable `.dbrush` bundle (zip with
/// `brush.json` + the real brush tip as `tip.png` grayscale mask). The JSON
/// carries the full [`BrushConfig`] so an export->import round trip restores
/// the brush exactly; the tip pixels go in lossless grayscale PNG, never the
/// rendered stroke preview. Same temp+rename safety as project saves.
pub fn save_brush_bundle(
    name: &str,
    tool: BrushTool,
    cfg: &BrushConfig,
    path: &Path,
) -> ForgeResult<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let tmp: std::path::PathBuf = tempfile::NamedTempFile::new()
        .map_err(|e| ForgeError::Io(e.to_string()))?
        .into_temp_path()
        .to_path_buf();
    {
        let f = File::create(&tmp)?;
        let mut zip = zip::ZipWriter::new(f);
        let opts =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let tip = cfg.tip.as_ref().filter(|t| t.valid());
        // The full parameter set travels in JSON; the tip's pixels travel in
        // tip.png, so strip them from the embedded config (they would be a
        // 6-digit JSON array otherwise).
        let mut embedded = cfg.clone();
        embedded.tip = None;
        let json = BrushBundleJson {
            version: BRUSH_BUNDLE_VERSION,
            name: name.to_string(),
            tool: match tool {
                BrushTool::Brush => "brush",
                BrushTool::Pencil => "pencil",
                BrushTool::Eraser => "eraser",
            }
            .to_string(),
            config: Some(embedded),
            tip_name: tip.map(|t| t.name.clone()).unwrap_or_default(),
            tip_rotation: tip.map(|t| t.rotation).unwrap_or(0.0),
            size: cfg.size,
            opacity: cfg.opacity,
            hardness: cfg.hardness,
            spacing: cfg.spacing,
            stabilizer: cfg.stabilizer,
            jitter: cfg.jitter,
            edge_boost: cfg.edge_boost,
            pressure_size: cfg.pressure_size,
            pressure_opacity: cfg.pressure_opacity,
            has_tip: tip.is_some(),
        };
        zip.start_file("brush.json", opts)?;
        zip.write_all(
            serde_json::to_string_pretty(&json)
                .map_err(|e| ForgeError::Corrupt(e.to_string()))?
                .as_bytes(),
        )
        .map_err(|e| ForgeError::Io(e.to_string()))?;
        if let Some(tip) = cfg.tip.as_ref().filter(|t| t.valid()) {
            // Grayscale mask: gray value == alpha (exact round trip).
            let gray: image::GrayImage =
                image::GrayImage::from_raw(tip.w, tip.h, tip.alpha.clone())
                    .ok_or_else(|| ForgeError::Corrupt("tip pixels invalid".into()))?;
            let mut png = Vec::new();
            {
                let enc = image::codecs::png::PngEncoder::new(&mut png);
                enc.write_image(&gray, tip.w, tip.h, image::ExtendedColorType::L8)
                    .map_err(|e| ForgeError::Image(e.to_string()))?;
            }
            zip.start_file("tip.png", opts)?;
            zip.write_all(&png)
                .map_err(|e| ForgeError::Io(e.to_string()))?;
        }
        zip.finish()
            .map_err(|e| ForgeError::Io(format!("cannot finalize bundle: {e}")))?;
    }
    crate::platform::atomic_replace(&tmp, path)?;
    Ok(())
}

/// Error text for proprietary brush formats we deliberately do not parse,
/// with the honest workaround for each (researched Oct 2026: .tos is a legacy
/// ComicStudio/MangaStudio/IllustStudio tool file — proprietary, readable only
/// by old x86 Windows Clip Studio; .sut is Clip Studio's proprietary binary).
pub fn unsupported_brush_error(path: &Path) -> ForgeError {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let msg = match ext.as_str() {
        "tos" => "Tool-preset (.tos) files are legacy proprietary binaries (readable only by the original x86 app, nothing else). Workaround: export the tip as PNG from a compatible app and use Tips > Import PNG, then recreate size/opacity/spacing manually.",
        _ => "Unsupported brush file. Doodl reads .dbrush bundles (and legacy .cfbrush), .kpp presets, .abr packs, .brush/.brushset, .sut, and PNG tip stamps.",
    };
    ForgeError::Unsupported(format!("{}: {}", path.display(), msg))
}

/// Load a `.dbrush` (or legacy `.cfbrush`) bundle or Krita `.kpp` preset. Anything else yields a
/// per-format unsupported message (see [`unsupported_brush_error`]).
pub fn load_brush_bundle(path: &Path) -> ForgeResult<ImportedBrush> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "dbrush" | "cfbrush" => load_cfbrush(path),
        "kpp" => load_kpp(path),
        "abr" | "brush" | "brushset" | "sut" => {
            // Multi-brush packs funnel through import_brush_file; for the
            // single-preset API apply the first brush.
            let r = import_brush_file(path)?;
            r.presets
                .into_iter()
                .next()
                .map(|preset| ImportedBrush {
                    preset,
                    report: r.report,
                })
                .ok_or_else(|| {
                    ForgeError::Corrupt("brush pack contained no usable brushes".into())
                })
        }
        _ => Err(unsupported_brush_error(path)),
    }
}

/// Multi-brush import result: presets to apply/add plus a human report.
/// `.abr` packs and Procreate sets can hold dozens of brushes.
#[derive(Debug)]
pub struct BrushImport {
    pub presets: Vec<BrushPreset>,
    pub report: String,
}

/// Import any supported brush file: `.dbrush` (legacy `.cfbrush`), `.kpp`, Photoshop `.abr`
/// (v1/2/6/7/9/10 via brushkit: sampled tips + descriptor-mapped dynamics),
/// Procreate `.brush`/`.brushset` (Shape.png tips; bplist settings are NOT
/// transferred — reported honestly). Cap 512 brushes per file.
pub fn import_brush_file(path: &Path) -> ForgeResult<BrushImport> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "dbrush" | "cfbrush" | "kpp" => load_brush_bundle(path).map(|b| BrushImport {
            presets: vec![b.preset],
            report: b.report,
        }),
        "abr" => import_abr(path),
        "brush" | "brushset" => import_procreate(path, &ext),
        "sut" => import_sut(path),
        _ => Err(unsupported_brush_error(path)),
    }
}

fn read_capped(path: &Path, cap: u64) -> ForgeResult<Vec<u8>> {
    let meta = std::fs::metadata(path)?;
    if meta.len() > cap {
        return Err(ForgeError::TooLarge { w: 99999, h: 99999 });
    }
    std::fs::read(path).map_err(ForgeError::from)
}

/// Mirror an alpha mask horizontally and/or vertically (Photoshop's
/// per-brush tip flip flags).
fn flip_alpha(w: u32, h: u32, alpha: &[u8], flip_x: bool, flip_y: bool) -> Vec<u8> {
    let mut out = alpha.to_vec();
    for y in 0..h {
        for x in 0..w {
            let sx = if flip_x { w - 1 - x } else { x };
            let sy = if flip_y { h - 1 - y } else { y };
            out[(y * w + x) as usize] = alpha[(sy * w + sx) as usize];
        }
    }
    out
}

/// Nearest downscale of a grayscale mask to the 256px tip cap.
fn shrink_mask(w: u32, h: u32, alpha: &[u8]) -> (u32, u32, Vec<u8>) {
    let scale = (w.max(h) as f32 / 256.0).max(1.0);
    if scale <= 1.0 {
        return (w, h, alpha.to_vec());
    }
    let (tw, th) = (
        (w as f32 / scale).ceil() as u32,
        (h as f32 / scale).ceil() as u32,
    );
    let mut out = vec![0u8; tw as usize * th as usize];
    for y in 0..th {
        for x in 0..tw {
            let sx = ((x as f32 * scale) as u32).min(w - 1) as usize;
            let sy = ((y as f32 * scale) as u32).min(h - 1) as usize;
            out[(y * tw + x) as usize] = alpha[sy * w as usize + sx];
        }
    }
    (tw, th, out)
}

/// Map one ABR brush (sampled tip + descriptor dynamics) to our engine.
/// Approximations are documented in the report: spacing/diameter transfer
/// directly; pressure gates transfer as on/off; scatter/noise fold into
/// jitter; wet-edges becomes edge deposit; color dynamics ("color
/// variation") map to the per-dab hue/saturation/value jitter. Works for
/// every ABR version brushkit decodes descriptors for (v6/7/9/10; the
/// legacy v1/2 layouts carry no dynamics, so defaults stay). Photoshop-only
/// engines (dual brush, airbrush flow) do not transfer.
pub fn abr_brush_to_preset(
    name: String,
    tip_w: u32,
    tip_h: u32,
    tip_alpha: Vec<u8>,
    desc: &brushkit::abr::BrushDescriptor,
) -> Option<(BrushPreset, BrushTip)> {
    if tip_w == 0 || tip_h == 0 || tip_alpha.len() != tip_w as usize * tip_h as usize {
        return None;
    }
    if tip_alpha.iter().all(|&a| a < 8) {
        return None;
    }
    let (tw, th, alpha) = shrink_mask(tip_w, tip_h, &tip_alpha);
    // Photoshop stores per-brush tip orientation; apply it so imported
    // tips aren't mirrored relative to how the pack draws in Photoshop.
    let alpha = match (desc.tip_flip_x, desc.tip_flip_y) {
        (Some(true), Some(true)) => flip_alpha(tw, th, &alpha, true, true),
        (Some(true), _) => flip_alpha(tw, th, &alpha, true, false),
        (_, Some(true)) => flip_alpha(tw, th, &alpha, false, true),
        _ => alpha,
    };
    let tip = BrushTip {
        name: name.clone(),
        w: tw,
        h: th,
        alpha,
        // Photoshop's tip angle (`Angl`, degrees) is counter-clockwise-
        // positive, while the engine's rasterizer turns tips clockwise for
        // positive angles (screen y grows downward). Negating the angle is
        // what makes the import sit at Photoshop's orientation instead of
        // its mirror image.
        rotation: desc
            .shape_angle_deg
            .map(|d| -(d as f32).to_radians())
            .unwrap_or(0.0),
    };
    let size = desc
        .diameter_px
        .map(|v| v as f32)
        .unwrap_or(tw.min(th) as f32)
        .clamp(0.5, 500.0);
    let spacing = desc
        .spacing_pct
        .map(|v| (v / 100.0) as f32)
        .unwrap_or(0.15)
        .clamp(0.05, 1.0);
    let mut jitter: f32 = 0.0;
    if let Some(v) = desc.size_jitter_pct {
        jitter += (v / 100.0) as f32 * 0.5;
    }
    if let Some(v) = desc.opacity_jitter_pct {
        jitter += (v / 100.0) as f32 * 0.3;
    }
    if let Some(v) = desc.scatter_amount_pct {
        jitter += (v / 100.0) as f32 * 0.2;
    }
    if desc.noise {
        jitter += 0.2;
    }
    // Color Dynamics ("color variation"): Photoshop's 0..100% amounts map to
    // the engine's 0..1 per-dab jitter. The panel gate and the per-axis
    // values only exist when the descriptor actually parsed them (v6+);
    // legacy v1/2 packs and panel-off brushes keep the zero defaults.
    let (hue_jitter, sat_jitter, val_jitter) = if desc.use_color_dynamics {
        let pct = |v: Option<f64>| (v.unwrap_or(0.0) / 100.0) as f32;
        (
            pct(desc.color_hue_jitter_pct).clamp(0.0, 1.0),
            pct(desc.color_saturation_jitter_pct).clamp(0.0, 1.0),
            pct(desc.color_brightness_jitter_pct).clamp(0.0, 1.0),
        )
    } else {
        (0.0, 0.0, 0.0)
    };
    let mut cfg = BrushConfig {
        size,
        opacity: 1.0,
        hardness: 0.5,
        spacing,
        stabilizer: 0.3,
        jitter: jitter.clamp(0.0, 1.0),
        hue_jitter,
        sat_jitter,
        val_jitter,
        edge_boost: if desc.wet_edges { 0.6 } else { 0.0 },
        pressure_size: desc.pressure_size_control.map(|c| c == 2).unwrap_or(true),
        pressure_opacity: desc.pressure_opacity_control.map(|c| c == 2).unwrap_or(true),
        ..Default::default()
    };
    cfg = cfg.sanitized();
    cfg.tip = Some(tip.clone());
    Some((
        BrushPreset {
            name,
            tool: BrushTool::Brush,
            config: cfg,
        },
        tip,
    ))
}

/// Photoshop computed (procedural) tips carry no bitmap, only geometry. Rasterize
/// a soft-edged disc, or an ellipse when roundness is below 100%: hardness sets
/// the opaque core and the falloff runs to the edge.
fn synth_computed_tip(geom: &brushkit::abr::ComputedGeometry) -> (u32, u32, Vec<u8>) {
    const BASE: u32 = 128;
    let round = (geom.roundness_pct.unwrap_or(100.0) / 100.0).clamp(0.05, 1.0);
    let (w, h) = (BASE, ((BASE as f64 * round).round() as u32).max(1));
    let hard = (geom.hardness_pct.unwrap_or(100.0) / 100.0).clamp(0.0, 1.0);
    let mut alpha = vec![0u8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let nx = (x as f64 + 0.5) / w as f64 * 2.0 - 1.0;
            let ny = (y as f64 + 0.5) / h as f64 * 2.0 - 1.0;
            let r = (nx * nx + ny * ny).sqrt();
            let a = if r <= hard {
                1.0
            } else if r >= 1.0 {
                0.0
            } else {
                (1.0 - r) / (1.0 - hard).max(1e-3)
            };
            alpha[(y * w + x) as usize] = (a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    (w, h, alpha)
}

fn import_abr(path: &Path) -> ForgeResult<BrushImport> {
    let bytes = read_capped(path, 64 * 1024 * 1024)?;
    let pack = brushkit::abr::parse_abr(&bytes)
        .map_err(|e| ForgeError::Corrupt(format!("not a readable .abr pack: {e}")))?;
    let mut presets = Vec::new();
    let mut mapped = 0usize;
    let mut dropped = 0usize;
    for b in pack.brushes.iter().take(512) {
        // 16-bit tips: high byte (matches brushkit-preview's rendering).
        let alpha: Vec<u8> = match b.tip.depth {
            16 => b.tip.data.as_chunks::<2>().0.iter().map(|p| p[0]).collect(),
            _ => b.tip.data.clone(),
        };
        let name = if b.name.is_empty() {
            format!("ABR brush {}", presets.len() + 1)
        } else {
            b.name.clone()
        };
        match abr_brush_to_preset(name, b.tip.width, b.tip.height, alpha, &b.descriptor) {
            Some((preset, _)) => {
                presets.push(preset);
                mapped += 1;
            }
            None => dropped += 1,
        }
    }
    // Procedural brushes: no bitmap in the file, so rasterize their geometry.
    for c in &pack.computed_presets {
        if presets.len() >= 512 {
            break;
        }
        let Some(geom) = c.descriptor.computed.as_ref() else {
            dropped += 1;
            continue;
        };
        let (w, h, alpha) = synth_computed_tip(geom);
        let mut desc = c.descriptor.clone();
        if desc.shape_angle_deg.is_none() {
            desc.shape_angle_deg = geom.angle_deg;
        }
        let name = if c.name.is_empty() {
            format!("ABR brush {}", presets.len() + 1)
        } else {
            c.name.clone()
        };
        match abr_brush_to_preset(name, w, h, alpha, &desc) {
            Some((preset, _)) => {
                presets.push(preset);
                mapped += 1;
            }
            None => dropped += 1,
        }
    }
    if presets.is_empty() {
        return Err(ForgeError::Corrupt(
            "no usable brushes in this .abr (no tips or procedural geometry found)".into(),
        ));
    }
    let skipped = if dropped > 0 {
        format!(" {dropped} skipped (no usable tip).")
    } else {
        String::new()
    };
    Ok(BrushImport {
        presets,
        report: format!(
            ".abr: {} brush{} imported (tip + spacing/size/pressure/jitter/color-dynamics mapped; dual-brush and airbrush flow do not transfer).{}",
            mapped,
            if mapped == 1 { "" } else { "es" },
            skipped,
        ),
    })
}


fn import_procreate(path: &Path, ext: &str) -> ForgeResult<BrushImport> {
    let bytes = read_capped(path, 64 * 1024 * 1024)?;
    let opts = brushkit::preview::PreviewOptions { max_cell: 256 };
    let set = if ext == "brushset" {
        brushkit::preview::preview_brushset(&bytes, opts)
    } else {
        brushkit::preview::preview_brush(&bytes, opts)
    }
    .map_err(|e| ForgeError::Corrupt(format!("not a readable .brush/.brushset file: {e}")))?;
    let mut presets = Vec::new();
    let mut skipped = 0usize;
    let mut settings_hits = 0usize;
    // Decode every Brush.archive bplist in the zip up front.
    let archives: Vec<(String, crate::procreate::ProcreateSettings)> = procreate_archives(&bytes)
        .iter()
        .filter_map(|(folder, data)| {
            let s = crate::procreate::parse_settings(data);
            let readable = s.spacing.is_some()
                || s.opacity.is_some()
                || s.size.is_some()
                || s.smoothing.is_some()
                || s.pressure_size.is_some()
                || s.pressure_opacity.is_some();
            readable.then(|| (folder.clone(), s))
        })
        .collect();
    for entry in set.entries.iter().take(512) {
        let bmp = match &entry.tip {
            brushkit::preview::TipPreview::Available(b) => b,
            brushkit::preview::TipPreview::Unavailable(_) => {
                skipped += 1;
                continue;
            }
        };
        if bmp.width == 0 || bmp.height == 0
            || bmp.data.len() != bmp.width as usize * bmp.height as usize
            || bmp.data.iter().all(|&a| a < 8)
        {
            skipped += 1;
            continue;
        }
        let (tw, th, alpha) = shrink_mask(bmp.width, bmp.height, &bmp.data);
        let name = if entry.name.is_empty() {
            format!("Brush {}", presets.len() + 1)
        } else {
            entry.name.clone()
        };
        let mut cfg = BrushConfig {
            // Shape.png is the raw stamp; start at a sane paint size.
            size: (tw.max(th) as f32 * 0.5).clamp(4.0, 256.0),
            ..Default::default()
        };
        // Paint settings from the archive's Brush.archive bplist, matched to
        // this brush by the folder it lives in (so multi-brush sets each get
        // their own). Never guessed: no match leaves the defaults.
        if let Some(s) = archives
            .iter()
            .find(|(folder, _)| !folder.is_empty() && folder.eq_ignore_ascii_case(&name))
            .map(|(_, s)| s)
        {
            apply_procreate_settings(&mut cfg, s);
            settings_hits += 1;
        }
        cfg = cfg.sanitized();
        let tip = BrushTip {
            name: name.clone(),
            w: tw,
            h: th,
            alpha,
            rotation: 0.0,
        };
        cfg.tip = Some(tip);
        presets.push(BrushPreset {
            name,
            tool: BrushTool::Brush,
            config: cfg,
        });
    }
    if presets.is_empty() {
        return Err(ForgeError::Corrupt(
            "no usable Shape.png tips in this brush file".into(),
        ));
    }
    let n = presets.len();
    let settings_note = if settings_hits == 0 {
        "no Brush.archive settings matched".to_string()
    } else {
        format!("settings applied to {settings_hits} of {n}")
    };
    Ok(BrushImport {
        presets,
        report: format!(
            ".{ext}: {n} brush{} imported ({settings_note}; {} skipped).",
            if n == 1 { "" } else { "es" },
            skipped,
        ),
    })
}

/// Every `Brush.archive` inside a .brush/.brushset zip, keyed by the folder
/// that contains it (brushsets keep one brush per folder).
fn procreate_archives(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    use std::io::Read;
    let mut out = Vec::new();
    let Ok(mut zip) = zip::ZipArchive::new(std::io::Cursor::new(bytes)) else {
        return out;
    };
    for i in 0..zip.len() {
        let Ok(mut f) = zip.by_index(i) else {
            continue;
        };
        if !f.is_file() {
            continue;
        }
        let norm = f.name().replace('\\', "/");
        if !norm.to_ascii_lowercase().ends_with("brush.archive") {
            continue;
        }
        let folder = norm.rsplit('/').nth(1).unwrap_or("").to_string();
        let mut data = Vec::new();
        if f.read_to_end(&mut data).is_ok() {
            out.push((folder, data));
        }
    }
    out
}

/// Map decoded Procreate settings onto our brush engine. Values Procreate
/// stores normalised to 0..1 are scaled by reported constants; anything the
/// file does not carry is left exactly as it was.
fn apply_procreate_settings(cfg: &mut BrushConfig, s: &crate::procreate::ProcreateSettings) {
    // Procreate spacing is a fraction of the tip diameter, like ours.
    if let Some(sp) = s.spacing {
        if sp.abs() > 0.01 {
            cfg.spacing = sp.clamp(0.05, 1.0);
        }
    }
    if let Some(op) = s.opacity {
        cfg.opacity = op.clamp(0.0, 1.0);
    }
    if let Some(sz) = s.size {
        if sz > 0.0 {
            // Size slider is 0..1 of the maximum brush size.
            cfg.size = (sz.clamp(0.0, 1.0) * 96.0 + 4.0).clamp(1.0, 500.0);
        }
    }
    // Jitter and scatter both randomize the stamp; fold them in.
    let mut jitter = cfg.jitter;
    if let Some(j) = s.size_jitter {
        jitter += j.abs() * 0.5;
    }
    if let Some(j) = s.opacity_jitter {
        jitter += j.abs() * 0.3;
    }
    if let Some(sc) = s.scatter {
        jitter += sc.abs() * 0.4;
    }
    if jitter != cfg.jitter {
        cfg.jitter = jitter.clamp(0.0, 1.0);
    }
    if let Some(sm) = s.smoothing {
        cfg.stabilizer = sm.clamp(0.0, 0.9);
    }
    if let Some(p) = s.pressure_size {
        cfg.pressure_size = p.abs() > 0.01;
    }
    if let Some(p) = s.pressure_opacity {
        cfg.pressure_opacity = p.abs() > 0.01;
    }
}

fn load_cfbrush(path: &Path) -> ForgeResult<ImportedBrush> {
    let f = File::open(path)?;
    let mut zip = zip::ZipArchive::new(f)?;
    let mut json: BrushBundleJson = {
        let mut mf = zip
            .by_name("brush.json")
            .map_err(|_| ForgeError::Corrupt("bundle is missing brush.json".into()))?;
        if mf.size() > 1024 * 1024 {
            return Err(ForgeError::Corrupt("brush.json too large".into()));
        }
        let mut s = String::new();
        mf.read_to_string(&mut s)
            .map_err(|_| ForgeError::Corrupt("cannot read brush.json".into()))?;
        serde_json::from_str(&s)?
    };
    if json.version == 0 || json.version > BRUSH_BUNDLE_VERSION {
        return Err(ForgeError::Unsupported(format!(
            "brush bundle v{} (this build reads v1..v{BRUSH_BUNDLE_VERSION})",
            json.version
        )));
    }
    let tip = if json.has_tip {
        let mut entry = zip
            .by_name("tip.png")
            .map_err(|_| ForgeError::Corrupt("bundle says tip but tip.png is missing".into()))?;
        if entry.size() > 8 * 1024 * 1024 {
            return Err(ForgeError::Corrupt("tip.png too large".into()));
        }
        let mut buf = Vec::new();
        entry
            .read_to_end(&mut buf)
            .map_err(|_| ForgeError::Corrupt("cannot read tip.png".into()))?;
        drop(entry);
        let gray = image::load_from_memory(&buf)
            .map_err(|e| ForgeError::Corrupt(format!("tip.png: {e}")))?
            .to_luma8();
        let (w, h) = image::GenericImageView::dimensions(&gray);
        if w == 0 || h == 0 || w > 256 || h > 256 {
            return Err(ForgeError::Corrupt("tip.png has invalid dimensions".into()));
        }
        Some(BrushTip {
            // v1 bundles kept no tip name of their own; fall back to the
            // brush name exactly like the first release did.
            name: if json.tip_name.is_empty() {
                json.name.clone()
            } else {
                json.tip_name.clone()
            },
            w,
            h,
            alpha: gray.into_raw(),
            // The authored tip rotation (e.g. an imported Photoshop angle)
            // must survive the round trip or the tip sits at a wrong angle.
            rotation: json.tip_rotation,
        })
        .filter(|t| t.valid() && t.alpha.iter().any(|&a| a >= 8))
    } else {
        None
    };
    let tool = bundle_tool(&json.tool);
    // v2 bundles carry the complete parameter set; v1 bundles only the flat
    // subset the first release wrote (everything else loads as default).
    let mut cfg = match json.config.take() {
        Some(c) => c,
        None => BrushConfig {
            size: json.size,
            opacity: json.opacity,
            hardness: json.hardness,
            spacing: json.spacing,
            stabilizer: json.stabilizer,
            jitter: json.jitter,
            edge_boost: json.edge_boost,
            pressure_size: json.pressure_size,
            pressure_opacity: json.pressure_opacity,
            ..Default::default()
        },
    };
    cfg = cfg.sanitized();
    cfg.tip = tip;
    Ok(ImportedBrush {
        preset: BrushPreset {
            name: json.name.clone(),
            tool,
            config: cfg,
        },
        report: format!("Bundle '{}' loaded.", json.name),
    })
}

// ---------------- Clip Studio Paint .sut ----------------

/// How a lowercased, alphanumeric-only `.sut` column name maps
/// onto our engine. Column sets differ between Clip Studio
/// versions, so columns are discovered rather than assumed.
#[derive(PartialEq)]
enum SutCol {
    Size,
    Spacing,
    Opacity,
    /// Big-endian dynamics blob driving size.
    EffectorSize,
    /// Big-endian dynamics blob driving opacity.
    EffectorOpacity,
    Other,
}

fn classify_sut_column(raw: &str) -> SutCol {
    let norm: String = raw
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let (key, is_effector) = match norm.strip_suffix("effector") {
        Some(base) => (base, true),
        None => (norm.as_str(), false),
    };
    // Guard against unrelated columns that merely contain a keyword.
    let excluded = key.contains("file")
        || key.contains("image")
        || key.contains("canvas")
        || key.contains("window")
        || key.contains("layer");
    let kind = if excluded {
        SutCol::Other
    } else if key.contains("spacing") {
        SutCol::Spacing
    } else if key.contains("opacity") {
        SutCol::Opacity
    } else if key.contains("size") || key.contains("diameter") {
        SutCol::Size
    } else {
        SutCol::Other
    };
    if is_effector {
        match kind {
            SutCol::Size => SutCol::EffectorSize,
            SutCol::Opacity => SutCol::EffectorOpacity,
            _ => SutCol::Other,
        }
    } else {
        kind
    }
}

/// Lenient numeric read (REAL/INTEGER/TEXT columns across
/// Clip Studio versions).
fn sut_value_f64(v: rusqlite::types::ValueRef<'_>) -> Option<f64> {
    use rusqlite::types::ValueRef;
    match v {
        ValueRef::Real(f) => Some(f),
        ValueRef::Integer(i) => Some(i as f64),
        ValueRef::Text(t) => {
            std::str::from_utf8(t).ok().and_then(|s| s.trim().parse().ok())
        }
        _ => None,
    }
}

/// Does this big-endian effector blob carry a pressure curve?
/// Documented shape: a flags word selects the active inputs
/// (0x10 pressure, 0x20 tilt, 0x40 velocity, 0x80 random).
fn sut_effector_has_pressure(blob: &[u8]) -> bool {
    if blob.len() < 4 {
        return false;
    }
    let flags = u32::from_be_bytes([blob[0], blob[1], blob[2], blob[3]]);
    flags != 0 && (flags & !0xF0u32) == 0 && (flags & 0x10) != 0
}

/// One `.sut` brush's discovered settings.
#[derive(Default)]
struct SutSettings {
    size: Option<f64>,
    spacing: Option<f64>,
    opacity: Option<f64>,
    pressure_size: bool,
    pressure_opacity: bool,
}

/// Import a Clip Studio Paint `.sut` sub-tool file — a SQLite
/// database. Reads the name (Node.NodeName), the tip
/// (MaterialFile.FileData: a tar archive of PNGs, or a raw
/// embedded PNG), and leniently discovers size/spacing/opacity
/// columns in the Variant table (column sets differ between
/// Clip Studio versions). Effector blobs with the pressure
/// input flag map to the pressure toggles. CSP-only dynamics
/// (dual brush, texture, mixer) do not transfer and are
/// reported, never silently mis-mapped.
fn import_sut(path: &Path) -> ForgeResult<BrushImport> {
    let bytes = read_capped(path, 64 * 1024 * 1024)?;
    // SQLite opens lazily, so validate the header up front.
    if bytes.len() < 16 || &bytes[..16] != b"SQLite format 3\0" {
        return Err(ForgeError::Corrupt(
            "not a .sut file (missing SQLite header)".into(),
        ));
    }
    let conn = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(|e| {
        ForgeError::Corrupt(format!("not a readable .sut (SQLite) file: {e}"))
    })?;

    // Brush name.
    let name: String = conn
        .query_row("SELECT NodeName FROM Node LIMIT 1", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap_or_else(|_| "SUT brush".into());

    // Tables, Variant-ish ones first (column sets vary by version).
    let mut tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table'")
        .and_then(|mut s| {
            s.query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()
        })
        .unwrap_or_default();
    tables.sort_by_key(|n| {
        let l = n.to_ascii_lowercase();
        if l == "variant" {
            0
        } else if l.contains("variant") {
            1
        } else {
            2
        }
    });

    let mut set = SutSettings::default();
    let mut found_params = 0usize;
    for table in &tables {
        let safe_table = table.replace('"', "\"\"");
        let cols: Vec<String> = conn
            .prepare(&format!("PRAGMA table_info(\"{safe_table}\")"))
            .and_then(|mut s| {
                s.query_map([], |r| r.get::<_, String>(1))?
                    .collect::<Result<Vec<_>, _>>()
            })
            .unwrap_or_default();
        if cols
            .iter()
            .all(|c| matches!(classify_sut_column(c), SutCol::Other))
        {
            continue;
        }
        // First row is enough: single-variant .sut files are the norm.
        let row = conn.query_row(
            &format!("SELECT * FROM \"{safe_table}\" LIMIT 1"),
            [],
            |r| {
                let mut out = SutSettings::default();
                for (i, col) in cols.iter().enumerate() {
                    match classify_sut_column(col) {
                        SutCol::Size => {
                            out.size = r.get_ref(i).ok().and_then(sut_value_f64)
                        }
                        SutCol::Spacing => {
                            out.spacing = r.get_ref(i).ok().and_then(sut_value_f64)
                        }
                        SutCol::Opacity => {
                            out.opacity = r.get_ref(i).ok().and_then(sut_value_f64)
                        }
                        SutCol::EffectorSize => {
                            if let Ok(blob) = r.get::<_, Vec<u8>>(i) {
                                out.pressure_size = sut_effector_has_pressure(&blob);
                            }
                        }
                        SutCol::EffectorOpacity => {
                            if let Ok(blob) = r.get::<_, Vec<u8>>(i) {
                                out.pressure_opacity = sut_effector_has_pressure(&blob);
                            }
                        }
                        SutCol::Other => {}
                    }
                }
                Ok(out)
            },
        );
        if let Ok(r) = row {
            if set.size.is_none() && r.size.is_some() {
                set.size = r.size;
                found_params += 1;
            }
            if set.spacing.is_none() && r.spacing.is_some() {
                set.spacing = r.spacing;
                found_params += 1;
            }
            if set.opacity.is_none() && r.opacity.is_some() {
                set.opacity = r.opacity;
                found_params += 1;
            }
            set.pressure_size |= r.pressure_size;
            set.pressure_opacity |= r.pressure_opacity;
        }
    }

    // Tip: first MaterialFile blob that yields a PNG.
    let mut tip = None;
    if let Ok(mut stmt) = conn.prepare("SELECT FileData FROM MaterialFile") {
        if let Ok(rows) = stmt.query_map([], |r| r.get::<_, Vec<u8>>(0)) {
            for blob in rows.flatten() {
                if let Some(t) = sut_tip_from_blob(&blob) {
                    tip = Some(t);
                    break;
                }
            }
        }
    }

    let mut cfg = BrushConfig {
        size: set.size.map(|v| v.clamp(0.5, 500.0) as f32).unwrap_or(48.0),
        opacity: set
            .opacity
            .map(|v| (if v > 1.5 { v / 100.0 } else { v }).clamp(0.0, 1.0) as f32)
            .unwrap_or(1.0),
        spacing: set
            .spacing
            .map(|v| (if v > 1.5 { v / 100.0 } else { v }).clamp(0.05, 1.0) as f32)
            .unwrap_or(0.15),
        pressure_size: set.pressure_size,
        pressure_opacity: set.pressure_opacity,
        ..Default::default()
    };
    cfg = cfg.sanitized();
    cfg.tip = tip.clone();
    let pressure = if set.pressure_size || set.pressure_opacity {
        "pressure curves mapped"
    } else {
        "pressure curves not transferred"
    };
    Ok(BrushImport {
        presets: vec![BrushPreset {
            name,
            tool: BrushTool::Brush,
            config: cfg,
        }],
        report: format!(
            ".sut: tip {}; {found_params} numeric parameter(s) from the Variant table; {pressure}. App-only dynamics (dual brush, texture, mixer) do not transfer.",
            if tip.is_some() { "imported" } else { "not found" },
        ),
    })
}

/// Extract a brush tip from a MaterialFile blob: a tar archive of
/// PNGs (the normal case) or a raw/.c2f-wrapped embedded PNG.
fn sut_tip_from_blob(blob: &[u8]) -> Option<BrushTip> {
    use std::io::Read;
    const PNG_SIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    if blob.len() > 262 && &blob[257..262] == b"ustar" {
        let mut ar = tar::Archive::new(blob);
        if let Ok(entries) = ar.entries() {
            for mut entry in entries.flatten() {
                let path = entry.path().ok()?.to_string_lossy().to_string();
                let mut data = Vec::new();
                if entry.read_to_end(&mut data).is_err() {
                    continue;
                }
                if path.to_ascii_lowercase().ends_with(".png")
                    || data.starts_with(&PNG_SIG)
                {
                    if let Some(tip) = sut_png_to_tip(&data) {
                        return Some(tip);
                    }
                }
            }
        }
    }
    // Fallback: scan for an embedded PNG (handles .c2f containers).
    let start = blob.windows(PNG_SIG.len()).position(|w| w == PNG_SIG)?;
    let iend = blob[start..].windows(4).rposition(|w| w == b"IEND")?;
    let end = (start + iend + 8).min(blob.len());
    sut_png_to_tip(&blob[start..end])
}

fn sut_png_to_tip(data: &[u8]) -> Option<BrushTip> {
    let img = image::load_from_memory(data).ok()?.to_rgba8();
    let (w, h) = image::GenericImageView::dimensions(&img);
    if w == 0 || h == 0 || w > 512 || h > 512 {
        return None;
    }
    BrushTip::from_rgba("SUT tip".into(), w, h, &img.into_raw())
}

/// Lenient Krita (.kpp) importer: collects every `name=value` attribute in
/// the XML and maps the ones we understand (size, opacity, spacing,
/// hardness/softness, tip reference). Unknown params are counted, never
/// silently mis-mapped, and the mapping is reported back for the status bar.
pub fn load_kpp(path: &Path) -> ForgeResult<ImportedBrush> {
    let text = std::fs::read_to_string(path).map_err(|_| {
        ForgeError::Corrupt("cannot read .kpp as text (not an XML preset?)".into())
    })?;
    if text.len() > 4 * 1024 * 1024 {
        return Err(ForgeError::Corrupt(".kpp too large".into()));
    }
    let mut reader = quick_xml::Reader::from_str(&text);
    reader.config_mut().trim_text(true);
    // (lowercased key, value) pairs in document order.
    let mut params: Vec<(String, String)> = Vec::new();
    loop {
        match reader.read_event() {
            Err(e) => return Err(ForgeError::Corrupt(format!("bad XML: {e}"))),
            Ok(quick_xml::events::Event::Eof) => break,
            Ok(quick_xml::events::Event::Start(e)) | Ok(quick_xml::events::Event::Empty(e)) => {
                for attr in e.attributes() {
                    let attr =
                        attr.map_err(|e| ForgeError::Corrupt(format!("bad XML attribute: {e}")))?;
                    let key = attr.key.0.to_ascii_lowercase();
                    if matches!(
                        key.as_str(),
                        "name" | "value" | "type" | "filename" | "file"
                    ) {
                        let val = attr
                            .unescape_value()
                            .map_err(|e| ForgeError::Corrupt(format!("bad XML value: {e}")))?
                            .to_string();
                        params.push((key, val));
                    }
                }
            }
            _ => {}
        }
        if params.len() > 4096 {
            break;
        }
    }
    // Pair name=... value=... sequences (Krita <param name value> style) and
    // also accept direct value-carrying keys.
    let mut named: Vec<(String, String)> = Vec::new();
    let mut i = 0;
    while i < params.len() {
        if params[i].0 == "name" && i + 1 < params.len() && params[i + 1].0 == "value" {
            named.push((params[i].1.to_ascii_lowercase(), params[i + 1].1.clone()));
            i += 2;
        } else if params[i].0 == "value" || params[i].0 == "filename" || params[i].0 == "file" {
            named.push((String::new(), params[i].1.clone()));
            i += 1;
        } else {
            i += 1;
        }
    }
    fn num(v: &str) -> Option<f32> {
        v.trim().parse::<f32>().ok()
    }
    // Scale helper: Krita floats are usually 0..1 already; 0..100 scales down.
    fn unit(v: f32) -> f32 {
        if v > 1.0 {
            v / 100.0
        } else {
            v
        }
    }
    let mut cfg = BrushConfig::default();
    let mut mapped: Vec<String> = Vec::new();
    let mut ignored = 0usize;
    let mut tip_file: Option<String> = None;
    for (key, val) in &named {
        let mapped_now = if key.contains("brushsize") || key == "size" || key.contains("diameter") {
            num(val).map(|v| {
                cfg.size = v.clamp(0.5, 500.0);
                format!("size {v:.1}")
            })
        } else if key.contains("opacity") || key.contains("flow") {
            num(val).map(|v| {
                cfg.opacity = unit(v).clamp(0.0, 1.0);
                format!("opacity {v}")
            })
        } else if key.contains("spacing") {
            num(val).map(|v| {
                cfg.spacing = unit(v).clamp(0.05, 1.0);
                format!("spacing {v}")
            })
        } else if key.contains("softness") {
            num(val).map(|v| {
                cfg.hardness = (1.0 - unit(v)).clamp(0.0, 1.0);
                format!("softness {v}")
            })
        } else if key.contains("hardness") || key.contains("sharpness") {
            num(val).map(|v| {
                cfg.hardness = unit(v).clamp(0.0, 1.0);
                format!("hardness {v}")
            })
        } else if (key.contains("tip")
            || key.contains("mask")
            || key.contains("pattern")
            || key.contains("texture")
            || key.is_empty())
            && {
                let l = val.to_ascii_lowercase();
                l.ends_with(".png")
                    || l.ends_with(".gbr")
                    || l.ends_with(".jpg")
                    || l.ends_with(".webp")
            }
        {
            tip_file = Some(val.clone());
            Some(format!("tip ref {val}"))
        } else {
            None
        };
        match mapped_now {
            Some(m) => mapped.push(m),
            None => ignored += 1,
        }
    }
    // Resolve a referenced tip next to the .kpp.
    let mut tip = None;
    if let Some(rel) = tip_file {
        let sibling = path.parent().unwrap_or(Path::new(".")).join(&rel);
        if let Ok(bytes) = std::fs::read(&sibling) {
            if bytes.len() <= 8 * 1024 * 1024 {
                if let Ok(img) = image::load_from_memory(&bytes) {
                    let rgba = img.to_rgba8();
                    let (w, h) = image::GenericImageView::dimensions(&rgba);
                    let stem = sibling
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_else(|| "Preset tip".into());
                    tip = BrushTip::from_rgba(stem, w, h, &rgba.into_raw());
                }
            }
        }
        if tip.is_none() {
            mapped.push("tip ref (file not found — skipped)".into());
        }
    }
    if mapped.is_empty() {
        return Err(ForgeError::Corrupt(
            "no recognizable brush settings in this .kpp (not a paintop preset?)".into(),
        ));
    }
    cfg = cfg.sanitized();
    cfg.tip = tip;
    let name = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "Preset brush".into());
    Ok(ImportedBrush {
        preset: BrushPreset {
            name: name.clone(),
            tool: BrushTool::Brush,
            config: cfg,
        },
        report: format!(
            "'{}': mapped {} ({}) + {} ignored (app-only dynamics).",
            name,
            mapped.len(),
            mapped.join(", "),
            ignored
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn test_doc() -> Document {
        let mut d = Document::new(32, 24).unwrap();
        d.fill_active_layer([10, 200, 30, 255]);
        d.add_layer(Some("Top".into()));
        let idx = d.active;
        // paint a red square in top layer
        for y in 4..12 {
            for x in 4..12 {
                let i = (y * 32 + x) * 4;
                d.layers[idx].pixels[i..i + 4].copy_from_slice(&[255, 0, 0, 200]);
            }
        }
        d.layers[idx].blend = BlendMode::Multiply;
        d
    }

    #[test]
    fn native_roundtrip() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("t.doodl");
        let doc = test_doc();
        save_native(&doc, &p).unwrap();
        let back = load_native(&p).unwrap();
        assert_eq!(back.width, doc.width);
        assert_eq!(back.height, doc.height);
        assert_eq!(back.layers.len(), doc.layers.len());
        for (a, b) in doc.layers.iter().zip(back.layers.iter()) {
            assert_eq!(a.name, b.name);
            assert_eq!(a.visible, b.visible);
            assert_eq!(a.blend, b.blend);
            assert!((a.opacity - b.opacity).abs() < 1e-6);
            assert_eq!(a.pixels, b.pixels);
        }
    }

    /// Projects saved as `.cfp` before the rename use the same container, so
    /// they must keep loading from the legacy extension.
    #[test]
    fn native_loads_legacy_cfp_extension() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("old.cfp");
        let doc = test_doc();
        save_native(&doc, &p).unwrap();
        let back = load_native(&p).unwrap();
        assert_eq!(back.layers.len(), doc.layers.len());
    }

    #[test]
    fn native_roundtrip_keeps_groups_and_masks() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("groups.doodl");
        let mut doc = test_doc();
        doc.add_layer(None);
        doc.new_group(1).unwrap();
        let mask: Vec<u8> = (0..32 * 24).map(|i| (i % 256) as u8).collect();
        doc.set_mask(0, mask.clone()).unwrap();
        doc.set_mask_enabled(0, false).unwrap();
        save_native(&doc, &p).unwrap();
        let back = load_native(&p).unwrap();
        assert_eq!(back.layers.len(), doc.layers.len());
        for (a, b) in doc.layers.iter().zip(back.layers.iter()) {
            assert_eq!(a.is_group, b.is_group);
            assert_eq!(a.parent, b.parent);
            assert_eq!(a.mask, b.mask);
            assert_eq!(a.mask_enabled, b.mask_enabled);
        }
        assert_eq!(back.layers[0].mask.as_deref(), Some(mask.as_slice()));
        assert!(!back.layers[0].mask_enabled);
    }

    #[test]
    fn native_roundtrip_keeps_clipping() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("clip.doodl");
        let mut doc = test_doc();
        doc.add_layer(None);
        doc.set_clip_to_below(1, true).unwrap();
        save_native(&doc, &p).unwrap();
        let back = load_native(&p).unwrap();
        assert!(!back.layers[0].clip_to_below);
        assert!(back.layers[1].clip_to_below);
    }

    #[test]
    fn png_roundtrip_dims() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("out.png");
        let doc = test_doc();
        export_png(&doc, &p).unwrap();
        let img = image::open(&p).unwrap();
        assert_eq!(img.dimensions(), (32, 24));
        // PNG preserves translucency: composite alpha should be 255 here
        // (both layers opaque-ish) — just check file non-empty.
        assert!(std::fs::metadata(&p).unwrap().len() > 100);
    }

    #[test]
    fn jpeg_export_valid() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("out.jpg");
        let doc = test_doc();
        export_jpeg(&doc, &p, 85).unwrap();
        let img = image::open(&p).unwrap();
        assert_eq!(img.dimensions(), (32, 24));
    }

    #[test]
    fn corrupt_file_safe_error() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("bad.cfp");
        std::fs::write(&p, b"this is not a zip at all").unwrap();
        let r = load_native(&p);
        assert!(r.is_err());
        let msg = r.unwrap_err().to_string();
        assert!(msg.contains("corrupt") || msg.contains("archive"));
    }

    #[test]
    fn wrong_dims_rejected() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("bad2.cfp");
        // Build a zip with mismatched manifest/PNG dims.
        let f = File::create(&p).unwrap();
        let mut zip = zip::ZipWriter::new(f);
        let opts = zip::write::FileOptions::default();
        let manifest = serde_json::json!({
            "version": 1, "app": "test", "width": 8, "height": 8,
            "layers": [{"id": uuid::Uuid::new_v4(), "name": "L", "visible": true, "opacity": 1.0, "blend": "Normal"}]
        });
        zip.start_file("manifest.json", opts).unwrap();
        zip.write_all(serde_json::to_string(&manifest).unwrap().as_bytes())
            .unwrap();
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255]));
        let mut buf = Vec::new();
        {
            let enc = image::codecs::png::PngEncoder::new(&mut buf);
            enc.write_image(&img, 4, 4, image::ExtendedColorType::Rgba8)
                .unwrap();
        }
        zip.start_file("layer_0.png", opts).unwrap();
        zip.write_all(&buf).unwrap();
        zip.finish().unwrap();
        let r = load_native(&p);
        assert!(r.is_err());
    }

    #[test]
    fn computed_abr_tip_is_a_soft_disc_and_ellipse_by_roundness() {
        let disc = brushkit::abr::ComputedGeometry {
            diameter_px: Some(600.0),
            hardness_pct: Some(50.0),
            angle_deg: None,
            roundness_pct: Some(100.0),
        };
        let (w, h, a) = synth_computed_tip(&disc);
        assert_eq!((w, h), (128, 128));
        assert_eq!(a.len(), 128 * 128);
        // Centre is opaque, corners are empty, and the falloff is monotone.
        assert_eq!(a[64 * 128 + 64], 255);
        assert_eq!(a[0], 0);
        assert!(a[64 * 128 + 96] >= a[64 * 128 + 120]);

        let ellipse = brushkit::abr::ComputedGeometry {
            roundness_pct: Some(50.0),
            ..disc
        };
        let (_, eh, _) = synth_computed_tip(&ellipse);
        assert_eq!(eh, 64);
    }

    #[test]
    fn does_not_truncate_on_failed_save() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("doc.doodl");
        let doc = test_doc();
        save_native(&doc, &p).unwrap();
        let before = std::fs::read(&p).unwrap();
        // Attempt to save an invalid doc (simulate by corrupting in memory?
        // Instead save to a path whose parent is a file).
        let bad_parent = dir.path().join("file_as_dir");
        std::fs::write(&bad_parent, b"x").unwrap();
        let bad_path = bad_parent.join("doc.doodl");
        assert!(save_native(&doc, &bad_path).is_err());
        // Original untouched.
        assert_eq!(std::fs::read(&p).unwrap(), before);
    }

    fn tipped_cfg() -> BrushConfig {
        let mut cfg = BrushConfig {
            size: 42.0,
            opacity: 0.8,
            hardness: 0.3,
            spacing: 0.2,
            color: [12, 34, 56, 200],
            pressure_size: true,
            pressure_opacity: false,
            min_size: 0.25,
            min_opacity: 0.1,
            pressure_sensitivity: 1.8,
            jitter: 0.4,
            hue_jitter: 0.3,
            sat_jitter: 0.2,
            val_jitter: 0.1,
            edge_boost: 0.5,
            ..Default::default()
        };
        cfg.tip = Some(BrushTip {
            name: "t".into(),
            w: 4,
            h: 4,
            alpha: vec![
                0, 0, 0, 0, //
                0, 255, 255, 0, //
                0, 255, 255, 0, //
                0, 0, 0, 0,
            ],
            rotation: 0.75,
        });
        cfg
    }

    #[test]
    fn brush_bundle_roundtrip() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("ink.dbrush");
        let cfg = tipped_cfg();
        save_brush_bundle("Ink", BrushTool::Brush, &cfg, &p).unwrap();
        let back = load_brush_bundle(&p).unwrap();
        assert_eq!(back.preset.name, "Ink");
        assert_eq!(back.preset.tool, BrushTool::Brush);
        let c = &back.preset.config;
        assert!((c.size - 42.0).abs() < 1e-6);
        assert!((c.jitter - 0.4).abs() < 1e-6);
        assert!((c.edge_boost - 0.5).abs() < 1e-6);
        let tip = c.tip.as_ref().expect("tip round trips");
        assert_eq!((tip.w, tip.h), (4, 4));
        assert_eq!(tip.alpha[5], 255);
        assert_eq!(tip.alpha[0], 0);
    }

    /// The whole point of the bundle: every parameter and the real tip must
    /// survive export -> import, not just a preview of the stroke. Anything
    /// dropped here made re-imported brushes behave like a stamp of the
    /// preview image instead of the original brush.
    #[test]
    fn brush_bundle_roundtrips_the_full_config() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("full.dbrush");
        let cfg = tipped_cfg();
        save_brush_bundle("Full", BrushTool::Eraser, &cfg, &p).unwrap();
        let back = load_brush_bundle(&p).unwrap();
        assert_eq!(back.preset.tool, BrushTool::Eraser);
        let c = &back.preset.config;
        assert!((c.opacity - 0.8).abs() < 1e-6);
        assert!((c.hardness - 0.3).abs() < 1e-6);
        assert!((c.spacing - 0.2).abs() < 1e-6);
        assert_eq!(c.color, cfg.color, "color round trips");
        assert!(c.pressure_size && !c.pressure_opacity);
        assert!((c.min_size - 0.25).abs() < 1e-6, "min size round trips");
        assert!((c.min_opacity - 0.1).abs() < 1e-6, "min opacity round trips");
        assert!(
            (c.pressure_sensitivity - 1.8).abs() < 1e-6,
            "pressure response round trips"
        );
        assert!((c.stabilizer - cfg.stabilizer).abs() < 1e-6);
        assert!((c.hue_jitter - 0.3).abs() < 1e-6, "hue jitter round trips");
        assert!((c.sat_jitter - 0.2).abs() < 1e-6, "sat jitter round trips");
        assert!((c.val_jitter - 0.1).abs() < 1e-6, "val jitter round trips");
        let tip = c.tip.as_ref().expect("the real tip round trips");
        assert_eq!(tip.name, "t");
        assert_eq!(tip.alpha, cfg.tip.as_ref().unwrap().alpha);
        assert!((tip.rotation - 0.75).abs() < 1e-6, "tip angle round trips");
    }

    /// Bundles written by the first release (v1: flat fields only, no tip
    /// name/rotation) must keep loading with the old semantics. Legacy
    /// `.cfbrush` files are still accepted under the new `.dbrush` name rules.
    #[test]
    fn brush_bundle_reads_v1_bundles() {
        use std::io::Write;
        let dir = tempdir().unwrap();
        let p = dir.path().join("legacy.cfbrush");
        let f = File::create(&p).unwrap();
        let mut zip = zip::ZipWriter::new(f);
        let opts = zip::write::FileOptions::default();
        let v1 = serde_json::json!({
            "version": 1,
            "name": "Legacy",
            "tool": "pencil",
            "size": 30.0,
            "opacity": 0.5,
            "hardness": 0.4,
            "spacing": 0.25,
            "stabilizer": 0.35,
            "jitter": 0.2,
            "edge_boost": 0.0,
            "pressure_size": false,
            "pressure_opacity": true,
            "has_tip": false,
        });
        zip.start_file("brush.json", opts).unwrap();
        zip.write_all(serde_json::to_string(&v1).unwrap().as_bytes())
            .unwrap();
        zip.finish().unwrap();
        let back = load_brush_bundle(&p).unwrap();
        assert_eq!(back.preset.name, "Legacy");
        assert_eq!(back.preset.tool, BrushTool::Pencil);
        let c = &back.preset.config;
        assert!((c.size - 30.0).abs() < 1e-6);
        assert!((c.opacity - 0.5).abs() < 1e-6);
        assert!((c.hardness - 0.4).abs() < 1e-6);
        assert!((c.spacing - 0.25).abs() < 1e-6);
        assert!(!c.pressure_size && c.pressure_opacity);
        assert!(c.tip.is_none());
        // Future versions are still refused with an honest message.
        let p2 = dir.path().join("future.cfbrush");
        let f2 = File::create(&p2).unwrap();
        let mut zip2 = zip::ZipWriter::new(f2);
        zip2.start_file("brush.json", opts).unwrap();
        zip2.write_all(br#"{"version": 99, "name": "x", "tool": "brush"}"#)
            .unwrap();
        zip2.finish().unwrap();
        let msg = load_brush_bundle(&p2).unwrap_err().to_string();
        assert!(msg.contains("v99"), "{msg}");
    }

    #[test]
    fn brush_bundle_no_tip_roundtrip() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("plain.dbrush");
        save_brush_bundle("Plain", BrushTool::Pencil, &BrushConfig::default(), &p).unwrap();
        let back = load_brush_bundle(&p).unwrap();
        assert_eq!(back.preset.tool, BrushTool::Pencil);
        assert!(back.preset.config.tip.is_none());
    }

    #[test]
    fn kpp_generic_parse() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("chalk.kpp");
        std::fs::write(
            &p,
            r#"<?xml version="1.0"?>
<Preset>
  <param name="BrushSize" value="32"/>
  <param name="Opacity" value="0.75"/>
  <param name="Spacing" value="0.3"/>
  <param name="Softness" value="0.6"/>
  <param name="SmudgeLength" value="0.9"/>
  <param name="MaskType" value="tip.png"/>
</Preset>"#,
        )
        .unwrap();
        // tip.png sibling exists and is a usable stamp.
        let tip_img = image::RgbaImage::from_pixel(4, 4, image::Rgba([0, 0, 0, 255]));
        tip_img.save(dir.path().join("tip.png")).unwrap();
        let back = load_brush_bundle(&p).unwrap();
        let c = &back.preset.config;
        assert!((c.size - 32.0).abs() < 1e-6);
        assert!((c.opacity - 0.75).abs() < 1e-6);
        assert!((c.spacing - 0.3).abs() < 1e-6);
        assert!((c.hardness - 0.4).abs() < 1e-6);
        assert!(c.tip.is_some());
        assert!(back.report.contains("mapped 5"));
        assert!(back.report.contains("1 ignored"));
    }

    #[test]
    fn kpp_empty_is_error() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("empty.kpp");
        std::fs::write(&p, "<Preset></Preset>").unwrap();
        assert!(load_brush_bundle(&p).is_err());
    }

    #[test]
    fn proprietary_brushes_rejected_with_workaround() {
        // Formats with no open reader get an honest per-format
        // workaround message.
        for (name, needle) in [
            ("x.tos", "legacy"),
            ("x.gbr", "Unsupported brush file"),
        ] {
            let err = unsupported_brush_error(Path::new(name)).to_string();
            assert!(err.contains(needle), "{name}: {err}");
            assert!(err.contains("PNG"), "{name}: {err}");
        }
        // Supported packs still fail cleanly on a missing file.
        for name in ["x.abr", "x.brushset", "x.sut"] {
            assert!(load_brush_bundle(Path::new(name)).is_err(), "{name}");
        }
    }

    #[test]
    fn sut_roundtrip_import() {
        // A tiny 4x4 checkerboard PNG stamp.
        let mut png: Vec<u8> = Vec::new();
        {
            let img = image::RgbaImage::from_fn(4, 4, |x, y| {
                if (x + y) % 2 == 0 {
                    image::Rgba([255, 255, 255, 255])
                } else {
                    image::Rgba([0, 0, 0, 255])
                }
            });
            image::DynamicImage::ImageRgba8(img)
                .write_to(
                    &mut std::io::Cursor::new(&mut png),
                    image::ImageFormat::Png,
                )
                .unwrap();
        }
        // MaterialFile.FileData shape: a tar archive of PNGs.
        let mut tar_bytes: Vec<u8> = Vec::new();
        {
            let mut ar = tar::Builder::new(&mut tar_bytes);
            let mut header = tar::Header::new_gnu();
            header.set_size(png.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            ar.append_data(&mut header, "tip.png", &png[..])
                .unwrap();
            ar.finish().unwrap();
        }
        let dir = tempdir().unwrap();
        let p = dir.path().join("tool.sut");
        {
            let conn = rusqlite::Connection::open(&p).unwrap();
            conn.execute_batch(
                "CREATE TABLE Node (NodeName TEXT, NodeVariantId INTEGER);
                 CREATE TABLE Variant (brushSize REAL, brushSpacing REAL, brushOpacity REAL, sizeEffector BLOB);
                 INSERT INTO Node (NodeName, NodeVariantId) VALUES ('CSP Test Brush', 1);
                 INSERT INTO Variant (brushSize, brushSpacing, brushOpacity, sizeEffector)
                 VALUES (64.0, 25.0, 80.0, x'00000010');",
            )
            .unwrap();
            conn.execute(
                "CREATE TABLE MaterialFile (_PW_ID INTEGER, FileData BLOB)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO MaterialFile (_PW_ID, FileData) VALUES (1, ?1)",
                rusqlite::params![&tar_bytes],
            )
            .unwrap();
        }
        let r = import_sut(&p).expect("sut imports");
        assert_eq!(r.presets.len(), 1);
        assert_eq!(r.presets[0].name, "CSP Test Brush");
        assert!((r.presets[0].config.size - 64.0).abs() < 0.01);
        assert!((r.presets[0].config.spacing - 0.25).abs() < 0.001);
        assert!((r.presets[0].config.opacity - 0.8).abs() < 0.001);
        assert!(r.presets[0].config.pressure_size);
        assert!(!r.presets[0].config.pressure_opacity);
        assert!(r.presets[0].config.tip.is_some());
        assert!(r.report.contains(".sut:"));
        // A non-SQLite file is rejected cleanly.
        let bad = dir.path().join("bad.sut");
        std::fs::write(&bad, b"definitely not a database").unwrap();
        assert!(import_sut(&bad).is_err());
    }

    #[test]
    fn procreate_settings_map_onto_engine() {
        let mut cfg = BrushConfig::default();
        let s = crate::procreate::ProcreateSettings {
            spacing: Some(0.3),
            opacity: Some(0.75),
            size: Some(0.5),
            size_jitter: Some(0.2),
            smoothing: Some(0.4),
            pressure_size: Some(1.0),
            pressure_opacity: Some(0.0),
            ..Default::default()
        };
        apply_procreate_settings(&mut cfg, &s);
        assert!((cfg.spacing - 0.3).abs() < 1e-6);
        assert!((cfg.opacity - 0.75).abs() < 1e-6);
        assert!((cfg.size - (0.5 * 96.0 + 4.0)).abs() < 1e-6);
        assert!((cfg.jitter - 0.1).abs() < 1e-6, "jitter folds in");
        assert!((cfg.stabilizer - 0.4).abs() < 1e-6);
        assert!(cfg.pressure_size);
        assert!(!cfg.pressure_opacity, "0 disables pressure opacity");
    }

    #[test]
    fn procreate_archives_found_by_folder() {
        use std::io::Write;
        // Two brushes, each in its own folder holding a Brush.archive.
        let a = crate::procreate::testutil::silica_bplist(&[("spacing", 0.2)]);
        let b = crate::procreate::testutil::silica_bplist(&[("spacing", 0.9)]);
        let mut buf: Vec<u8> = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            let opt = zip::write::FileOptions::default();
            let _ = zw.add_directory("BrushA/", opt);
            zw.start_file("BrushA/Brush.archive", opt).unwrap();
            zw.write_all(&a).unwrap();
            zw.start_file("BrushA/Shape.png", opt).unwrap();
            zw.write_all(b"notapng").unwrap();
            let _ = zw.add_directory("BrushB/", opt);
            zw.start_file("BrushB/Brush.archive", opt).unwrap();
            zw.write_all(&b).unwrap();
            zw.start_file("BrushB/Shape.png", opt).unwrap();
            zw.write_all(b"notapng").unwrap();
            zw.finish().unwrap();
        }
        let found = procreate_archives(&buf);
        assert_eq!(found.len(), 2, "one archive per brush folder");
        assert_eq!(found[0].0, "BrushA");
        assert_eq!(found[1].0, "BrushB");
        let s0 = crate::procreate::parse_settings(&found[0].1);
        let s1 = crate::procreate::parse_settings(&found[1].1);
        assert!((s0.spacing.unwrap() - 0.2).abs() < 1e-6);
        assert!((s1.spacing.unwrap() - 0.9).abs() < 1e-6);
    }

    #[test]
    fn abr_descriptor_maps_to_preset() {
        let mut desc = brushkit::abr::BrushDescriptor::default();
        desc.diameter_px = Some(64.0);
        desc.spacing_pct = Some(25.0);
        desc.noise = true;
        desc.wet_edges = true;
        // 8x8 tip with a white square in the middle.
        let mut alpha = vec![0u8; 64];
        for y in 2..6 {
            for x in 2..6 {
                alpha[y * 8 + x] = 255;
            }
        }
        let (preset, tip) =
            abr_brush_to_preset("Test".into(), 8, 8, alpha, &desc)
                .expect("valid tip maps");
        assert_eq!(preset.name, "Test");
        assert!((preset.config.size - 64.0).abs() < 0.01);
        assert!((preset.config.spacing - 0.25).abs() < 0.001);
        assert!(preset.config.jitter > 0.0, "noise folds into jitter");
        assert!(preset.config.edge_boost > 0.0, "wet edges become deposit");
        assert!(preset.config.pressure_size);
        assert!(preset.config.tip.is_some());
        assert_eq!(tip.w, 8);
        assert_eq!(tip.h, 8);
        assert_eq!(tip.alpha.len(), 64);
        // Blank tips are rejected.
        assert!(abr_brush_to_preset(
            "Blank".into(),
            8,
            8,
            vec![0u8; 64],
            &desc
        )
        .is_none());
    }

    #[test]
    fn abr_color_dynamics_map_to_jitter() {
        // Photoshop color dynamics ("color variation") must land on the
        // engine's hue/sat/val jitter, scaled 0..100% -> 0..1.
        let mut desc = brushkit::abr::BrushDescriptor::default();
        desc.use_color_dynamics = true;
        desc.color_hue_jitter_pct = Some(50.0);
        desc.color_saturation_jitter_pct = Some(20.0);
        desc.color_brightness_jitter_pct = Some(10.0);
        let mut alpha = vec![0u8; 64];
        for y in 2..6 {
            for x in 2..6 {
                alpha[y * 8 + x] = 255;
            }
        }
        let (preset, _) =
            abr_brush_to_preset("Dyn".into(), 8, 8, alpha.clone(), &desc).expect("maps");
        let c = &preset.config;
        assert!((c.hue_jitter - 0.5).abs() < 1e-6, "hue {}", c.hue_jitter);
        assert!((c.sat_jitter - 0.2).abs() < 1e-6, "sat {}", c.sat_jitter);
        assert!((c.val_jitter - 0.1).abs() < 1e-6, "val {}", c.val_jitter);
        // Panel off (or values absent, as in legacy v1/2 packs): zeros.
        desc.use_color_dynamics = false;
        let (plain, _) =
            abr_brush_to_preset("Plain".into(), 8, 8, alpha.clone(), &desc).expect("maps");
        assert_eq!(plain.config.hue_jitter, 0.0);
        assert_eq!(plain.config.sat_jitter, 0.0);
        assert_eq!(plain.config.val_jitter, 0.0);
        let mut off = brushkit::abr::BrushDescriptor::default();
        off.use_color_dynamics = true; // gate on, values unparseable/absent
        let (absent, _) = abr_brush_to_preset("Absent".into(), 8, 8, alpha, &off)
            .expect("maps");
        assert_eq!(absent.config.hue_jitter, 0.0);
    }

    #[test]
    fn abr_authored_angle_is_counter_clockwise_inverted() {
        // Photoshop angles turn counter-clockwise; the engine turns
        // clockwise for positive angles (screen y grows down), so the
        // imported rotation must be negated or tips sit mirrored.
        let mut desc = brushkit::abr::BrushDescriptor::default();
        desc.shape_angle_deg = Some(90.0);
        let mut alpha = vec![0u8; 64];
        for y in 2..6 {
            for x in 2..6 {
                alpha[y * 8 + x] = 255;
            }
        }
        let (_, tip) = abr_brush_to_preset("Angled".into(), 8, 8, alpha, &desc).unwrap();
        assert!(
            (tip.rotation + std::f32::consts::FRAC_PI_2).abs() < 1e-4,
            "PS 90 deg CCW -> engine -90 deg, got {}",
            tip.rotation
        );
    }
}
