use fontdue::{Font, FontSettings, Metrics};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug)]
pub struct TextBitmap {
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
}

impl TextBitmap {
    fn empty() -> Self {
        TextBitmap {
            w: 0,
            h: 0,
            rgba: Vec::new(),
        }
    }
}

const MIN_PX: f32 = 1.0;
const MAX_PX: f32 = 1000.0;

struct PlacedGlyph {
    pen_x: f32,
    metrics: Metrics,
    coverage: Vec<u8>,
}

struct Line {
    glyphs: Vec<PlacedGlyph>,
    width: f32,
}

fn load_font(font_bytes: &[u8]) -> Result<Font, String> {
    Font::from_bytes(font_bytes, FontSettings::default())
        .map_err(|e| format!("invalid font: {e}"))
}

fn clamp_size(size_px: f32) -> f32 {
    if size_px.is_nan() {
        MIN_PX
    } else {
        size_px.clamp(MIN_PX, MAX_PX)
    }
}

/// Returns `(ascent, line_height)` for the given size.
fn vertical_metrics(font: &Font, size: f32) -> (f32, f32) {
    let lm = font.horizontal_line_metrics(size);
    let line_h = lm
        .map(|m| m.new_line_size)
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(size * 1.2);
    let ascent = lm
        .map(|m| m.ascent)
        .filter(|v| v.is_finite())
        .unwrap_or(size * 0.8);
    (ascent, line_h)
}

fn layout_line(font: &Font, line: &str, size: f32) -> Line {
    let mut glyphs = Vec::with_capacity(line.chars().count());
    let mut pen = 0.0f32;
    let mut prev: Option<u16> = None;
    for ch in line.chars() {
        let index = font.lookup_glyph_index(ch);
        if let Some(left) = prev {
            pen += font.horizontal_kern_indexed(left, index, size).unwrap_or(0.0);
        }
        let (metrics, coverage) = font.rasterize_indexed(index, size);
        let advance = metrics.advance_width;
        glyphs.push(PlacedGlyph {
            pen_x: pen,
            metrics,
            coverage,
        });
        pen += advance;
        prev = Some(index);
    }
    Line { glyphs, width: pen }
}

fn blit_glyph(
    rgba: &mut [u8],
    w: usize,
    h: usize,
    glyph: &PlacedGlyph,
    baseline: f32,
    shift: f32,
    color: [u8; 3],
) {
    let m = &glyph.metrics;
    if m.width == 0 || m.height == 0 {
        return;
    }
    let origin_x = (glyph.pen_x + shift).round() as i64 + m.xmin as i64;
    let top = baseline.round() as i64 - (m.ymin as i64 + m.height as i64);
    for gy in 0..m.height {
        let y = top + gy as i64;
        if y < 0 || y >= h as i64 {
            continue;
        }
        for gx in 0..m.width {
            let cov = glyph.coverage[gy * m.width + gx];
            if cov == 0 {
                continue;
            }
            let x = origin_x + gx as i64;
            if x < 0 || x >= w as i64 {
                continue;
            }
            let idx = (y as usize * w + x as usize) * 4;
            rgba[idx] = color[0];
            rgba[idx + 1] = color[1];
            rgba[idx + 2] = color[2];
            rgba[idx + 3] = rgba[idx + 3].max(cov);
        }
    }
}

/// Rasterizes `text` into a straight-alpha RGBA bitmap. Whitespace-only text yields a 0x0 bitmap.
pub fn rasterize(
    font_bytes: &[u8],
    text: &str,
    size_px: f32,
    color: [u8; 3],
    align: TextAlign,
) -> Result<TextBitmap, String> {
    let font = load_font(font_bytes)?;
    if text.trim().is_empty() {
        return Ok(TextBitmap::empty());
    }

    let size = clamp_size(size_px);
    let (ascent, line_h) = vertical_metrics(&font, size);
    let lines: Vec<Line> = text
        .split('\n')
        .map(|l| layout_line(&font, l.strip_suffix('\r').unwrap_or(l), size))
        .collect();

    let max_w = lines.iter().map(|l| l.width).fold(0.0f32, f32::max);
    let w = max_w.ceil() as usize;
    let h = (lines.len() as f32 * line_h).ceil() as usize;
    if w == 0 || h == 0 {
        return Ok(TextBitmap::empty());
    }

    let mut rgba = vec![0u8; w * h * 4];
    for (row, line) in lines.iter().enumerate() {
        let baseline = row as f32 * line_h + ascent;
        let shift = match align {
            TextAlign::Left => 0.0,
            TextAlign::Center => (max_w - line.width) / 2.0,
            TextAlign::Right => max_w - line.width,
        };
        for glyph in &line.glyphs {
            blit_glyph(&mut rgba, w, h, glyph, baseline, shift, color);
        }
    }

    Ok(TextBitmap { w, h, rgba })
}

/// Returns the line spacing in pixels for the font at `size_px`.
pub fn line_height(font_bytes: &[u8], size_px: f32) -> Result<f32, String> {
    let font = load_font(font_bytes)?;
    let (_, line_h) = vertical_metrics(&font, clamp_size(size_px));
    Ok(line_h)
}

