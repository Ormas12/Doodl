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
    /// Per-dab randomization 0..=1 (position/size/opacity jitter).
    pub jitter: f32,
    /// Watercolor-style edge deposit 0..=1: shifts pigment toward the dab
    /// rim (granulating ring). 0 = normal soft disc.
    pub edge_boost: f32,
    /// Optional downloaded/imported alpha tip (PNG mask). None = procedural disc.
    pub tip: Option<BrushTip>,
}

/// Alpha-mask brush tip, typically imported from a PNG (e.g. downloaded
/// brush-tip sets). White = full deposit, black = none.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrushTip {
    pub name: String,
    pub w: u32,
    pub h: u32,
    /// Row-major alpha mask, len == w*h.
    pub alpha: Vec<u8>,
}

impl BrushTip {
    /// Build a tip from RGBA pixels: uses the alpha channel when the image
    /// actually has transparency, otherwise falls back to inverted luminance
    /// (for dark-on-light stamp images). Caps at 256px per side.
    pub fn from_rgba(name: String, w: u32, h: u32, pixels: &[u8]) -> Option<Self> {
        if w == 0 || h == 0 || pixels.len() != w as usize * h as usize * 4 {
            return None;
        }
        let has_alpha = pixels.chunks_exact(4).any(|p| p[3] < 250);
        // Downscale nearest to cap.
        let scale = ((w.max(h)) as f32 / 256.0).max(1.0);
        let (tw, th) = (
            ((w as f32 / scale).ceil() as u32).max(1),
            ((h as f32 / scale).ceil() as u32).max(1),
        );
        let mut alpha = vec![0u8; tw as usize * th as usize];
        for y in 0..th {
            for x in 0..tw {
                let sx = ((x as f32 * scale) as u32).min(w - 1) as usize;
                let sy = ((y as f32 * scale) as u32).min(h - 1) as usize;
                let p = &pixels[(sy * w as usize + sx) * 4..][..4];
                alpha[(y * tw + x) as usize] = if has_alpha {
                    p[3]
                } else {
                    // Inverted luminance: black stamp -> full mask.
                    let lum = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
                    (255.0 - lum).round().clamp(0.0, 255.0) as u8
                };
            }
        }
        // Reject blank tips.
        if alpha.iter().all(|&a| a < 8) {
            return None;
        }
        Some(Self {
            name,
            w: tw,
            h: th,
            alpha,
        })
    }

