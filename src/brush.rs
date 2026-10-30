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
    /// Size at zero pressure, as a fraction of `size`. 0 = taper to a point.
    /// Old presets that predate this field load as 0.0 (the old hard-coded
    /// floor was 0.15, which made every stroke start and end blunt).
    #[serde(default)]
    pub min_size: f32,
    /// Opacity at zero pressure. 0 = the stroke fades out completely.
    #[serde(default)]
    pub min_opacity: f32,
    /// Pen-pressure response curve. 1.0 = linear; below 1.0 needs a firmer
    /// press before the stroke thickens, above 1.0 lets light touches register.
    /// Applied as `raw^(1/sensitivity)` before size/opacity mapping.
    #[serde(default = "default_pressure_sensitivity")]
    pub pressure_sensitivity: f32,
    /// 0 (no smoothing) .. 0.95 (heavy). Exponential moving average factor.
    pub stabilizer: f32,
    /// Per-dab randomization 0..=1 (position/size/opacity jitter).
    pub jitter: f32,
    /// Color dynamics: per-dab hue jitter 0..=1, a +/- fraction of the full
    /// hue circle around the base color (Photoshop's color variation).
    #[serde(default)]
    pub hue_jitter: f32,
    /// Color dynamics: per-dab saturation jitter 0..=1 (+/- around base).
    #[serde(default)]
    pub sat_jitter: f32,
    /// Color dynamics: per-dab value (brightness) jitter 0..=1 (+/-).
    #[serde(default)]
    pub val_jitter: f32,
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
    /// Authored tip rotation in radians (e.g. Photoshop's `Angl`). Tips that
    /// carry one turn with the stroke when stamping.
    #[serde(default)]
    pub rotation: f32,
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
            rotation: 0.0,
        })
    }

    pub fn valid(&self) -> bool {
        self.w > 0 && self.h > 0 && self.alpha.len() == self.w as usize * self.h as usize
    }

    /// True when the tip's file authored a rotation, so it turns with the
    /// stroke. Tips without one stay fixed to the canvas.
    pub fn turns_with_stroke(&self) -> bool {
        self.rotation.abs() > 1e-4
    }
}

fn default_pressure_sensitivity() -> f32 {
    0.85
}

/// Pressure at which a pressure-sized brush reaches its configured size.
const PRESSURE_SIZE_KNEE: f32 = 0.75;
/// Size multiplier at full pressure. Above the knee the brush grows past its
/// configured size, so a hard press gives more than the default.
const PRESSURE_SIZE_MAX: f32 = 1.6;

/// Map raw stylus pressure (0..=1) through the user's response curve.
/// `sensitivity` 1.0 is linear (raw pen pressure 1:1). Above 1.0 gives more
/// contrast: light touch stays small and a firm press is needed to reach the
/// configured size. Below 1.0 boosts light contact instead.
pub fn apply_pressure_curve(raw: f32, sensitivity: f32) -> f32 {
    let s = sensitivity.clamp(0.2, 3.0);
    raw.clamp(0.0, 1.0).powf(s)
}

/// Pressure → size multiplier (1.0 when pressure→size is off). At `p = 0` this
/// is `min_size`. The configured size is reached at `PRESSURE_SIZE_KNEE`, so
/// the last stretch of pressure has headroom: a hard press grows the brush up
/// to `PRESSURE_SIZE_MAX` times its configured size.
fn pressure_size_mul(cfg: &BrushConfig, p: f32) -> f32 {
    if !cfg.pressure_size {
        return 1.0;
    }
    if p <= PRESSURE_SIZE_KNEE {
        cfg.min_size + (1.0 - cfg.min_size) * (p / PRESSURE_SIZE_KNEE)
    } else {
        let t = (p - PRESSURE_SIZE_KNEE) / (1.0 - PRESSURE_SIZE_KNEE);
        1.0 + (PRESSURE_SIZE_MAX - 1.0) * t
    }
}

/// Pressure → opacity multiplier (1.0 when pressure→opacity is off). At
/// `p = 0` this is `min_opacity`, so the stroke can fade out completely.
fn pressure_opacity_mul(cfg: &BrushConfig, p: f32) -> f32 {
    if cfg.pressure_opacity {
        cfg.min_opacity + (1.0 - cfg.min_opacity) * p
    } else {
        1.0
    }
}

