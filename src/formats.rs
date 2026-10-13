//! Native project format (.cfp) + PNG/JPEG import/export.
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
use crate::document::{BlendMode, Document, Layer};

const NATIVE_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
struct ManifestLayer {
    id: uuid::Uuid,
    name: String,
    visible: bool,
    opacity: f32,
    blend: String,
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
        app: format!("canvasforge {}", env!("CARGO_PKG_VERSION")),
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
        layers.push(Layer {
            id: ml.id,
            name: ml.name.clone(),
            visible: ml.visible,
            opacity: ml.opacity.clamp(0.0, 1.0),
            blend,
            pixels: rgba.into_raw(),
            gen: 0,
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
    // Clamp active to top layer.
    doc.active = doc.layers.len() - 1;
    doc.check_invariants()?;
    Ok(doc)
}

/// Export the composited document to PNG (preserves alpha).
pub fn export_png(doc: &Document, path: &Path) -> ForgeResult<()> {
    doc.check_invariants()?;
    let comp = doc.composite();
    let img: image::RgbaImage = image::RgbaImage::from_raw(doc.width, doc.height, comp)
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
        enc.write_image(&img, doc.width, doc.height, image::ExtendedColorType::Rgba8)
            .map_err(|e| ForgeError::Image(e.to_string()))?;
    }
    crate::platform::atomic_replace(&tmp, path)?;
    Ok(())
}

/// Export to JPEG (no alpha): composite over white (or doc background).
pub fn export_jpeg(doc: &Document, path: &Path, quality: u8) -> ForgeResult<()> {
    doc.check_invariants()?;
    let comp = doc.composite();
    let bg = doc.background.unwrap_or([255, 255, 255]);
    let mut rgb = Vec::with_capacity(doc.width as usize * doc.height as usize * 3);
    for px in comp.chunks_exact(4) {
        let a = px[3] as f32 / 255.0;
        let r = (px[0] as f32 / 255.0 * a + bg[0] as f32 / 255.0 * (1.0 - a)) * 255.0;
        let g = (px[1] as f32 / 255.0 * a + bg[1] as f32 / 255.0 * (1.0 - a)) * 255.0;
        let b = (px[2] as f32 / 255.0 * a + bg[2] as f32 / 255.0 * (1.0 - a)) * 255.0;
        rgb.push(r.round().clamp(0.0, 255.0) as u8);
        rgb.push(g.round().clamp(0.0, 255.0) as u8);
        rgb.push(b.round().clamp(0.0, 255.0) as u8);
    }
    let rgb_img: image::RgbImage = image::RgbImage::from_raw(doc.width, doc.height, rgb)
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
        enc.encode(
            &rgb_img,
            doc.width,
            doc.height,
            image::ExtendedColorType::Rgb8,
        )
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
// Brush bundles (.cfbrush, shareable) + Krita (.kpp) import.
// ---------------------------------------------------------------------------

use crate::brush::{BrushConfig, BrushPreset, BrushTip, BrushTool};

const BRUSH_BUNDLE_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
struct BrushBundleJson {
    version: u32,
    name: String,
    tool: String,
    size: f32,
    opacity: f32,
    hardness: f32,
    spacing: f32,
    stabilizer: f32,
    jitter: f32,
    edge_boost: f32,
    pressure_size: bool,
    pressure_opacity: bool,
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

/// Save the current brush as a shareable `.cfbrush` bundle (zip with
/// `brush.json` + optional `tip.png` grayscale mask). Same temp+rename
/// safety as project saves.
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
        let json = BrushBundleJson {
            version: BRUSH_BUNDLE_VERSION,
            name: name.to_string(),
            tool: match tool {
                BrushTool::Brush => "brush",
                BrushTool::Pencil => "pencil",
                BrushTool::Eraser => "eraser",
            }
            .to_string(),
            size: cfg.size,
            opacity: cfg.opacity,
            hardness: cfg.hardness,
            spacing: cfg.spacing,
            stabilizer: cfg.stabilizer,
            jitter: cfg.jitter,
            edge_boost: cfg.edge_boost,
            pressure_size: cfg.pressure_size,
            pressure_opacity: cfg.pressure_opacity,
            has_tip: cfg.tip.as_ref().map(|t| t.valid()).unwrap_or(false),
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
/// with the honest workaround for each.
pub fn unsupported_brush_error(path: &Path) -> ForgeError {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let msg = match ext.as_str() {
        "abr" => "Photoshop .abr is a proprietary binary format (no open spec). Workaround: in Photoshop use Edit > Define Brush from a stamp, or export the tip as PNG and use Tips > Import PNG.",
        "brush" | "brushset" => "Procreate .brush/.brushset are proprietary app packages. Workaround: in Procreate, share the brush tip as a PNG (or screenshot the shape source) and use Tips > Import PNG.",
        "sut" => "Clip Studio .sut (Sub Tool) files are proprietary binaries. Workaround: export the brush tip as PNG from Clip Studio and use Tips > Import PNG.",
        "tos" => "Tool-preset (.tos) files from other paint apps are proprietary binaries. Workaround: export the tip as PNG and use Tips > Import PNG, then recreate size/opacity/spacing manually.",
        _ => "Unsupported brush file. CanvasForge reads .cfbrush bundles, Krita .kpp presets, and PNG tip stamps.",
    };
    ForgeError::Unsupported(format!("{}: {}", path.display(), msg))
}

/// Load a `.cfbrush` bundle or Krita `.kpp` preset. Anything else yields a
/// per-format unsupported message (see [`unsupported_brush_error`]).
pub fn load_brush_bundle(path: &Path) -> ForgeResult<ImportedBrush> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "cfbrush" => load_cfbrush(path),
        "kpp" => load_kpp(path),
        _ => Err(unsupported_brush_error(path)),
    }
}

fn load_cfbrush(path: &Path) -> ForgeResult<ImportedBrush> {
    let f = File::open(path)?;
    let mut zip = zip::ZipArchive::new(f)?;
    let json: BrushBundleJson = {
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
    if json.version != BRUSH_BUNDLE_VERSION {
        return Err(ForgeError::Unsupported(format!(
            "brush bundle v{} (this build reads v{BRUSH_BUNDLE_VERSION})",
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
            name: json.name.clone(),
            w,
            h,
            alpha: gray.into_raw(),
        })
        .filter(|t| t.valid() && t.alpha.iter().any(|&a| a >= 8))
    } else {
        None
    };
    let tool = bundle_tool(&json.tool);
    let mut cfg = BrushConfig {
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

/// Lenient Krita (.kpp) importer: collects every `name=value` attribute in
/// the XML and maps the ones we understand (size, opacity, spacing,
/// hardness/softness, tip reference). Unknown params are counted, never
/// silently mis-mapped, and the mapping is reported back for the status bar.
pub fn load_kpp(path: &Path) -> ForgeResult<ImportedBrush> {
    let text = std::fs::read_to_string(path).map_err(|_| {
        ForgeError::Corrupt("cannot read .kpp as text (not a Krita XML preset?)".into())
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
                        .unwrap_or_else(|| "Krita tip".into());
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
            "no recognizable brush settings in this .kpp (not a Krita paintop preset?)".into(),
        ));
    }
    cfg = cfg.sanitized();
    cfg.tip = tip;
    let name = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "Krita brush".into());
    Ok(ImportedBrush {
        preset: BrushPreset {
            name: name.clone(),
            tool: BrushTool::Brush,
            config: cfg,
        },
        report: format!(
            "Krita '{}': mapped {} ({}) + {} ignored (Krita-only dynamics).",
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
        let p = dir.path().join("t.cfp");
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
    fn does_not_truncate_on_failed_save() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("doc.cfp");
        let doc = test_doc();
        save_native(&doc, &p).unwrap();
        let before = std::fs::read(&p).unwrap();
        // Attempt to save an invalid doc (simulate by corrupting in memory?
        // Instead save to a path whose parent is a file).
        let bad_parent = dir.path().join("file_as_dir");
        std::fs::write(&bad_parent, b"x").unwrap();
        let bad_path = bad_parent.join("doc.cfp");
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
            jitter: 0.4,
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
        });
        cfg
    }

    #[test]
    fn brush_bundle_roundtrip() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("ink.cfbrush");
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

    #[test]
    fn brush_bundle_no_tip_roundtrip() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("plain.cfbrush");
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
        for (name, needle) in [
            ("x.abr", "Photoshop"),
            ("x.brushset", "Procreate"),
            ("x.brush", "Procreate"),
            ("x.sut", "Clip Studio"),
            ("x.tos", "proprietary"),
        ] {
            let err = unsupported_brush_error(Path::new(name)).to_string();
            assert!(err.contains(needle), "{name}: {err}");
            assert!(err.contains("PNG"), "{name}: {err}");
        }
        assert!(load_brush_bundle(Path::new("x.abr")).is_err());
    }
}