/// Source-over composites `src` onto straight-alpha `dst` (`w` x `h`) with its
/// top-left corner at `(ox, oy)`. Pixels that fall outside `dst` are skipped.
pub fn composite_over(dst: &mut [u8], w: usize, h: usize, src: &TextBitmap, ox: i32, oy: i32) {
    for sy in 0..src.h {
        let dy = oy + sy as i32;
        if dy < 0 || dy >= h as i32 {
            continue;
        }
        for sx in 0..src.w {
            let dx = ox + sx as i32;
            if dx < 0 || dx >= w as i32 {
                continue;
            }
            let s = (sy * src.w + sx) * 4;
            let sa = src.rgba[s + 3] as u32;
            if sa == 0 {
                continue;
            }
            let d = (dy as usize * w + dx as usize) * 4;
            let da = dst[d + 3] as u32;
            let out_a = sa + da * (255 - sa) / 255;
            if out_a == 0 {
                continue;
            }
            for c in 0..3 {
                let sc = src.rgba[s + c] as u32;
                let dc = dst[d + c] as u32;
                let num = sc * sa * 255 + dc * da * (255 - sa) / 255;
                dst[d + c] = (num / (out_a * 255)).min(255) as u8;
            }
            dst[d + 3] = out_a.min(255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composite_over_blends_and_clips() {
        let src = TextBitmap {
            w: 2,
            h: 1,
            rgba: vec![200, 0, 0, 255, 0, 0, 0, 0],
        };
        let mut dst = vec![0u8, 0, 255, 255, 0, 0, 255, 255];
        composite_over(&mut dst, 2, 1, &src, 0, 0);
        assert_eq!(&dst[0..4], &[200, 0, 0, 255]);
        assert_eq!(&dst[4..8], &[0, 0, 255, 255]);

        let mut clipped = vec![0u8; 4];
        composite_over(&mut clipped, 1, 1, &src, 5, 5);
        assert_eq!(clipped, vec![0u8; 4]);
    }

    const RED: [u8; 3] = [255, 0, 0];

    fn system_font() -> Option<Vec<u8>> {
        let windir = std::env::var("WINDIR").ok()?;
        let path = std::path::PathBuf::from(windir)
            .join("Fonts")
            .join("arial.ttf");
        if !path.exists() {
            println!("arial.ttf not found at {}, skipping", path.display());
            return None;
        }
        std::fs::read(path).ok()
    }

    fn first_covered_x(bmp: &TextBitmap, rows: usize) -> Option<usize> {
        for y in 0..rows.min(bmp.h) {
            for x in 0..bmp.w {
                if bmp.rgba[(y * bmp.w + x) * 4 + 3] > 0 {
                    return Some(x);
                }
            }
        }
        None
    }

    #[test]
    fn invalid_bytes_is_err() {
        assert!(rasterize(b"not a font", "Hi", 32.0, RED, TextAlign::Left).is_err());
        assert!(line_height(b"not a font", 32.0).is_err());
    }

    #[test]
    fn empty_text_is_zero_size() {
        let Some(font) = system_font() else { return };
        let bmp = rasterize(&font, "", 32.0, RED, TextAlign::Left).unwrap();
        assert_eq!((bmp.w, bmp.h), (0, 0));
        assert!(bmp.rgba.is_empty());
    }

    #[test]
    fn hi_produces_coloured_pixels() {
        let Some(font) = system_font() else { return };
        let bmp = rasterize(&font, "Hi", 32.0, RED, TextAlign::Left).unwrap();
        assert!(bmp.w > 0 && bmp.h > 0);
        assert_eq!(bmp.rgba.len(), bmp.w * bmp.h * 4);
        let found = bmp
            .rgba
            .chunks_exact(4)
            .any(|p| p[3] > 0 && p[0..3] == RED);
        assert!(found, "expected a covered pixel with the requested colour");
    }

    #[test]
    fn two_lines_are_taller_than_one() {
        let Some(font) = system_font() else { return };
        let one = rasterize(&font, "Hi", 32.0, RED, TextAlign::Left).unwrap();
        let two = rasterize(&font, "Hi\nHi", 32.0, RED, TextAlign::Left).unwrap();
        assert!(two.h > one.h);
        let crlf = rasterize(&font, "Hi\r\nHi", 32.0, RED, TextAlign::Left).unwrap();
        assert_eq!((crlf.w, crlf.h), (two.w, two.h));
        assert_eq!(crlf.rgba, two.rgba);
    }

    #[test]
    fn alignment_shifts_shorter_line() {
        let Some(font) = system_font() else { return };
        let text = "A\nAAAA";
        let left = rasterize(&font, text, 32.0, RED, TextAlign::Left).unwrap();
        let center = rasterize(&font, text, 32.0, RED, TextAlign::Center).unwrap();
        let right = rasterize(&font, text, 32.0, RED, TextAlign::Right).unwrap();
        assert_ne!(left.rgba, center.rgba);
        assert_ne!(left.rgba, right.rgba);
        assert_ne!(center.rgba, right.rgba);

        let band = line_height(&font, 32.0).unwrap().ceil() as usize;
        let lx = first_covered_x(&left, band).unwrap();
        let cx = first_covered_x(&center, band).unwrap();
        assert!(cx > lx, "centred first line should start further right");
    }

    #[test]
    fn whitespace_only_is_zero_size() {
        let Some(font) = system_font() else { return };
        let bmp = rasterize(&font, "   ", 32.0, RED, TextAlign::Left).unwrap();
        assert_eq!((bmp.w, bmp.h), (0, 0));
        assert!(bmp.rgba.is_empty());
    }
}