/// Smooth 0→1 ramp with zero slope at both ends, so an eased stroke has no
/// visible kink where the blend meets the body.
pub fn smoothstep01(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Length in px over which a stroke eases in at its start and out at its end.
/// It scales with the brush so a large brush gets a proportionally long blend.
pub fn stroke_ease_len(brush_size: f32) -> f32 {
    (brush_size * 0.6).clamp(3.0, 80.0)
}

/// Start-of-stroke scale: 0.3 at the first dab, rising to 1 over `len` px of
/// travel. The floor keeps a click's first dab visible.
pub fn stroke_ease_factor(arc: f32, len: f32) -> f32 {
    const FLOOR: f32 = 0.3;
    FLOOR + (1.0 - FLOOR) * smoothstep01(arc / len.max(1e-3))
}

/// Dabs that carry a stroke past its lift point, shrinking and fading from the
/// last laid dab down to nothing over `len` px along `dir`. The tip then ends
/// in a soft taper instead of being cut off.
pub fn stroke_tail_dabs(last: &Dab, dir: (f32, f32), len: f32) -> Vec<Dab> {
    let norm = (dir.0 * dir.0 + dir.1 * dir.1).sqrt();
    if norm < 1e-6 || len <= 0.0 || last.opacity <= 0.0 {
        return Vec::new();
    }
    let (ux, uy) = (dir.0 / norm, dir.1 / norm);
    let spacing = (last.size * 0.1).clamp(0.5, 4.0);
    let pts = interpolate_points(
        last.x,
        last.y,
        last.x + ux * len,
        last.y + uy * len,
        spacing,
    );
    let n = pts.len().max(1);
    pts.into_iter()
        .enumerate()
        .map(|(i, (x, y))| {
            let t = (i + 1) as f32 / n as f32;
            let f = 1.0 - smoothstep01(t);
            Dab {
                x,
                y,
                size: (last.size * f).max(0.5),
                opacity: last.opacity * f,
                ..*last
            }
        })
        .collect()
}

/// Mirror painting axes. Both mirrors across the canvas centre.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MirrorMode {
    #[default]
    Off,
    Vertical,
    Horizontal,
    Both,
}

impl MirrorMode {
    pub fn label(self) -> &'static str {
        match self {
            MirrorMode::Off => "Off",
            MirrorMode::Vertical => "Vertical axis",
            MirrorMode::Horizontal => "Horizontal axis",
            MirrorMode::Both => "Both axes",
        }
    }
}

