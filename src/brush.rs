//! Brush engine: dab rasterization, stroke interpolation, presets.
//!
//! Design: strokes are sequences of circular dabs with radial falloff
//! controlled by hardness. Spacing is a fraction of brush diameter.
//! Pressure (when the OS/windowing stack reports it) scales size and
//! opacity; otherwise pressure reads as 1.0. Tilt is reserved in the
//! sample type but not consumed yet — winit/eframe does not expose it,
//! so we do not claim tilt support in the UI.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum BrushTool {
    #[default]
    Brush,
    Pencil,
    Eraser,
}

impl BrushTool {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Brush => "Brush",
            Self::Pencil => "Pencil",
            Self::Eraser => "Eraser",
        }
    }

    pub fn is_eraser(&self) -> bool {
        matches!(self, Self::Eraser)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrushConfig {
    /// Diameter in canvas pixels.
    pub size: f32,
    /// 0..=1
    pub opacity: f32,
    /// 0 (soft) ..= 1 (hard edge)
    pub hardness: f32,
    /// Fraction of diameter between dabs, 0.01..=1.0
    pub spacing: f32,
    /// sRGB straight-alpha color.
    pub color: [u8; 4],
    pub pressure_size: bool,
    pub pressure_opacity: bool,
    /// 0 (no smoothing) .. 0.95 (heavy). Exponential moving average factor.
    pub stabilizer: f32,
}

impl Default for BrushConfig {
    fn default() -> Self {
        Self {
            size: 24.0,
            opacity: 1.0,
            hardness: 0.7,
            spacing: 0.15,
            color: [20, 20, 20, 255],
            pressure_size: true,
            pressure_opacity: true,
            stabilizer: 0.35,
        }
    }
}

impl BrushConfig {
    pub fn sanitized(&self) -> Self {
        let mut c = self.clone();
        c.size = c.size.clamp(0.5, 500.0);
        c.opacity = c.opacity.clamp(0.0, 1.0);
        c.hardness = c.hardness.clamp(0.0, 1.0);
        c.spacing = c.spacing.clamp(0.01, 1.0);
        c.stabilizer = c.stabilizer.clamp(0.0, 0.95);
        c
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrushPreset {
    pub name: String,
    pub tool: BrushTool,
    pub config: BrushConfig,
}

pub fn default_presets() -> Vec<BrushPreset> {
    vec![
        BrushPreset {
            name: "Soft Brush".into(),
            tool: BrushTool::Brush,
            config: BrushConfig {
                size: 48.0,
                hardness: 0.15,
                opacity: 0.9,
                spacing: 0.12,
                ..Default::default()
            },
        },
        BrushPreset {
            name: "Hard Brush".into(),
            tool: BrushTool::Brush,
            config: BrushConfig {
                size: 24.0,
                hardness: 0.9,
                opacity: 1.0,
                spacing: 0.15,
                ..Default::default()
            },
        },
        BrushPreset {
            name: "Pencil".into(),
            tool: BrushTool::Pencil,
            config: BrushConfig {
                size: 3.0,
                hardness: 1.0,
                opacity: 1.0,
                spacing: 0.1,
                pressure_size: false,
                pressure_opacity: false,
                stabilizer: 0.1,
                ..Default::default()
            },
        },
        BrushPreset {
            name: "Ink Pen".into(),
            tool: BrushTool::Brush,
            config: BrushConfig {
                size: 8.0,
                hardness: 0.85,
                opacity: 1.0,
                spacing: 0.08,
                stabilizer: 0.5,
                ..Default::default()
            },
        },
        BrushPreset {
            name: "Airbrush".into(),
            tool: BrushTool::Brush,
            config: BrushConfig {
                size: 96.0,
                hardness: 0.0,
                opacity: 0.25,
                spacing: 0.08,
                ..Default::default()
            },
        },
        BrushPreset {
            name: "Eraser".into(),
            tool: BrushTool::Eraser,
            config: BrushConfig {
                size: 48.0,
                hardness: 0.8,
                opacity: 1.0,
                spacing: 0.12,
                ..Default::default()
            },
        },
    ]
}

/// One rasterized dab.
#[derive(Debug, Clone, Copy)]
pub struct Dab {
    pub x: f32,
    pub y: f32,
    /// Effective diameter after pressure.
    pub size: f32,
    /// Effective opacity after pressure.
    pub opacity: f32,
    pub hardness: f32,
    pub color: [u8; 4],
    pub eraser: bool,
    pub pencil: bool,
}

/// Interpolate between two points so the gap is <= spacing_px.
pub fn interpolate_points(x0: f32, y0: f32, x1: f32, y1: f32, spacing_px: f32) -> Vec<(f32, f32)> {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let dist = (dx * dx + dy * dy).sqrt();
    if dist <= spacing_px || dist <= 1e-6 {
        return vec![(x1, y1)];
    }
    let steps = (dist / spacing_px).ceil() as usize;
    let mut out = Vec::with_capacity(steps);
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        out.push((x0 + dx * t, y0 + dy * t));
    }
    out
}

/// Exponential moving-average smoothing. `factor` 0 = no smoothing.
pub fn smooth_point(prev: (f32, f32), raw: (f32, f32), factor: f32) -> (f32, f32) {
    if factor <= 0.0 {
        return raw;
    }
    let f = factor.clamp(0.0, 0.95);
    (
        prev.0 * f + raw.0 * (1.0 - f),
        prev.1 * f + raw.1 * (1.0 - f),
    )
}

fn mask_alpha(dist01: f32, hardness: f32, pencil: bool) -> f32 {
    if dist01 >= 1.0 {
        return 0.0;
    }
    if pencil {
        return 1.0;
    }
    let h = hardness.clamp(0.0, 1.0);
    // Fully hard: solid disc with 1px AA rim. Fully soft: smooth cosine falloff.
    if h >= 0.999 {
        return if dist01 < 0.92 {
            1.0
        } else {
            (1.0 - dist01) / 0.08
        };
    }
    if h <= 0.001 {
        return 0.5 + 0.5 * (std::f32::consts::PI * dist01.min(1.0)).cos();
    }
    // General: inner solid radius = h*0.7, then smoothstep falloff.
    let inner = h * 0.7;
    if dist01 <= inner {
        1.0
    } else {
        let t = ((dist01 - inner) / (1.0 - inner)).clamp(0.0, 1.0);
        1.0 - (t * t * (3.0 - 2.0 * t))
    }
}

/// Rasterize one dab onto straight-alpha RGBA pixels.
pub fn apply_dab(pixels: &mut [u8], canvas_w: u32, canvas_h: u32, dab: &Dab) {
    if dab.size < 0.5 || dab.opacity <= 0.0 {
        return;
    }
    let radius = dab.size * 0.5;
    let x0 = ((dab.x - radius).floor() as i32).max(0);
    let y0 = ((dab.y - radius).floor() as i32).max(0);
    let x1 = ((dab.x + radius).ceil() as i32).min(canvas_w as i32 - 1);
    let y1 = ((dab.y + radius).ceil() as i32).min(canvas_h as i32 - 1);
    if x1 < x0 || y1 < y0 {
        return;
    }
    let w = canvas_w as usize;
    for py in y0..=y1 {
        for px in x0..=x1 {
            // Sample at pixel center.
            let dx = (px as f32 + 0.5 - dab.x) / radius;
            let dy = (py as f32 + 0.5 - dab.y) / radius;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist >= 1.0 {
                continue;
            }
            let m = mask_alpha(dist, dab.hardness, dab.pencil) * dab.opacity;
            if m <= 0.003 {
                continue;
            }
            let i = (py as usize * w + px as usize) * 4;
            if dab.eraser {
                // Dst-out: scale alpha (and premultiplied color implicitly).
                let da = pixels[i + 3] as f32 / 255.0;
                let new_a = da * (1.0 - m);
                if new_a <= 0.003 {
                    pixels[i] = 0;
                    pixels[i + 1] = 0;
                    pixels[i + 2] = 0;
                    pixels[i + 3] = 0;
                } else {
                    // Keep color, reduce alpha. Un-premultiply not needed
                    // since we store straight alpha.
                    pixels[i + 3] = (new_a * 255.0).round().clamp(0.0, 255.0) as u8;
                    if pixels[i + 3] == 0 {
                        pixels[i] = 0;
                        pixels[i + 1] = 0;
                        pixels[i + 2] = 0;
                    }
                }
            } else {
                let sa = (dab.color[3] as f32 / 255.0) * m;
                if sa <= 0.003 {
                    continue;
                }
                let sr = dab.color[0] as f32 / 255.0;
                let sg = dab.color[1] as f32 / 255.0;
                let sb = dab.color[2] as f32 / 255.0;
                let dr = pixels[i] as f32 / 255.0;
                let dg = pixels[i + 1] as f32 / 255.0;
                let db = pixels[i + 2] as f32 / 255.0;
                let da = pixels[i + 3] as f32 / 255.0;
                let out_a = sa + da * (1.0 - sa);
                if out_a > 1e-6 {
                    let or = (sr * sa + dr * da * (1.0 - sa)) / out_a;
                    let og = (sg * sa + dg * da * (1.0 - sa)) / out_a;
                    let ob = (sb * sa + db * da * (1.0 - sa)) / out_a;
                    pixels[i] = (or.clamp(0.0, 1.0) * 255.0).round() as u8;
                    pixels[i + 1] = (og.clamp(0.0, 1.0) * 255.0).round() as u8;
                    pixels[i + 2] = (ob.clamp(0.0, 1.0) * 255.0).round() as u8;
                    pixels[i + 3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            }
        }
    }
}

/// Build dabs along a segment, applying pressure curves.
pub fn build_dabs(
    tool: BrushTool,
    cfg: &BrushConfig,
    x0: f32,
    y0: f32,
    p0: f32,
    x1: f32,
    y1: f32,
    p1: f32,
) -> Vec<Dab> {
    let cfg = cfg.sanitized();
    let spacing_px = (cfg.size * cfg.spacing).clamp(0.75, 64.0);
    let pts = interpolate_points(x0, y0, x1, y1, spacing_px);
    let n = pts.len().max(1);
    pts.into_iter()
        .enumerate()
        .map(|(i, (x, y))| {
            let t = if n <= 1 {
                1.0
            } else {
                (i + 1) as f32 / n as f32
            };
            let p = (p0 + (p1 - p0) * t).clamp(0.0, 1.0);
            let size_mul = if cfg.pressure_size {
                0.15 + 0.85 * p
            } else {
                1.0
            };
            let op_mul = if cfg.pressure_opacity {
                0.08 + 0.92 * p
            } else {
                1.0
            };
            Dab {
                x,
                y,
                size: (cfg.size * size_mul).clamp(0.5, 500.0),
                opacity: (cfg.opacity * op_mul).clamp(0.0, 1.0),
                hardness: cfg.hardness,
                color: cfg.color,
                eraser: tool.is_eraser(),
                pencil: matches!(tool, BrushTool::Pencil),
            }
        })
        .collect()
}

/// Simple contiguous flood fill on a layer (4-connected, tolerance on RGBA).
pub fn flood_fill(
    pixels: &mut [u8],
    w: u32,
    h: u32,
    sx: i32,
    sy: i32,
    fill: [u8; 4],
    tolerance: u8,
) -> usize {
    if sx < 0 || sy < 0 || sx >= w as i32 || sy >= h as i32 {
        return 0;
    }
    let start = ((sy as usize * w as usize) + sx as usize) * 4;
    let target = [
        pixels[start],
        pixels[start + 1],
        pixels[start + 2],
        pixels[start + 3],
    ];
    if target == fill {
        return 0;
    }
    let tol = tolerance as i16;
    let is_match = |pix: &[u8], i: usize| {
        (pix[i] as i16 - target[0] as i16).abs() <= tol
            && (pix[i + 1] as i16 - target[1] as i16).abs() <= tol
            && (pix[i + 2] as i16 - target[2] as i16).abs() <= tol
            && (pix[i + 3] as i16 - target[3] as i16).abs() <= tol
    };
    let mut stack = vec![(sx, sy)];
    let mut visited = vec![false; w as usize * h as usize];
    let mut filled = 0usize;
    while let Some((x, y)) = stack.pop() {
        if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
            continue;
        }
        let idx = y as usize * w as usize + x as usize;
        if visited[idx] {
            continue;
        }
        visited[idx] = true;
        let i = idx * 4;
        if !is_match(pixels, i) {
            continue;
        }
        pixels[i..i + 4].copy_from_slice(&fill);
        filled += 1;
        // Bound work: never fill more than the whole canvas.
        if filled > w as usize * h as usize {
            break;
        }
        stack.push((x + 1, y));
        stack.push((x - 1, y));
        stack.push((x, y + 1));
        stack.push((x, y - 1));
    }
    filled
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolation_no_gaps() {
        let pts = interpolate_points(0.0, 0.0, 100.0, 0.0, 5.0);
        assert!(pts.len() >= 20);
        for w in pts.windows(2) {
            let dx = w[1].0 - w[0].0;
            let dy = w[1].1 - w[0].1;
            assert!((dx * dx + dy * dy).sqrt() <= 5.01);
        }
    }

    #[test]
    fn dab_paints_center() {
        let mut px = vec![0u8; 32 * 32 * 4];
        let dab = Dab {
            x: 16.0,
            y: 16.0,
            size: 9.0,
            opacity: 1.0,
            hardness: 1.0,
            color: [255, 0, 0, 255],
            eraser: false,
            pencil: false,
        };
        apply_dab(&mut px, 32, 32, &dab);
        let c = (16 * 32 + 16) * 4;
        assert!(px[c + 3] > 200);
        assert!(px[c] > 200);
    }

    #[test]
    fn dab_out_of_bounds_safe() {
        let mut px = vec![0u8; 8 * 8 * 4];
        let dab = Dab {
            x: -50.0,
            y: -50.0,
            size: 20.0,
            opacity: 1.0,
            hardness: 1.0,
            color: [255, 255, 255, 255],
            eraser: false,
            pencil: false,
        };
        apply_dab(&mut px, 8, 8, &dab);
        assert!(px.iter().all(|&v| v == 0));
    }

    #[test]
    fn eraser_clears() {
        let mut px = vec![255u8; 16 * 16 * 4];
        let dab = Dab {
            x: 8.0,
            y: 8.0,
            size: 15.0,
            opacity: 1.0,
            hardness: 1.0,
            color: [0, 0, 0, 255],
            eraser: true,
            pencil: false,
        };
        apply_dab(&mut px, 16, 16, &dab);
        let c = (8 * 16 + 8) * 4;
        assert!(px[c + 3] < 50);
    }

    #[test]
    fn hardness_falloff_monotonic() {
        assert!(mask_alpha(0.1, 0.5, false) >= mask_alpha(0.8, 0.5, false));
        assert_eq!(mask_alpha(1.5, 0.5, false), 0.0);
        assert_eq!(mask_alpha(0.5, 0.5, true), 1.0);
    }

    #[test]
    fn fill_small_region() {
        let mut px = vec![0u8; 8 * 8 * 4];
        // paint a white border
        for x in 0..8 {
            for y in [0, 7] {
                let i = (y * 8 + x) * 4;
                px[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        for y in 0..8 {
            for x in [0, 7] {
                let i = (y * 8 + x) * 4;
                px[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        let n = flood_fill(&mut px, 8, 8, 4, 4, [255, 0, 0, 255], 0);
        assert_eq!(n, 36);
    }
}
