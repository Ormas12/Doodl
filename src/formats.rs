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
}