/// Mirror copies of `dabs` across the axes at `axis` = (x, y): vertical mirrors
/// reflect across `x = axis.0`, horizontal across `y = axis.1`. `tip_rot` is the
/// authored rotation of a tip that turns with the stroke; `None` means the dabs
/// carry no heading to reflect, so their rotation is left unchanged.
pub fn mirror_dabs(dabs: &[Dab], mode: MirrorMode, axis: (f32, f32), tip_rot: Option<f32>) -> Vec<Dab> {
    if mode == MirrorMode::Off {
        return Vec::new();
    }
    let (ax, ay) = axis;
    let flip_x = matches!(mode, MirrorMode::Vertical | MirrorMode::Both);
    let flip_y = matches!(mode, MirrorMode::Horizontal | MirrorMode::Both);
    let mut out = Vec::with_capacity(dabs.len() * 3);
    for d in dabs {
        let mut push = |x: f32, y: f32, total: f32| {
            let mut m = *d;
            m.x = x;
            m.y = y;
            if let Some(tr) = tip_rot {
                m.rotation = total - tr;
            }
            out.push(m);
        };
        let phi = tip_rot.map(|tr| tr + d.rotation).unwrap_or(0.0);
        let pi = std::f32::consts::PI;
        // Reflection across x maps heading φ to π-φ, across y to -φ; the
        // corner copy is both reflections, a half turn: φ+π.
        if flip_x {
            push(2.0 * ax - d.x, d.y, pi - phi);
        }
        if flip_y {
            push(d.x, 2.0 * ay - d.y, -phi);
        }
        if flip_x && flip_y {
            push(2.0 * ax - d.x, 2.0 * ay - d.y, phi + pi);
        }
    }
    out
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
            pressure_opacity: false,
            min_size: 0.1,
            min_opacity: 0.0,
            pressure_sensitivity: default_pressure_sensitivity(),
            stabilizer: 0.35,
            jitter: 0.0,
            hue_jitter: 0.0,
            sat_jitter: 0.0,
            val_jitter: 0.0,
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
        c.pressure_sensitivity = c.pressure_sensitivity.clamp(0.2, 3.0);
        c.min_size = c.min_size.clamp(0.0, 1.0);
        c.min_opacity = c.min_opacity.clamp(0.0, 1.0);
        c.stabilizer = c.stabilizer.clamp(0.0, 0.95);
        c.jitter = c.jitter.clamp(0.0, 1.0);
        c.hue_jitter = c.hue_jitter.clamp(0.0, 1.0);
        c.sat_jitter = c.sat_jitter.clamp(0.0, 1.0);
        c.val_jitter = c.val_jitter.clamp(0.0, 1.0);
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
    /// Tip orientation in radians (0 = upright). Only visible with a tip:
    /// procedural dabs are rotationally symmetric.
    pub rotation: f32,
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

/// Half-extent of a dab's footprint on the canvas, per axis. A tip's rotated
/// rectangle is bounded by its own axis-aligned extent, so thin or turned
/// tips do not pay for a square of their half-diagonal. Also used for the
/// display dirty rect so partial refreshes cover every painted corner.
pub fn dab_extent(dab: &Dab, tip: Option<&BrushTip>) -> (f32, f32) {
    let radius = dab.size * 0.5;
    let Some(t) = tip.filter(|t| t.valid()) else {
        return (radius, radius);
    };
    let scale = dab.size / t.w.max(t.h) as f32;
    let hx = t.w as f32 * 0.5 * scale;
    let hy = t.h as f32 * 0.5 * scale;
    let (s, c) = (t.rotation + dab.rotation).sin_cos();
    let (s, c) = (s.abs(), c.abs());
    (hx * c + hy * s, hx * s + hy * c)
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
    clip: Option<&crate::selection::Selection>,
) {
    stamp_dab(pixels, canvas_w, canvas_h, dab, tip, clip, None);
}

/// [`apply_dab`] with an optional per-stroke coverage buffer (one byte per
/// canvas pixel). With coverage, each pixel only takes the alpha by which this
/// dab exceeds what earlier dabs of the same stroke already laid there. Dabs
/// overlap heavily, so without this a 50% brush compounds to near-opaque in a
/// few dabs; with it the stroke's core settles at exactly the brush opacity.
pub fn stamp_dab(
    pixels: &mut [u8],
    canvas_w: u32,
    canvas_h: u32,
    dab: &Dab,
    tip: Option<&BrushTip>,
    clip: Option<&crate::selection::Selection>,
    mut cover: Option<&mut [u8]>,
) {
    if dab.size < 0.5 || dab.opacity <= 0.0 {
        return;
    }
    let radius = dab.size * 0.5;
    // A tip keeps its aspect ratio: its longest side spans the dab diameter,
    // centred on the dab and turned by the authored + stroke angle.
    let tip = tip.filter(|t| t.valid());
    let (sin_r, cos_r) = tip
        .map(|t| (t.rotation + dab.rotation).sin_cos())
        .unwrap_or((0.0, 1.0));
    let tip_scale = tip.map(|t| dab.size / t.w.max(t.h) as f32).unwrap_or(1.0);
    let (reach_x, reach_y) = dab_extent(dab, tip);
    let x0 = ((dab.x - reach_x).floor() as i32).max(0);
    let y0 = ((dab.y - reach_y).floor() as i32).max(0);
    let x1 = ((dab.x + reach_x).ceil() as i32).min(canvas_w as i32 - 1);
    let y1 = ((dab.y + reach_y).ceil() as i32).min(canvas_h as i32 - 1);
    if x1 < x0 || y1 < y0 {
        return;
    }
    let w = canvas_w as usize;
    for py in y0..=y1 {
        for px in x0..=x1 {
            // Offset from the dab centre, sampled at the pixel centre.
            let ox = px as f32 + 0.5 - dab.x;
            let oy = py as f32 + 0.5 - dab.y;
            let m = match tip {
                Some(t) => {
                    // Rotate into the tip's frame and read its mask. The tip
                    // image carries its own edge, so no procedural falloff.
                    let ux = ox * cos_r + oy * sin_r;
                    let uy = -ox * sin_r + oy * cos_r;
                    let tu = ux / tip_scale + t.w as f32 * 0.5;
                    let tv = uy / tip_scale + t.h as f32 * 0.5;
                    if tu < 0.0 || tv < 0.0 || tu >= t.w as f32 || tv >= t.h as f32 {
                        continue;
                    }
                    t.alpha[tv as usize * t.w as usize + tu as usize] as f32 / 255.0
                        * dab.opacity
                }
                None => {
                    let dist = (ox * ox + oy * oy).sqrt() / radius;
                    if dist >= 1.0 {
                        continue;
                    }
                    (mask_alpha(dist, dab.hardness, dab.pencil) * (1.0 - dab.edge_boost)
                        + ring_alpha(dist) * dab.edge_boost)
                        * dab.opacity
                }
            };
            // A live selection clips everything it covers (both painting
            // and erasing), so strokes never escape the selected area.
            if let Some(sel) = clip {
                if !sel.covers(px, py) {
                    continue;
                }
            }
            if m <= 0.003 {
                continue;
            }
            let i = (py as usize * w + px as usize) * 4;
            let m = match cover.as_deref_mut() {
                Some(c) => {
                    let Some(slot) = c.get_mut(py as usize * w + px as usize) else {
                        continue;
                    };
                    let old = *slot as f32 / 255.0;
                    if m <= old + 0.003 {
                        continue;
                    }
                    *slot = (m * 255.0).round().clamp(0.0, 255.0) as u8;
                    // Alpha this dab adds on top of what is already laid.
                    (m - old) / (1.0 - old).max(1e-6)
                }
                None => m,
            };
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
    // Spacing follows the pressure-shaped size (averaged over the segment): a
    // spacing fixed to the full diameter turns a tapering tip into a dotted line
    // once the dabs shrink toward `min_size`.
    let m0 = pressure_size_mul(&cfg, p0.clamp(0.0, 1.0));
    let m1 = pressure_size_mul(&cfg, p1.clamp(0.0, 1.0));
    let spacing_px = (cfg.size * 0.5 * (m0 + m1) * cfg.spacing).clamp(0.5, 64.0);
    let pts = interpolate_points(x0, y0, x1, y1, spacing_px);
    let n = pts.len().max(1);
    // Tips whose file authored a rotation turn to follow the segment direction.
    let follow = cfg.tip.as_ref().is_some_and(BrushTip::turns_with_stroke);
    let (sdx, sdy) = (x1 - x0, y1 - y0);
    let rot = if follow && (sdx != 0.0 || sdy != 0.0) {
        sdy.atan2(sdx)
    } else {
        0.0
    };
    // Color dynamics: per-dab HSV variation around the base color. Hue
    // moves in fractions of the hue circle; saturation/value move in their
    // own range (both clamped so a dab never leaves valid HSV space).
    let (cj_h, cj_s, cj_v) = (
        cfg.hue_jitter > 0.0,
        cfg.sat_jitter > 0.0,
        cfg.val_jitter > 0.0,
    );
    let (base_h, base_s, base_v) = if cj_h || cj_s || cj_v {
        crate::common::rgb_to_hsv(cfg.color[0], cfg.color[1], cfg.color[2])
    } else {
        (0.0, 0.0, 0.0)
    };
    pts.into_iter()
        .enumerate()
        .map(|(i, (x, y))| {
            let t = if n <= 1 {
                1.0
            } else {
                (i + 1) as f32 / n as f32
            };
            let p = (p0 + (p1 - p0) * t).clamp(0.0, 1.0);
            // Pressure maps to size/opacity between a configurable floor and
            // full: at zero pressure the stroke reaches `min_size`/`min_opacity`
            // (both default 0, so it tapers to a point and fades out).
            let size_mul = pressure_size_mul(&cfg, p);
            let op_mul = pressure_opacity_mul(&cfg, p);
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
            // Deterministic per-dab color variation (color dynamics).
            let color = if cj_h || cj_s || cj_v {
                let seed = (i as u32).wrapping_mul(3).wrapping_add(2);
                // Distinct hash streams per axis; names avoid the size/opacity
                // jitter bindings (js/jo) still live further out.
                let (hh, hs, hv) = (
                    hash01(x.to_bits(), y.to_bits().wrapping_add(seed)),
                    hash01(y.to_bits(), x.to_bits().wrapping_add(seed.wrapping_add(1))),
                    hash01(
                        x.to_bits().wrapping_add(0x5bf0_3635),
                        y.to_bits().wrapping_add(seed.wrapping_add(2)),
                    ),
                );
                let h = if cj_h {
                    base_h + (hh - 0.5) * 360.0 * cfg.hue_jitter
                } else {
                    base_h
                };
                let s = if cj_s {
                    (base_s + (hs - 0.5) * cfg.sat_jitter).clamp(0.0, 1.0)
                } else {
                    base_s
                };
                let v = if cj_v {
                    (base_v + (hv - 0.5) * cfg.val_jitter).clamp(0.0, 1.0)
                } else {
                    base_v
                };
                let rgb = crate::common::hsv_to_rgb(h, s, v);
                [rgb[0], rgb[1], rgb[2], cfg.color[3]]
            } else {
                cfg.color
            };
            Dab {
                x: x + jx,
                y: y + jy,
                size: (cfg.size * size_mul * js).clamp(0.5, 500.0),
                opacity: (cfg.opacity * op_mul * jo).clamp(0.0, 1.0),
                hardness: cfg.hardness,
                color,
                eraser: tool.is_eraser(),
                pencil: matches!(tool, BrushTool::Pencil),
                edge_boost: cfg.edge_boost,
                rotation: rot,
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
    // Shapes have no pen pressure, so they keep the configured size.
    let bcfg = BrushConfig {
        color,
        pressure_size: false,
        ..cfg
    };
    let mut stroke_seg = |ax: f32, ay: f32, bx: f32, by: f32| {
        for d in &build_dabs(BrushTool::Brush, &bcfg, ax, ay, 1.0, bx, by, 1.0) {
            apply_dab(pixels, w, h, d, bcfg.tip.as_ref(), None);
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
/// The fill is src-over blended at `opacity`, so a partial value leaves the
/// pixels underneath visible.
pub fn flood_fill(
    pixels: &mut [u8],
    w: u32,
    h: u32,
    sx: i32,
    sy: i32,
    fill: [u8; 4],
    tolerance: u8,
    opacity: f32,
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
        blend_over(&mut pixels[i..i + 4], fill, opacity);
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

    fn dab_at(x: f32, y: f32, rotation: f32) -> Dab {
        Dab {
            x,
            y,
            size: 10.0,
            opacity: 1.0,
            hardness: 1.0,
            color: [0, 0, 0, 255],
            eraser: false,
            pencil: false,
            edge_boost: 0.0,
            rotation,
        }
    }

    #[test]
    fn mirror_off_adds_nothing() {
        let d = [dab_at(3.0, 4.0, 0.0)];
        assert!(mirror_dabs(&d, MirrorMode::Off, (50.0, 25.0), None).is_empty());
    }

    #[test]
    fn mirror_positions_across_centre() {
        let d = [dab_at(30.0, 10.0, 0.0)];
        let c = (50.0, 25.0);
        let v = mirror_dabs(&d, MirrorMode::Vertical, c, None);
        assert_eq!((v[0].x, v[0].y), (70.0, 10.0));
        let hz = mirror_dabs(&d, MirrorMode::Horizontal, c, None);
        assert_eq!((hz[0].x, hz[0].y), (30.0, 40.0));
        let both = mirror_dabs(&d, MirrorMode::Both, c, None);
        assert_eq!(both.len(), 3);
        assert_eq!((both[2].x, both[2].y), (70.0, 40.0));
    }

    #[test]
    fn mirror_follows_moved_axis() {
        // Axis at x = 20 maps x = 30 to x = 10; y = 5 maps y = 10 to y = 0.
        let d = [dab_at(30.0, 10.0, 0.0)];
        let v = mirror_dabs(&d, MirrorMode::Vertical, (20.0, 5.0), None);
        assert_eq!((v[0].x, v[0].y), (10.0, 10.0));
        let hz = mirror_dabs(&d, MirrorMode::Horizontal, (20.0, 5.0), None);
        assert_eq!((hz[0].x, hz[0].y), (30.0, 0.0));
    }

    #[test]
    fn mirror_reflects_turning_tip_heading() {
        // Heading 0.3 rad on a tip with authored angle 0.2: total 0.5.
        let d = [dab_at(30.0, 10.0, 0.3)];
        let c = (50.0, 25.0);
        let v = mirror_dabs(&d, MirrorMode::Vertical, c, Some(0.2));
        let total = 0.2 + v[0].rotation;
        assert!((total - (std::f32::consts::PI - 0.5)).abs() < 1e-5);
        let hz = mirror_dabs(&d, MirrorMode::Horizontal, c, Some(0.2));
        assert!(((0.2 + hz[0].rotation) + 0.5).abs() < 1e-5);
    }

    #[test]
    fn mirror_keeps_rotation_for_fixed_tip() {
        let d = [dab_at(30.0, 10.0, 0.0)];
        let v = mirror_dabs(&d, MirrorMode::Vertical, (50.0, 25.0), None);
        assert!(v[0].rotation.abs() < 1e-6);
    }

    #[test]
    fn stroke_ease_helpers_hold_their_ranges() {
        // Smoothstep hits both ends exactly and never overshoots.
        assert_eq!(smoothstep01(0.0), 0.0);
        assert_eq!(smoothstep01(1.0), 1.0);
        assert_eq!(smoothstep01(-1.0), 0.0);
        let mut prev = 0.0;
        for i in 1..=20 {
            let v = smoothstep01(i as f32 / 20.0);
            assert!(v >= prev && v <= 1.0);
            prev = v;
        }
        // Ease length scales with brush size and stays within its clamps.
        assert_eq!(stroke_ease_len(1.0), 3.0);
        assert_eq!(stroke_ease_len(1000.0), 80.0);
        assert!((stroke_ease_len(20.0) - 12.0).abs() < 1e-4);
        // Start factor begins at the visible floor and reaches full size.
        let f0 = stroke_ease_factor(0.0, 10.0);
        assert!((f0 - 0.3).abs() < 1e-6, "first dab floor, got {f0}");
        assert!((stroke_ease_factor(10.0, 10.0) - 1.0).abs() < 1e-6);
        assert!((stroke_ease_factor(99.0, 10.0) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn stroke_tail_tapers_to_nothing_along_heading() {
        let last = Dab {
            x: 10.0,
            y: 10.0,
            size: 20.0,
            opacity: 1.0,
            hardness: 0.8,
            color: [0, 0, 0, 255],
            eraser: false,
            pencil: false,
            edge_boost: 0.0,
            rotation: 0.0,
        };
        let tail = stroke_tail_dabs(&last, (3.0, 0.0), 12.0);
        assert!(!tail.is_empty());
        // Runs forward along +x and never backtracks.
        let mut prev_x = last.x;
        for d in &tail {
            assert!(d.x >= prev_x - 1e-4 && (d.y - 10.0).abs() < 1e-4);
            prev_x = d.x;
        }
        // Shrinks and fades monotonically, ending essentially invisible.
        let mut prev = (f32::MAX, f32::MAX);
        for d in &tail {
            assert!(d.size <= prev.0 + 1e-4 && d.opacity <= prev.1 + 1e-4);
            prev = (d.size, d.opacity);
        }
        let end = tail.last().unwrap();
        assert!(end.opacity < 0.01 && end.size < 0.6, "end {:?}", (end.size, end.opacity));
        // No heading or no length means no tail.
        assert!(stroke_tail_dabs(&last, (0.0, 0.0), 12.0).is_empty());
        assert!(stroke_tail_dabs(&last, (1.0, 0.0), 0.0).is_empty());
    }

    #[test]
    fn pressure_size_grows_past_configured_size() {
        let cfg = BrushConfig {
            pressure_size: true,
            min_size: 0.1,
            ..BrushConfig::default()
        };
        assert!((pressure_size_mul(&cfg, 0.0) - 0.1).abs() < 1e-6, "floor at zero");
        assert!(
            (pressure_size_mul(&cfg, PRESSURE_SIZE_KNEE) - 1.0).abs() < 1e-6,
            "configured size at the knee"
        );
        assert!(
            (pressure_size_mul(&cfg, 1.0) - PRESSURE_SIZE_MAX).abs() < 1e-6,
            "full press reaches the max"
        );
        let mut prev = -1.0;
        for i in 0..=100 {
            let m = pressure_size_mul(&cfg, i as f32 / 100.0);
            assert!(m >= prev - 1e-6, "monotonic at step {i}");
            prev = m;
        }
        let off = BrushConfig {
            pressure_size: false,
            ..BrushConfig::default()
        };
        assert_eq!(pressure_size_mul(&off, 1.0), 1.0, "no change when pressure→size is off");
    }

    #[test]
    fn default_pressure_defaults_match_tuned_values() {
        let cfg = BrushConfig::default();
        assert!((cfg.pressure_sensitivity - 0.85).abs() < 1e-6);
        assert!((cfg.min_size - 0.1).abs() < 1e-6, "smallest size is 10%");
        assert!(!cfg.pressure_opacity, "opacity by pressure is off by default");
        assert!(cfg.pressure_size);
        // The default curve sits inside the 0.70..=1.0 range the user tuned.
        assert_eq!(apply_pressure_curve(1.0, cfg.pressure_sensitivity), 1.0);
        assert_eq!(apply_pressure_curve(0.0, cfg.pressure_sensitivity), 0.0);
        for raw in [0.1, 0.3, 0.5, 0.8] {
            let mapped = apply_pressure_curve(raw, cfg.pressure_sensitivity);
            assert!(mapped > 0.0 && mapped <= 1.0, "raw {raw} -> {mapped}");
        }
        // Linear passes raw pressure straight through.
        assert_eq!(apply_pressure_curve(0.42, 1.0), 0.42);
    }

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
    fn pressure_floor_controls_taper_and_fade() {
        // Zero pressure must reach the configured floor: a zero floor tapers
        // to a point (the 0.5 px dab clamp) and fades to fully transparent.
        let cfg = BrushConfig {
            size: 100.0,
            opacity: 1.0,
            pressure_size: true,
            pressure_opacity: true,
            min_size: 0.0,
            min_opacity: 0.0,
            ..Default::default()
        };
        let dabs = build_dabs(BrushTool::Brush, &cfg, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
        assert!(!dabs.is_empty());
        assert!(dabs.iter().all(|d| d.size <= 0.5 + 1e-6), "tapers to a point");
        assert!(dabs.iter().all(|d| d.opacity <= 1e-6), "fades out");

        // A raised floor keeps a visible core at zero pressure.
        let cfg = BrushConfig {
            min_size: 0.5,
            min_opacity: 0.4,
            ..cfg
        };
        let dabs = build_dabs(BrushTool::Brush, &cfg, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
        assert!((dabs[0].size - 50.0).abs() < 1.0, "half of a 100 px brush");
        assert!((dabs[0].opacity - 0.4).abs() < 1e-5);
    }

    #[test]
    fn stroke_coverage_caps_overlapping_dabs_at_opacity() {
        let dab = |x: f32| Dab {
            x,
            y: 16.0,
            size: 12.0,
            opacity: 0.5,
            hardness: 1.0,
            color: [255, 0, 0, 255],
            eraser: false,
            pencil: false,
            edge_boost: 0.0,
            rotation: 0.0,
        };
        // Nine dabs one pixel apart: a plain stamp compounds toward opaque...
        let mut plain = vec![0u8; 32 * 32 * 4];
        for k in 0..9 {
            apply_dab(&mut plain, 32, 32, &dab(14.0 + k as f32 * 0.25), None, None);
        }
        let plain_a = plain[(16 * 32 + 16) * 4 + 3];
        assert!(plain_a > 230, "compounding baseline reached {plain_a}");
        // ...while with a stroke coverage buffer the core stays at 50%.
        let mut px = vec![0u8; 32 * 32 * 4];
        let mut cover = vec![0u8; 32 * 32];
        for k in 0..9 {
            stamp_dab(
                &mut px,
                32,
                32,
                &dab(14.0 + k as f32 * 0.25),
                None,
                None,
                Some(&mut cover),
            );
        }
        let a = px[(16 * 32 + 16) * 4 + 3];
        assert!((a as i32 - 128).abs() <= 3, "stroke core alpha {a} should be ~50%");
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
            rotation: 0.0,
        };
        apply_dab(&mut px, 32, 32, &dab, None, None);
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
            rotation: 0.0,
        };
        apply_dab(&mut px, 8, 8, &dab, None, None);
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
            rotation: 0.0,
        };
        apply_dab(&mut px, 16, 16, &dab, None, None);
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
        let n = flood_fill(&mut px, 8, 8, 4, 4, [255, 0, 0, 255], 0, 1.0);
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
            rotation: 0.0,
        };
        apply_dab(&mut px, 32, 32, &dab, None, None);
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
            rotation: 0.0,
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
            rotation: 0.0,
        };
        apply_dab(&mut px, 32, 32, &dab, Some(&tip), None);
        // Bottom-right quadrant of the dab bounds painted, top-left empty.
        assert!(px[(17 * 32 + 17) * 4 + 3] > 0);
        assert_eq!(px[(13 * 32 + 13) * 4 + 3], 0);
    }

    #[test]
    fn tip_rotation_follows_stroke_direction() {
        // Asymmetric tip: opaque on the right half only.
        let mut alpha = vec![0u8; 8 * 8];
        for y in 0..8 {
            for x in 4..8 {
                alpha[y * 8 + x] = 255;
            }
        }
        let tip = BrushTip {
            name: "half".into(),
            w: 8,
            h: 8,
            alpha,
            rotation: 0.0,
        };
        let dab = |rot: f32| Dab {
            x: 16.0,
            y: 16.0,
            size: 16.0,
            opacity: 1.0,
            hardness: 0.5,
            color: [255, 0, 0, 255],
            eraser: false,
            pencil: false,
            edge_boost: 0.0,
            rotation: rot,
        };
        let mut px = vec![0u8; 32 * 32 * 4];
        apply_dab(&mut px, 32, 32, &dab(0.0), Some(&tip), None);
        let at = |x: usize, y: usize| px[(y * 32 + x) * 4 + 3];
        assert!(at(21, 16) > 200, "upright: right half paints");
        assert!(at(11, 16) < 40, "upright: left half clear");

        let mut px2 = vec![0u8; 32 * 32 * 4];
        apply_dab(&mut px2, 32, 32, &dab(std::f32::consts::PI), Some(&tip), None);
        let at2 = |x: usize, y: usize| px2[(y * 32 + x) * 4 + 3];
        assert!(at2(11, 16) > 200, "rotated: left half paints");
        assert!(at2(21, 16) < 40, "rotated: right half clear");
    }

    #[test]
    fn tip_quarter_turn_maps_the_opposite_side() {
        // The engine's rotation convention: a positive angle turns the tip
        // clockwise on screen (y grows downward), so a right-facing quarter
        // painted at +90 deg ends up below the dab centre, and at -90 deg
        // above it. This is what makes Photoshop's counter-clockwise `Angl`
        // import as the negated angle (see formats::abr_brush_to_preset).
        let mut alpha = vec![0u8; 8 * 8];
        for y in 0..8 {
            for x in 4..8 {
                alpha[y * 8 + x] = 255;
            }
        }
        let tip = BrushTip {
            name: "half".into(),
            w: 8,
            h: 8,
            alpha,
            rotation: 0.0,
        };
        let dab = |rot: f32| Dab {
            x: 16.0,
            y: 16.0,
            size: 16.0,
            opacity: 1.0,
            hardness: 0.5,
            color: [255, 0, 0, 255],
            eraser: false,
            pencil: false,
            edge_boost: 0.0,
            rotation: rot,
        };
        // +90 deg (clockwise): right half paints below the centre.
        let mut px = vec![0u8; 32 * 32 * 4];
        apply_dab(&mut px, 32, 32, &dab(std::f32::consts::FRAC_PI_2), Some(&tip), None);
        let at = |x: usize, y: usize| px[(y * 32 + x) * 4 + 3];
        assert!(at(16, 21) > 200, "+90: below the centre paints");
        assert!(at(16, 11) < 40, "+90: above the centre clear");
        // -90 deg (counter-clockwise): mirrored.
        let mut px2 = vec![0u8; 32 * 32 * 4];
        apply_dab(&mut px2, 32, 32, &dab(-std::f32::consts::FRAC_PI_2), Some(&tip), None);
        let at2 = |x: usize, y: usize| px2[(y * 32 + x) * 4 + 3];
        assert!(at2(16, 11) > 200, "-90: above the centre paints");
        assert!(at2(16, 21) < 40, "-90: below the centre clear");
    }

    #[test]
    fn build_dabs_turns_only_tips_with_an_authored_angle() {
        let mut cfg = test_cfg();
        let bar = BrushTip {
            name: "bar".into(),
            w: 8,
            h: 2,
            alpha: vec![255; 16],
            rotation: 0.0,
        };
        cfg.tip = Some(bar);
        // No authored angle: the tip stays fixed for every stroke direction.
        let v = build_dabs(BrushTool::Brush, &cfg, 0.0, 0.0, 1.0, 0.0, 40.0, 1.0);
        assert!(v.iter().all(|d| d.rotation.abs() < 1e-6));
        cfg.tip.as_mut().unwrap().rotation = 0.2;
        // Authored angle: horizontal stroke -> 0, vertical stroke -> 90 degrees.
        let h = build_dabs(BrushTool::Brush, &cfg, 0.0, 0.0, 1.0, 40.0, 0.0, 1.0);
        assert!(h.iter().all(|d| d.rotation.abs() < 1e-6));
        let v = build_dabs(BrushTool::Brush, &cfg, 0.0, 0.0, 1.0, 0.0, 40.0, 1.0);
        let want = std::f32::consts::FRAC_PI_2;
        assert!(v.iter().all(|d| (d.rotation - want).abs() < 1e-4));
        cfg.tip = None;
        let none = build_dabs(BrushTool::Brush, &cfg, 0.0, 0.0, 1.0, 0.0, 40.0, 1.0);
        assert!(none.iter().all(|d| d.rotation.abs() < 1e-6));
    }

    #[test]
    fn tip_authored_rotation_is_applied() {
        // ABR tips carry an authored angle (Photoshop `Angl`); it must be
        // honoured or imports sit at the wrong orientation.
        let mut alpha = vec![0u8; 8 * 8];
        for y in 0..8 {
            for x in 4..8 {
                alpha[y * 8 + x] = 255;
            }
        }
        let mut tip = BrushTip {
            name: "half".into(),
            w: 8,
            h: 8,
            alpha,
            rotation: 0.0,
        };
        let dab = Dab {
            x: 16.0,
            y: 16.0,
            size: 16.0,
            opacity: 1.0,
            hardness: 0.5,
            color: [255, 0, 0, 255],
            eraser: false,
            pencil: false,
            edge_boost: 0.0,
            rotation: 0.0,
        };
        let mut px = vec![0u8; 32 * 32 * 4];
        apply_dab(&mut px, 32, 32, &dab, Some(&tip), None);
        let at = |x: usize, y: usize| px[(y * 32 + x) * 4 + 3];
        assert!(at(21, 16) > 200, "unrotated tip: right half paints");
        assert!(at(11, 16) < 40, "unrotated tip: left half clear");

        tip.rotation = std::f32::consts::PI;
        let mut px2 = vec![0u8; 32 * 32 * 4];
        apply_dab(&mut px2, 32, 32, &dab, Some(&tip), None);
        let at2 = |x: usize, y: usize| px2[(y * 32 + x) * 4 + 3];
        assert!(at2(11, 16) > 200, "authored 180 deg: left half paints");
        assert!(at2(21, 16) < 40, "authored 180 deg: right half clear");
    }

    #[test]
    fn elongated_tip_keeps_its_aspect_ratio() {
        // 4x1 bar: the long side spans the dab size, the short side keeps its
        // ratio instead of being stretched into a square.
        let tip = BrushTip {
            name: "bar".into(),
            w: 4,
            h: 1,
            alpha: vec![255; 4],
            rotation: 0.0,
        };
        let dab = Dab {
            x: 32.0,
            y: 32.0,
            size: 40.0,
            opacity: 1.0,
            hardness: 1.0,
            color: [255, 0, 0, 255],
            eraser: false,
            pencil: false,
            edge_boost: 0.0,
            rotation: 0.0,
        };
        let mut px = vec![0u8; 64 * 64 * 4];
        apply_dab(&mut px, 64, 64, &dab, Some(&tip), None);
        let at = |x: usize, y: usize| px[(y * 64 + x) * 4 + 3];
        assert!(at(47, 32) > 200, "long axis reaches the dab edge");
        assert!(at(32, 36) > 200, "short axis is 10px thick");
        assert!(at(32, 42) < 40, "short axis does not stretch to the dab size");
    }

    #[test]
    fn only_tips_with_an_authored_angle_turn_with_the_stroke() {
        let mut dot = BrushTip {
            name: "dot".into(),
            w: 8,
            h: 8,
            alpha: vec![255; 64],
            rotation: 0.0,
        };
        // Even a tip that is not square must stay fixed without an authored angle.
        dot.w = 4;
        dot.alpha = vec![255; 32];
        assert!(!dot.turns_with_stroke());
        dot.rotation = 0.5;
        assert!(dot.turns_with_stroke());
    }

    #[test]
    fn dab_extent_covers_turned_corners_and_keeps_bars_thin() {
        let square = BrushTip {
            name: "sq".into(),
            w: 8,
            h: 8,
            alpha: vec![255; 64],
            rotation: 0.0,
        };
        let turned = Dab {
            x: 0.0,
            y: 0.0,
            size: 40.0,
            opacity: 1.0,
            hardness: 1.0,
            color: [0, 0, 0, 255],
            eraser: false,
            pencil: false,
            edge_boost: 0.0,
            rotation: std::f32::consts::FRAC_PI_4,
        };
        // A square turned 45° has corners at size/2 * sqrt(2) on both axes.
        let (ex, ey) = dab_extent(&turned, Some(&square));
        let corner = 20.0 * 2f32.sqrt();
        assert!((ex - corner).abs() < 1e-3 && (ey - corner).abs() < 1e-3);

        let bar = BrushTip {
            name: "bar".into(),
            w: 4,
            h: 1,
            alpha: vec![255; 4],
            rotation: 0.0,
        };
        let flat = Dab {
            rotation: 0.0,
            ..turned
        };
        let (bx, by) = dab_extent(&flat, Some(&bar));
        assert!((bx - 20.0).abs() < 1e-3, "long side spans the dab");
        assert!((by - 5.0).abs() < 1e-3, "short side is 10px thick, got {by}");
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
    fn color_jitter_varies_dab_colors() {
        // Hue jitter spreads dabs across the hue circle deterministically.
        let mut cfg = test_cfg();
        cfg.hue_jitter = 1.0;
        let a = build_dabs(BrushTool::Brush, &cfg, 0.0, 0.0, 1.0, 80.0, 0.0, 1.0);
        assert!(a.len() > 4);
        let distinct: std::collections::HashSet<[u8; 4]> =
            a.iter().map(|d| d.color).collect();
        assert!(distinct.len() > 1, "hue jitter varies the dab color");
        assert!(
            a.iter().all(|d| d.color[3] == cfg.color[3]),
            "alpha is never jittered"
        );
        // Deterministic: the same stroke paints the same colors.
        let b = build_dabs(BrushTool::Brush, &cfg, 0.0, 0.0, 1.0, 80.0, 0.0, 1.0);
        for (x, y) in a.iter().zip(b.iter()) {
            assert_eq!(x.color, y.color);
        }
        // Off by default: every dab keeps the base color.
        cfg.hue_jitter = 0.0;
        let plain = build_dabs(BrushTool::Brush, &cfg, 0.0, 0.0, 1.0, 80.0, 0.0, 1.0);
        assert!(plain.iter().all(|d| d.color == cfg.color));
        // Saturation/value jitter on a gray base moves brightness only.
        let mut gray = test_cfg();
        gray.color = [128, 128, 128, 255];
        gray.val_jitter = 1.0;
        let g = build_dabs(BrushTool::Brush, &gray, 0.0, 0.0, 1.0, 80.0, 0.0, 1.0);
        let gd: std::collections::HashSet<[u8; 4]> = g.iter().map(|d| d.color).collect();
        assert!(gd.len() > 1, "val jitter varies brightness");
        assert!(
            g.iter().all(|d| d.color[0] == d.color[1] && d.color[1] == d.color[2]),
            "no hue introduced without hue jitter"
        );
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