    pub fn valid(&self) -> bool {
        self.w > 0 && self.h > 0 && self.alpha.len() == self.w as usize * self.h as usize
    }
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
            jitter: 0.0,
            edge_boost: 0.0,
            tip: None,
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
        c.jitter = c.jitter.clamp(0.0, 1.0);
        c.edge_boost = c.edge_boost.clamp(0.0, 1.0);
        if let Some(t) = &c.tip {
            if !t.valid() {
                c.tip = None;
            }
        }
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
            name: "Pixel Pen".into(),
            tool: BrushTool::Pencil,
            config: BrushConfig {
                size: 1.0,
                hardness: 1.0,
                opacity: 1.0,
                spacing: 0.1,
                pressure_size: false,
                pressure_opacity: false,
                stabilizer: 0.0,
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
            name: "Marker".into(),
            tool: BrushTool::Brush,
            config: BrushConfig {
                size: 36.0,
                hardness: 0.9,
                opacity: 0.6,
                spacing: 0.1,
                stabilizer: 0.25,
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
            name: "Spray".into(),
            tool: BrushTool::Brush,
            config: BrushConfig {
                size: 64.0,
                hardness: 0.0,
                opacity: 0.16,
                spacing: 0.3,
                stabilizer: 0.15,
                jitter: 0.6,
                ..Default::default()
            },
        },
        BrushPreset {
            name: "Chalk".into(),
            tool: BrushTool::Brush,
            config: BrushConfig {
                size: 28.0,
                hardness: 0.35,
                opacity: 0.75,
                spacing: 0.35,
                stabilizer: 0.2,
                jitter: 0.5,
                ..Default::default()
            },
        },
        BrushPreset {
            name: "Dry Brush".into(),
            tool: BrushTool::Brush,
            config: BrushConfig {
                size: 40.0,
                hardness: 0.6,
                opacity: 0.8,
                spacing: 0.45,
                stabilizer: 0.3,
                jitter: 0.4,
                ..Default::default()
            },
        },
        BrushPreset {
            name: "Grain".into(),
            tool: BrushTool::Brush,
            config: BrushConfig {
                size: 44.0,
                hardness: 0.45,
                opacity: 0.6,
                spacing: 0.2,
                stabilizer: 0.2,
                jitter: 0.75,
                ..Default::default()
            },
        },
        BrushPreset {
            name: "Rough Ink".into(),
            tool: BrushTool::Brush,
            config: BrushConfig {
                size: 10.0,
                hardness: 0.8,
                opacity: 1.0,
                spacing: 0.1,
                stabilizer: 0.55,
                jitter: 0.35,
                ..Default::default()
            },
        },
        BrushPreset {
            name: "Watercolor".into(),
            tool: BrushTool::Brush,
            config: BrushConfig {
                size: 64.0,
                hardness: 0.0,
                opacity: 0.28,
                spacing: 0.12,
                stabilizer: 0.3,
                jitter: 0.45,
                edge_boost: 0.75,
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
        BrushPreset {
            name: "Soft Eraser".into(),
            tool: BrushTool::Eraser,
            config: BrushConfig {
                size: 72.0,
                hardness: 0.15,
                opacity: 0.7,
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
    /// Watercolor-style rim deposit (copied from config at build time).
    pub edge_boost: f32,
}

/// Granulating ring profile peaking near dist 0.72 (watercolor edge).
fn ring_alpha(dist01: f32) -> f32 {
    if dist01 >= 1.0 {
        return 0.0;
    }
    let t = (dist01 - 0.72) / 0.24;
    (-t * t).exp()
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

/// Windowed-trail stabilizer: ramp-weighted average of the last N raw
/// samples, N growing with `factor` (factor 0 = latest point, i.e. off).
/// Uniform and size-independent: unlike single-pole EMA it suppresses jitter
/// without directional lag bias, so it works the same at 4px and 400px.
pub fn stabilize_trail(trail: &[(f32, f32)], factor: f32) -> (f32, f32) {
    if trail.is_empty() {
        return (0.0, 0.0);
    }
    let f = factor.clamp(0.0, 0.95);
    if f <= 0.0 {
        return trail[trail.len() - 1];
    }
    let n = (1 + (f * 14.0).round() as usize).min(trail.len());
    let w = &trail[trail.len() - n..];
    let (mut sx, mut sy, mut sw) = (0.0f32, 0.0f32, 0.0f32);
    for (i, &(x, y)) in w.iter().enumerate() {
        let wt = (i + 1) as f32;
        sx += x * wt;
        sy += y * wt;
        sw += wt;
    }
    (sx / sw, sy / sw)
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

/// Rasterize one dab onto straight-alpha RGBA pixels. When `tip` is Some,
/// the dab stamps the tip's alpha mask (scaled to the dab bounds) instead of
/// the procedural disc; hardness still applies as an outer falloff.
pub fn apply_dab(
    pixels: &mut [u8],
    canvas_w: u32,
    canvas_h: u32,
    dab: &Dab,
    tip: Option<&BrushTip>,
) {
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
            let mut m = (mask_alpha(dist, dab.hardness, dab.pencil) * (1.0 - dab.edge_boost)
                + ring_alpha(dist) * dab.edge_boost)
                * dab.opacity;
            if let Some(t) = tip {
                if t.valid() {
                    let u = (((px as f32 + 0.5 - (dab.x - radius)) / dab.size * t.w as f32) as i32)
                        .clamp(0, t.w as i32 - 1);
                    let v = (((py as f32 + 0.5 - (dab.y - radius)) / dab.size * t.h as f32) as i32)
                        .clamp(0, t.h as i32 - 1);
                    // Tip mask replaces the procedural falloff (the tip image
                    // carries its own edge); keep the circular dab bound.
                    m = t.alpha[(v as usize * t.w as usize + u as usize)] as f32 / 255.0
                        * dab.opacity;
                }
            }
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

/// Deterministic 0..1 hash for jitter (no RNG dependency, stable strokes).
fn hash01(a: u32, b: u32) -> f32 {
    let mut h = a
        .wrapping_mul(374761393)
        .wrapping_add(b.wrapping_mul(668265263));
    h = (h ^ (h >> 13)).wrapping_mul(1274126177);
    h ^= h >> 16;
    (h % 10000) as f32 / 10000.0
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
            // Deterministic per-dab jitter (position/size/opacity).
            let (jx, jy, js, jo) = if cfg.jitter > 0.0 {
                let hx = hash01(x.to_bits(), y.to_bits().wrapping_add(i as u32));
                let hy = hash01(
                    y.to_bits(),
                    x.to_bits()
                        .wrapping_add((i as u32).wrapping_mul(2).wrapping_add(1)),
                );
                (
                    (hx - 0.5) * cfg.size * cfg.jitter,
                    (hy - 0.5) * cfg.size * cfg.jitter,
                    1.0 + (hx - 0.5) * 0.6 * cfg.jitter,
                    1.0 - hy * 0.5 * cfg.jitter,
                )
            } else {
                (0.0, 0.0, 1.0, 1.0)
            };
            Dab {
                x: x + jx,
                y: y + jy,
                size: (cfg.size * size_mul * js).clamp(0.5, 500.0),
                opacity: (cfg.opacity * op_mul * jo).clamp(0.0, 1.0),
                hardness: cfg.hardness,
                color: cfg.color,
                eraser: tool.is_eraser(),
                pencil: matches!(tool, BrushTool::Pencil),
                edge_boost: cfg.edge_boost,
            }
        })
        .collect()
}

/// Blend one straight-alpha sRGB pixel over a destination pixel (src-over).
fn blend_over(dst: &mut [u8], color: [u8; 4], opacity: f32) {
    let sa = (color[3] as f32 / 255.0) * opacity.clamp(0.0, 1.0);
    if sa <= 0.003 {
        return;
    }
    let sr = color[0] as f32 / 255.0;
    let sg = color[1] as f32 / 255.0;
    let sb = color[2] as f32 / 255.0;
    let dr = dst[0] as f32 / 255.0;
    let dg = dst[1] as f32 / 255.0;
    let db = dst[2] as f32 / 255.0;
    let da = dst[3] as f32 / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a > 1e-6 {
        dst[0] = ((sr * sa + dr * da * (1.0 - sa)) / out_a)
            .clamp(0.0, 1.0)
            .mul_add(255.0, 0.0)
            .round() as u8;
        dst[1] = ((sg * sa + dg * da * (1.0 - sa)) / out_a)
            .clamp(0.0, 1.0)
            .mul_add(255.0, 0.0)
            .round() as u8;
        dst[2] = ((sb * sa + db * da * (1.0 - sa)) / out_a)
            .clamp(0.0, 1.0)
            .mul_add(255.0, 0.0)
            .round() as u8;
        dst[3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
    }
}

/// Solid axis-aligned rectangle fill, clipped to the canvas. Honors brush
/// opacity via src-over blending.
pub fn fill_rect_solid(
    pixels: &mut [u8],
    w: u32,
    h: u32,
    x: i32,
    y: i32,
    rw: u32,
    rh: u32,
    color: [u8; 4],
    opacity: f32,
) {
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + rw as i32).min(w as i32);
    let y1 = (y + rh as i32).min(h as i32);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let stride = w as usize;
    for py in y0..y1 {
        for px in x0..x1 {
            let i = (py as usize * stride + px as usize) * 4;
            blend_over(&mut pixels[i..i + 4], color, opacity);
        }
    }
}

/// Solid ellipse fill (center + radii in canvas px), clipped. Honors opacity.
pub fn fill_ellipse_solid(
    pixels: &mut [u8],
    w: u32,
    h: u32,
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    color: [u8; 4],
    opacity: f32,
) {
    if rx < 0.5 || ry < 0.5 {
        return;
    }
    let x0 = ((cx - rx).floor() as i32).max(0);
    let y0 = ((cy - ry).floor() as i32).max(0);
    let x1 = ((cx + rx).ceil() as i32).min(w as i32 - 1);
    let y1 = ((cy + ry).ceil() as i32).min(h as i32 - 1);
    if x1 < x0 || y1 < y0 {
        return;
    }
    let stride = w as usize;
    for py in y0..=y1 {
        for px in x0..=x1 {
            let dx = (px as f32 + 0.5 - cx) / rx;
            let dy = (py as f32 + 0.5 - cy) / ry;
            if dx * dx + dy * dy > 1.0 {
                continue;
            }
            let i = (py as usize * stride + px as usize) * 4;
            blend_over(&mut pixels[i..i + 4], color, opacity);
        }
    }
}

/// Sample points along an ellipse perimeter, spaced ~2px apart, for stroking
/// with [`build_dabs`] between consecutive points.
pub fn ellipse_perimeter_points(cx: f32, cy: f32, rx: f32, ry: f32) -> Vec<(f32, f32)> {
    let perimeter =
        std::f32::consts::PI * (3.0 * (rx + ry) - ((3.0 * rx + ry) * (rx + 3.0 * ry)).sqrt());
    let n = ((perimeter / 2.0).ceil() as usize).clamp(12, 2048);
    (0..=n)
        .map(|i| {
            let t = i as f32 / n as f32 * std::f32::consts::TAU;
            (cx + rx * t.cos(), cy + ry * t.sin())
        })
        .collect()
}

/// Shape tools that paint with dabs (outline) or solid fills.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeKind {
    Line,
    Rectangle,
    Ellipse,
}

/// Rasterize a shape onto straight-alpha RGBA pixels (clipped to canvas).
/// Returns the unclamped bounding rect of touched pixels, or None when there
/// is nothing to paint (e.g. degenerate rect with no area for fill).
pub fn rasterize_shape(
    pixels: &mut [u8],
    w: u32,
    h: u32,
    kind: ShapeKind,
    start: (f32, f32),
    end: (f32, f32),
    square: bool,
    fill: bool,
    cfg: &BrushConfig,
    color: [u8; 4],
) -> Option<crate::common::IRect> {
    use crate::common::IRect;
    let cfg = cfg.sanitized();
    let pad = (cfg.size * 0.5).ceil() as i32 + 2;
    // Normalize drag into an integer rect (shared with selection).
    let (mut x0, mut y0) = (start.0, start.1);
    let (mut x1, mut y1) = (end.0, end.1);
    if square && kind != ShapeKind::Line {
        let dx = x1 - x0;
        let dy = y1 - y0;
        let side = dx.abs().max(dy.abs());
        x1 = x0 + side * if dx >= 0.0 { 1.0 } else { -1.0 };
        y1 = y0 + side * if dy >= 0.0 { 1.0 } else { -1.0 };
    }
    if x1 < x0 {
        std::mem::swap(&mut x0, &mut x1);
    }
    if y1 < y0 {
        std::mem::swap(&mut y0, &mut y1);
    }
    let norm = IRect::new(
        x0.floor() as i32,
        y0.floor() as i32,
        (x1.ceil() - x0.floor()).max(0.0) as u32,
        (y1.ceil() - y0.floor()).max(0.0) as u32,
    );
    let bcfg = BrushConfig { color, ..cfg };
    let mut stroke_seg = |ax: f32, ay: f32, bx: f32, by: f32| {
        for d in &build_dabs(BrushTool::Brush, &bcfg, ax, ay, 1.0, bx, by, 1.0) {
            apply_dab(pixels, w, h, d, bcfg.tip.as_ref());
        }
    };
    match kind {
        ShapeKind::Line => {
            stroke_seg(start.0, start.1, end.0, end.1);
            Some(norm.inflated(pad))
        }
        ShapeKind::Rectangle => {
            if norm.w == 0 || norm.h == 0 {
                return None;
            }
            if fill {
                fill_rect_solid(
                    pixels,
                    w,
                    h,
                    norm.x,
                    norm.y,
                    norm.w,
                    norm.h,
                    color,
                    cfg.opacity,
                );
                Some(norm)
            } else {
                let (rx0, ry0) = (norm.x as f32, norm.y as f32);
                let (rx1, ry1) = (
                    (norm.x + norm.w as i32) as f32,
                    (norm.y + norm.h as i32) as f32,
                );
                let corners = [(rx0, ry0), (rx1, ry0), (rx1, ry1), (rx0, ry1), (rx0, ry0)];
                for seg in corners.windows(2) {
                    stroke_seg(seg[0].0, seg[0].1, seg[1].0, seg[1].1);
                }
                Some(norm.inflated(pad))
            }
        }
        ShapeKind::Ellipse => {
            if norm.w == 0 || norm.h == 0 {
                return None;
            }
            let cx = norm.x as f32 + norm.w as f32 * 0.5;
            let cy = norm.y as f32 + norm.h as f32 * 0.5;
            let (rx, ry) = (norm.w as f32 * 0.5, norm.h as f32 * 0.5);
            if fill {
                fill_ellipse_solid(pixels, w, h, cx, cy, rx, ry, color, cfg.opacity);
                Some(norm)
            } else {
                let pts = ellipse_perimeter_points(cx, cy, rx, ry);
                for seg in pts.windows(2) {
                    stroke_seg(seg[0].0, seg[0].1, seg[1].0, seg[1].1);
                }
                Some(norm.inflated(pad))
            }
        }
    }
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
            edge_boost: 0.0,
        };
        apply_dab(&mut px, 32, 32, &dab, None);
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
            edge_boost: 0.0,
        };
        apply_dab(&mut px, 8, 8, &dab, None);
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
            edge_boost: 0.0,
        };
        apply_dab(&mut px, 16, 16, &dab, None);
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

    #[test]
    fn solid_rect_fill_clipped() {
        let mut px = vec![0u8; 8 * 8 * 4];
        fill_rect_solid(&mut px, 8, 8, -2, -2, 6, 6, [10, 20, 30, 255], 1.0);
        // Covers x 0..4, y 0..4.
        assert_eq!(&px[0..4], &[10, 20, 30, 255]);
        let outside = (7 * 8 + 7) * 4;
        assert_eq!(&px[outside..outside + 4], &[0, 0, 0, 0]);
    }

    #[test]
    fn solid_ellipse_fill_center() {
        let mut px = vec![0u8; 16 * 16 * 4];
        fill_ellipse_solid(&mut px, 16, 16, 8.0, 8.0, 5.0, 5.0, [255, 0, 0, 255], 1.0);
        let c = (8 * 16 + 8) * 4;
        assert_eq!(&px[c..c + 4], &[255, 0, 0, 255]);
        let corner = (0 * 16 + 0) * 4;
        assert_eq!(&px[corner..corner + 4], &[0, 0, 0, 0]);
    }

    #[test]
    fn ellipse_perimeter_closed() {
        let pts = ellipse_perimeter_points(0.0, 0.0, 20.0, 10.0);
        assert!(pts.len() >= 13);
        let (fx, fy) = pts[0];
        let (lx, ly) = pts[pts.len() - 1];
        assert!((fx - lx).abs() < 1e-3 && (fy - ly).abs() < 1e-3);
    }

    fn test_cfg() -> BrushConfig {
        BrushConfig {
            size: 8.0,
            opacity: 1.0,
            hardness: 0.9,
            spacing: 0.15,
            color: [255, 0, 0, 255],
            ..Default::default()
        }
    }

    #[test]
    fn shape_line_paints() {
        let mut px = vec![0u8; 64 * 64 * 4];
        let bounds = rasterize_shape(
            &mut px,
            64,
            64,
            ShapeKind::Line,
            (4.0, 4.0),
            (60.0, 60.0),
            false,
            false,
            &test_cfg(),
            [255, 0, 0, 255],
        );
        assert!(bounds.is_some());
        let painted = px.chunks_exact(4).filter(|p| p[3] > 0).count();
        assert!(painted > 50, "line painted {painted} px");
        // Midpoint of the diagonal must be covered.
        let m = (32 * 64 + 32) * 4;
        assert!(px[m + 3] > 0);
    }

    #[test]
    fn shape_rect_outline_and_fill() {
        let mut px = vec![0u8; 64 * 64 * 4];
        rasterize_shape(
            &mut px,
            64,
            64,
            ShapeKind::Rectangle,
            (10.0, 10.0),
            (30.0, 20.0),
            false,
            false,
            &test_cfg(),
            [0, 255, 0, 255],
        );
        // Top edge midpoint painted, interior untouched.
        assert!(px[(10 * 64 + 20) * 4 + 3] > 0);
        assert_eq!(px[(15 * 64 + 20) * 4 + 3], 0);

        let mut px2 = vec![0u8; 64 * 64 * 4];
        let bounds = rasterize_shape(
            &mut px2,
            64,
            64,
            ShapeKind::Rectangle,
            (10.0, 10.0),
            (30.0, 20.0),
            false,
            true,
            &test_cfg(),
            [0, 255, 0, 255],
        )
        .unwrap();
        assert_eq!((bounds.x, bounds.y, bounds.w, bounds.h), (10, 10, 20, 10));
        assert!(px2[(15 * 64 + 20) * 4 + 3] > 0);
    }

    #[test]
    fn shape_square_constraint() {
        let mut px = vec![0u8; 64 * 64 * 4];
        let bounds = rasterize_shape(
            &mut px,
            64,
            64,
            ShapeKind::Rectangle,
            (4.0, 4.0),
            (40.0, 10.0),
            true,
            true,
            &test_cfg(),
            [0, 0, 255, 255],
        )
        .unwrap();
        assert_eq!((bounds.w, bounds.h), (36, 36));
    }

    #[test]
    fn shape_ellipse_fill() {
        let mut px = vec![0u8; 64 * 64 * 4];
        rasterize_shape(
            &mut px,
            64,
            64,
            ShapeKind::Ellipse,
            (10.0, 10.0),
            (30.0, 30.0),
            false,
            true,
            &test_cfg(),
            [255, 255, 0, 255],
        );
        assert!(px[(20 * 64 + 20) * 4 + 3] > 0);
        assert_eq!(px[(10 * 64 + 10) * 4 + 3], 0);
    }

    #[test]
    fn shape_degenerate_rect_is_none() {
        let mut px = vec![0u8; 16 * 16 * 4];
        assert!(rasterize_shape(
            &mut px,
            16,
            16,
            ShapeKind::Rectangle,
            (5.0, 5.0),
            (5.0, 5.0),
            false,
            false,
            &test_cfg(),
            [255, 0, 0, 255],
        )
        .is_none());
    }

    #[test]
    fn tip_from_alpha_and_luminance() {
        // Transparent image with an opaque white dot: mask follows alpha.
        let mut px = vec![0u8; 8 * 8 * 4];
        px[(4 * 8 + 4) * 4..][..4].copy_from_slice(&[255, 255, 255, 255]);
        let tip = BrushTip::from_rgba("dot".into(), 8, 8, &px).unwrap();
        assert_eq!((tip.w, tip.h), (8, 8));
        assert_eq!(tip.alpha[4 * 8 + 4], 255);
        assert_eq!(tip.alpha[0], 0);
        // Dark stamp on white: mask follows inverted luminance.
        let mut px2 = vec![255u8; 8 * 8 * 4];
        for p in px2.chunks_exact_mut(4) {
            p[3] = 255;
        }
        px2[(2 * 8 + 2) * 4..][..3].copy_from_slice(&[0, 0, 0]);
        let tip2 = BrushTip::from_rgba("stamp".into(), 8, 8, &px2).unwrap();
        assert_eq!(tip2.alpha[2 * 8 + 2], 255);
        assert_eq!(tip2.alpha[0], 0);
        // Fully blank -> rejected.
        assert!(BrushTip::from_rgba("blank".into(), 4, 4, &vec![0u8; 4 * 4 * 4]).is_none());
    }

    #[test]
    fn watercolor_rim_deposit() {
        let mut cfg = test_cfg();
        cfg.size = 21.0;
        cfg.hardness = 0.0;
        cfg.edge_boost = 0.85;
        let mut px = vec![0u8; 32 * 32 * 4];
        let dab = Dab {
            x: 16.0,
            y: 16.0,
            size: 21.0,
            opacity: 1.0,
            hardness: 0.0,
            color: [0, 0, 255, 255],
            eraser: false,
            pencil: false,
            edge_boost: 0.85,
        };
        apply_dab(&mut px, 32, 32, &dab, None);
        let center = px[(16 * 32 + 16) * 4 + 3] as f32;
        // ~0.72 radius ≈ 7.5px from center: sample (23,16).
        let rim = px[(16 * 32 + 23) * 4 + 3] as f32;
        assert!(rim > center, "rim {rim} should exceed center {center}");
        let _ = cfg;
    }

    #[test]
    fn tip_stamp_paints_mask() {
        // 4x4 tip transparent except bottom-right 2x2.
        let mut alpha = vec![0u8; 16];
        for y in 2..4 {
            for x in 2..4 {
                alpha[y * 4 + x] = 255;
            }
        }
        let tip = BrushTip {
            name: "q".into(),
            w: 4,
            h: 4,
            alpha,
        };
        let mut px = vec![0u8; 32 * 32 * 4];
        let dab = Dab {
            x: 16.0,
            y: 16.0,
            size: 8.0,
            opacity: 1.0,
            hardness: 1.0,
            color: [255, 0, 0, 255],
            eraser: false,
            pencil: false,
            edge_boost: 0.0,
        };
        apply_dab(&mut px, 32, 32, &dab, Some(&tip));
        // Bottom-right quadrant of the dab bounds painted, top-left empty.
        assert!(px[(17 * 32 + 17) * 4 + 3] > 0);
        assert_eq!(px[(13 * 32 + 13) * 4 + 3], 0);
    }

    #[test]
    fn jitter_is_deterministic_and_bounded() {
        let mut cfg = test_cfg();
        cfg.jitter = 1.0;
        let a = build_dabs(BrushTool::Brush, &cfg, 0.0, 0.0, 1.0, 50.0, 0.0, 1.0);
        let b = build_dabs(BrushTool::Brush, &cfg, 0.0, 0.0, 1.0, 50.0, 0.0, 1.0);
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(b.iter()) {
            assert!((x.x - y.x).abs() < 1e-6 && (x.size - y.size).abs() < 1e-6);
        }
        // Jitter actually displaces (max strength).
        assert!(a.iter().any(|d| (d.y - 0.0).abs() > 0.5));
        // Zero jitter keeps the straight line.
        cfg.jitter = 0.0;
        let c = build_dabs(BrushTool::Brush, &cfg, 0.0, 0.0, 1.0, 50.0, 0.0, 1.0);
        assert!(c.iter().all(|d| d.y.abs() < 1e-6));
    }

    #[test]
    fn trail_stabilizer_smooths() {
        // Zigzag input: strong factor must reduce lateral variance.
        let trail: Vec<(f32, f32)> = (0..20)
            .map(|i| (i as f32 * 10.0, if i % 2 == 0 { 8.0 } else { -8.0 }))
            .collect();
        let raw_var: f32 = trail.iter().map(|(_, y)| y * y).sum::<f32>() / trail.len() as f32;
        let mut sm_var = 0.0;
        for end in 1..=trail.len() {
            let (_, y) = stabilize_trail(&trail[..end], 0.7);
            sm_var += y * y;
        }
        sm_var /= trail.len() as f32;
        assert!(sm_var < raw_var * 0.5, "raw {raw_var} smoothed {sm_var}");
        // Factor 0 returns the latest point exactly.
        assert_eq!(stabilize_trail(&trail, 0.0), trail[trail.len() - 1]);
        assert_eq!(stabilize_trail(&[], 0.7), (0.0, 0.0));
    }
}
