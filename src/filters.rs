//! Pixel filters and gradient fills for straight-alpha sRGB RGBA8 buffers.

use serde::{Deserialize, Serialize};

const MAX_BLUR_RADIUS: f32 = 200.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum FilterKind {
    GaussianBlur {
        radius: f32,
    },
    Sharpen {
        amount: f32,
        radius: f32,
    },
    Noise {
        amount: f32,
        monochrome: bool,
        seed: u32,
    },
    HueSaturation {
        hue: f32,
        saturation: f32,
        lightness: f32,
    },
    BrightnessContrast {
        brightness: f32,
        contrast: f32,
    },
    Levels {
        black: u8,
        white: u8,
        gamma: f32,
    },
    Invert,
    Desaturate,
}

/// True when `kind` changes each pixel from its own colour alone. Only these
/// can run as a live adjustment layer, since neighbourhood filters would show
/// seams at the edges of each composited rect.
pub fn is_pointwise(kind: FilterKind) -> bool {
    matches!(
        kind,
        FilterKind::BrightnessContrast { .. }
            | FilterKind::HueSaturation { .. }
            | FilterKind::Levels { .. }
            | FilterKind::Invert
            | FilterKind::Desaturate
    )
}

/// Runs `kind` over the whole `w` x `h` buffer. Empty regions, and buffers
/// shorter than `w * h * 4` bytes, are left untouched.
pub fn apply(kind: FilterKind, px: &mut [u8], w: usize, h: usize) {
    let Some(px) = region(px, w, h) else { return };
    match kind {
        FilterKind::GaussianBlur { radius } => {
            let r = radius.clamp(0.0, MAX_BLUR_RADIUS);
            if r > 0.0 {
                let out = blurred(px, w, h, r);
                px.copy_from_slice(&out);
            }
        }
        FilterKind::Sharpen { amount, radius } => sharpen(px, w, h, amount, radius),
        FilterKind::Noise {
            amount,
            monochrome,
            seed,
        } => noise(px, amount, monochrome, seed),
        FilterKind::HueSaturation {
            hue,
            saturation,
            lightness,
        } => hue_saturation(px, hue, saturation, lightness),
        FilterKind::BrightnessContrast {
            brightness,
            contrast,
        } => brightness_contrast(px, brightness, contrast),
        FilterKind::Levels {
            black,
            white,
            gamma,
        } => levels(px, black, white, gamma),
        FilterKind::Invert => map_rgb(px, |v| 255 - v),
        FilterKind::Desaturate => desaturate(px),
    }
}

/// Paints a linear or radial gradient from `fg` to `bg`, composited over the
/// existing pixels. For radial gradients `start` is the centre and the radius
/// is the distance to `end`. Zero-length gradients fill with `bg`.
#[allow(clippy::too_many_arguments)]
pub fn gradient(
    px: &mut [u8],
    w: usize,
    h: usize,
    mask: Option<&[u8]>,
    start: (f32, f32),
    end: (f32, f32),
    radial: bool,
    fg: [u8; 4],
    bg: [u8; 4],
) {
    gradient_stops(px, w, h, mask, start, end, radial, &[(0.0, fg), (1.0, bg)]);
}

/// Returns `stops` ordered by position, positions clamped to 0..=1.
pub fn sorted_stops(stops: &[(f32, [u8; 4])]) -> Vec<(f32, [u8; 4])> {
    let mut v: Vec<_> = stops.iter().map(|&(p, c)| (p.clamp(0.0, 1.0), c)).collect();
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    v
}

/// Colour at `t` along stops that are already sorted by position. Before the
/// first stop and after the last the end colours hold.
pub fn sample_stops(stops: &[(f32, [u8; 4])], t: f32) -> [f32; 4] {
    let to_f = |c: [u8; 4]| c.map(f32::from);
    let (Some(first), Some(last)) = (stops.first(), stops.last()) else {
        return [0.0; 4];
    };
    if t <= first.0 {
        return to_f(first.1);
    }
    if t >= last.0 {
        return to_f(last.1);
    }
    for pair in stops.windows(2) {
        let ((p0, c0), (p1, c1)) = (pair[0], pair[1]);
        if t <= p1 {
            let span = p1 - p0;
            let u = if span <= f32::EPSILON { 1.0 } else { (t - p0) / span };
            let (a, b) = (to_f(c0), to_f(c1));
            return std::array::from_fn(|k| a[k] + (b[k] - a[k]) * u);
        }
    }
    to_f(last.1)
}

/// Like [`gradient`] but with any number of colour stops (position 0..=1 along
/// the drag, in any order).
#[allow(clippy::too_many_arguments)]
pub fn gradient_stops(
    px: &mut [u8],
    w: usize,
    h: usize,
    mask: Option<&[u8]>,
    start: (f32, f32),
    end: (f32, f32),
    radial: bool,
    stops: &[(f32, [u8; 4])],
) {
    let Some(px) = region(px, w, h) else { return };
    if stops.is_empty() {
        return;
    }
    let stops = sorted_stops(stops);
    let mask = mask.filter(|m| m.len() == w * h);
    let (dx, dy) = (end.0 - start.0, end.1 - start.1);
    let len2 = dx * dx + dy * dy;
    let len = len2.sqrt();
    let degenerate = len2 <= 0.0;

    for (i, d) in px.chunks_exact_mut(4).enumerate() {
        let rx = (i % w) as f32 + 0.5 - start.0;
        let ry = (i / w) as f32 + 0.5 - start.1;
        let t = if degenerate {
            1.0
        } else if radial {
            ((rx * rx + ry * ry).sqrt() / len).clamp(0.0, 1.0)
        } else {
            ((rx * dx + ry * dy) / len2).clamp(0.0, 1.0)
        };
        let coverage = mask.map_or(1.0, |m| f32::from(m[i]) / 255.0);
        let src = sample_stops(&stops, t);

        let sa = src[3] / 255.0 * coverage;
        if sa <= 0.0 {
            continue;
        }
        let da = f32::from(d[3]) / 255.0;
        let oa = sa + da * (1.0 - sa);
        for (c, &s) in d[..3].iter_mut().zip(&src[..3]) {
            let dc = f32::from(*c);
            *c = ((s * sa + dc * da * (1.0 - sa)) / oa)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
        d[3] = (oa * 255.0).round().clamp(0.0, 255.0) as u8;
    }
}

/// Returns the leading `w * h * 4` bytes of `px`, or `None` for an empty
/// region or a buffer that is too short.
fn region(px: &mut [u8], w: usize, h: usize) -> Option<&mut [u8]> {
    if w == 0 || h == 0 {
        return None;
    }
    let len = w.checked_mul(h)?.checked_mul(4)?;
    px.get_mut(..len)
}

/// Applies a lookup table to R, G and B; alpha is untouched.
fn map_rgb(px: &mut [u8], f: impl Fn(u8) -> u8) {
    let mut lut = [0u8; 256];
    for (v, out) in lut.iter_mut().enumerate() {
        *out = f(v as u8);
    }
    for p in px.chunks_exact_mut(4) {
        for c in &mut p[..3] {
            *c = lut[usize::from(*c)];
        }
    }
}

/// Separable gaussian blur on premultiplied colour, then un-premultiplied.
fn blurred(px: &[u8], w: usize, h: usize, sigma: f32) -> Vec<u8> {
    let kernel = gaussian_kernel(sigma);
    let mut a = vec![0.0f32; w * h * 4];
    for (src, dst) in px.chunks_exact(4).zip(a.chunks_exact_mut(4)) {
        let alpha = f32::from(src[3]);
        for (d, &c) in dst[..3].iter_mut().zip(&src[..3]) {
            *d = f32::from(c) * alpha / 255.0;
        }
        dst[3] = alpha;
    }

    let mut tmp = vec![0.0f32; a.len()];
    convolve(&a, &mut tmp, w, h, &kernel, true);
    convolve(&tmp, &mut a, w, h, &kernel, false);

    let mut out = vec![0u8; a.len()];
    for (src, dst) in a.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
        let alpha = src[3];
        if alpha > 0.0 {
            for (d, &c) in dst[..3].iter_mut().zip(&src[..3]) {
                *d = (c * 255.0 / alpha).round().clamp(0.0, 255.0) as u8;
            }
        }
        dst[3] = alpha.round().clamp(0.0, 255.0) as u8;
    }
    out
}

fn gaussian_kernel(sigma: f32) -> Vec<f32> {
    let reach = (3.0 * sigma).ceil() as usize;
    let denom = 2.0 * sigma * sigma;
    let mut kernel: Vec<f32> = (0..2 * reach + 1)
        .map(|j| {
            let d = j as f32 - reach as f32;
            if d == 0.0 {
                1.0
            } else {
                (-(d * d) / denom).exp()
            }
        })
        .collect();
    let sum: f32 = kernel.iter().sum();
    kernel.iter_mut().for_each(|v| *v /= sum);
    kernel
}

/// One separable pass over 4-channel float data with clamp-to-edge sampling.
fn convolve(src: &[f32], dst: &mut [f32], w: usize, h: usize, kernel: &[f32], horizontal: bool) {
    let reach = kernel.len() / 2;
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0.0f32; 4];
            for (j, &wt) in kernel.iter().enumerate() {
                let (sx, sy) = if horizontal {
                    ((x + j).saturating_sub(reach).min(w - 1), y)
                } else {
                    (x, (y + j).saturating_sub(reach).min(h - 1))
                };
                let i = (sy * w + sx) * 4;
                for (a, &s) in acc.iter_mut().zip(&src[i..i + 4]) {
                    *a += s * wt;
                }
            }
            let o = (y * w + x) * 4;
            dst[o..o + 4].copy_from_slice(&acc);
        }
    }
}

fn sharpen(px: &mut [u8], w: usize, h: usize, amount: f32, radius: f32) {
    let amt = amount.clamp(0.0, 5.0);
    let r = radius.clamp(0.0, MAX_BLUR_RADIUS);
    if amt <= 0.0 || r <= 0.0 {
        return;
    }
    let blur = blurred(px, w, h, r);
    for (p, b) in px.chunks_exact_mut(4).zip(blur.chunks_exact(4)) {
        if p[3] == 0 {
            continue;
        }
        for (o, &bl) in p[..3].iter_mut().zip(&b[..3]) {
            let orig = f32::from(*o);
            *o = (orig + amt * (orig - f32::from(bl)))
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }
}

fn noise(px: &mut [u8], amount: f32, monochrome: bool, seed: u32) {
    let amt = amount.clamp(0.0, 1.0);
    if amt <= 0.0 {
        return;
    }
    let span = amt * 255.0;
    for (i, p) in px.chunks_exact_mut(4).enumerate() {
        if p[3] == 0 {
            continue;
        }
        for (c, v) in p[..3].iter_mut().enumerate() {
            let chan = if monochrome { 0 } else { c as u32 };
            let offset = (noise_unit(seed, i as u32, chan) * 2.0 - 1.0) * span;
            *v = (f32::from(*v) + offset).round().clamp(0.0, 255.0) as u8;
        }
    }
}

/// Hashes (seed, pixel, channel) to [0, 1] with a murmur3-style finaliser.
fn noise_unit(seed: u32, idx: u32, chan: u32) -> f32 {
    let mut x =
        seed ^ idx.wrapping_mul(0x9E37_79B9) ^ chan.wrapping_mul(0x85EB_CA6B).rotate_left(16);
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^= x >> 16;
    x as f32 / u32::MAX as f32
}

fn hue_saturation(px: &mut [u8], hue: f32, saturation: f32, lightness: f32) {
    let shift = hue.rem_euclid(360.0);
    let sat_scale = 1.0 + saturation.clamp(-100.0, 100.0) / 100.0;
    let light_shift = lightness.clamp(-100.0, 100.0) / 100.0;
    for p in px.chunks_exact_mut(4) {
        let (h, s, l) = rgb_to_hsl(f32::from(p[0]), f32::from(p[1]), f32::from(p[2]));
        let (r, g, b) = hsl_to_rgb(
            (h + shift).rem_euclid(360.0),
            (s * sat_scale).clamp(0.0, 1.0),
            (l + light_shift).clamp(0.0, 1.0),
        );
        p[0] = unit_to_u8(r);
        p[1] = unit_to_u8(g);
        p[2] = unit_to_u8(b);
    }
}

fn unit_to_u8(v: f32) -> u8 {
    (v * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Takes RGB in 0..=255 and returns (hue in degrees, saturation 0..1, lightness 0..1).
fn rgb_to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let (r, g, b) = (r / 255.0, g / 255.0, b / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d <= 0.0 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h * 60.0, s, l)
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (f32, f32, f32) {
    if s <= 0.0 {
        return (l, l, l);
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let hk = h / 360.0;
    (
        hue_to_rgb(p, q, hk + 1.0 / 3.0),
        hue_to_rgb(p, q, hk),
        hue_to_rgb(p, q, hk - 1.0 / 3.0),
    )
}

fn hue_to_rgb(p: f32, q: f32, t: f32) -> f32 {
    let t = t.rem_euclid(1.0);
    if t < 1.0 / 6.0 {
        p + (q - p) * 6.0 * t
    } else if t < 0.5 {
        q
    } else if t < 2.0 / 3.0 {
        p + (q - p) * (2.0 / 3.0 - t) * 6.0
    } else {
        p
    }
}

fn brightness_contrast(px: &mut [u8], brightness: f32, contrast: f32) {
    let shift = brightness.clamp(-100.0, 100.0) * 255.0 / 100.0;
    let c = contrast.clamp(-100.0, 100.0);
    let factor = 259.0 * (c + 255.0) / (255.0 * (259.0 - c));
    map_rgb(px, |v| {
        let b = (f32::from(v) + shift).clamp(0.0, 255.0);
        (factor * (b - 128.0) + 128.0).round().clamp(0.0, 255.0) as u8
    });
}

fn levels(px: &mut [u8], black: u8, white: u8, gamma: f32) {
    if white <= black || gamma.is_nan() || gamma <= 0.0 {
        return;
    }
    let lo = f32::from(black);
    let span = f32::from(white) - lo;
    let inv_gamma = 1.0 / gamma;
    map_rgb(px, |v| {
        let t = ((f32::from(v) - lo) / span).clamp(0.0, 1.0);
        (t.powf(inv_gamma) * 255.0).round().clamp(0.0, 255.0) as u8
    });
}

fn desaturate(px: &mut [u8]) {
    for p in px.chunks_exact_mut(4) {
        let lum = 0.299 * f32::from(p[0]) + 0.587 * f32::from(p[1]) + 0.114 * f32::from(p[2]);
        let lum = lum.round().clamp(0.0, 255.0) as u8;
        p[..3].fill(lum);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: usize, h: usize, c: [u8; 4]) -> Vec<u8> {
        c.iter().copied().cycle().take(w * h * 4).collect()
    }

    fn ramp() -> Vec<u8> {
        (0..=255u8).flat_map(|v| [v, v, v, 128]).collect()
    }

    fn run(kind: FilterKind, px: &[u8], w: usize, h: usize) -> Vec<u8> {
        let mut out = px.to_vec();
        apply(kind, &mut out, w, h);
        out
    }

    #[test]
    fn blur_spreads_single_white_pixel() {
        let (w, h) = (21, 21);
        let mut px = solid(w, h, [0, 0, 0, 255]);
        let i = (10 * w + 10) * 4;
        px[i..i + 3].fill(255);
        let out = run(FilterKind::GaussianBlur { radius: 1.0 }, &px, w, h);
        let red = |x: usize, y: usize| out[(y * w + x) * 4];
        assert!(red(10, 10) < 255 && red(10, 10) > red(11, 10));
        assert!(red(11, 10) > red(11, 11) && red(11, 11) > 0);
        let total: u32 = out.chunks_exact(4).map(|p| u32::from(p[0])).sum();
        assert!(total.abs_diff(255) <= 25, "total red was {total}");
        assert!(out.chunks_exact(4).all(|p| p[3] == 255));
    }

    #[test]
    fn blur_radius_zero_is_noop() {
        let px: Vec<u8> = (0..48).map(|i| (i * 37 % 256) as u8).collect();
        assert_eq!(run(FilterKind::GaussianBlur { radius: 0.0 }, &px, 4, 3), px);
    }

    #[test]
    fn invert_twice_is_identity() {
        let orig = ramp();
        let once = run(FilterKind::Invert, &orig, 256, 1);
        assert_eq!(run(FilterKind::Invert, &once, 256, 1), orig);
    }

    #[test]
    fn desaturate_equalises_channels_and_keeps_alpha() {
        let px: Vec<u8> = (0..16 * 16 * 4).map(|i| (i * 13 % 256) as u8).collect();
        let out = run(FilterKind::Desaturate, &px, 16, 16);
        for (p, q) in out.chunks_exact(4).zip(px.chunks_exact(4)) {
            assert!(p[0] == p[1] && p[1] == p[2]);
            assert_eq!(p[3], q[3]);
        }
    }

    #[test]
    fn levels_identity() {
        let orig = ramp();
        let kind = FilterKind::Levels {
            black: 0,
            white: 255,
            gamma: 1.0,
        };
        assert_eq!(run(kind, &orig, 256, 1), orig);
    }

    #[test]
    fn brightness_contrast_zero_is_identity() {
        let orig = ramp();
        let kind = FilterKind::BrightnessContrast {
            brightness: 0.0,
            contrast: 0.0,
        };
        assert_eq!(run(kind, &orig, 256, 1), orig);
    }

    #[test]
    fn hue_saturation_zero_is_identity() {
        let mut orig = Vec::new();
        for r in (0..=255u8).step_by(17) {
            for g in (0..=255u8).step_by(17) {
                for b in (0..=255u8).step_by(17) {
                    orig.extend_from_slice(&[r, g, b, 200]);
                }
            }
        }
        let n = orig.len() / 4;
        let kind = FilterKind::HueSaturation {
            hue: 0.0,
            saturation: 0.0,
            lightness: 0.0,
        };
        let out = run(kind, &orig, n, 1);
        assert!(out.iter().zip(&orig).all(|(a, b)| a.abs_diff(*b) <= 1));
    }

    #[test]
    fn noise_zero_is_identity() {
        let orig = ramp();
        let kind = FilterKind::Noise {
            amount: 0.0,
            monochrome: false,
            seed: 7,
        };
        assert_eq!(run(kind, &orig, 256, 1), orig);
    }

    #[test]
    fn noise_leaves_transparent_pixels_alone() {
        let orig = solid(4, 4, [10, 20, 30, 0]);
        let kind = FilterKind::Noise {
            amount: 1.0,
            monochrome: false,
            seed: 99,
        };
        assert_eq!(run(kind, &orig, 4, 4), orig);
    }

    #[test]
    fn noise_changes_opaque_pixels_monochrome() {
        let orig = solid(4, 4, [100, 100, 100, 255]);
        let kind = FilterKind::Noise {
            amount: 0.5,
            monochrome: true,
            seed: 3,
        };
        let out = run(kind, &orig, 4, 4);
        assert!(out.chunks_exact(4).any(|p| p[0] != 100));
        assert!(out.chunks_exact(4).all(|p| p[0] == p[1] && p[1] == p[2]));
    }

    #[test]
    fn linear_gradient_black_to_white_increases() {
        let (w, h) = (10, 1);
        let mut px = solid(w, h, [0, 0, 0, 0]);
        let (fg, bg) = ([0, 0, 0, 255], [255; 4]);
        gradient(&mut px, w, h, None, (0.0, 0.0), (10.0, 0.0), false, fg, bg);
        let reds: Vec<u8> = px.chunks_exact(4).map(|p| p[0]).collect();
        assert!(reds.windows(2).all(|p| p[0] < p[1]), "{reds:?}");
        assert!(px.chunks_exact(4).all(|p| p[3] == 255));
    }

    #[test]
    fn gradient_zero_mask_leaves_pixels_unchanged() {
        let (w, h) = (3, 2);
        let orig: Vec<u8> = (0..w * h * 4).map(|i| (i * 29 % 256) as u8).collect();
        let mut px = orig.clone();
        let mask = vec![0u8; w * h];
        let (fg, bg) = ([255, 0, 0, 255], [0, 0, 255, 255]);
        gradient(
            &mut px,
            w,
            h,
            Some(&mask),
            (0.0, 0.0),
            (3.0, 0.0),
            false,
            fg,
            bg,
        );
        assert_eq!(px, orig);
    }

    #[test]
    fn zero_length_gradient_fills_with_background() {
        let mut px = solid(2, 2, [0, 0, 0, 0]);
        let (fg, bg) = ([255, 0, 0, 255], [0, 0, 255, 255]);
        gradient(&mut px, 2, 2, None, (1.0, 1.0), (1.0, 1.0), false, fg, bg);
        assert!(px.chunks_exact(4).all(|p| p == [0, 0, 255, 255]));
    }

    #[test]
    fn three_stops_pass_through_the_middle_colour() {
        let stops = sorted_stops(&[
            (1.0, [0, 0, 255, 255]),
            (0.0, [255, 0, 0, 255]),
            (0.5, [0, 255, 0, 255]),
        ]);
        assert_eq!(sample_stops(&stops, 0.0), [255.0, 0.0, 0.0, 255.0]);
        assert_eq!(sample_stops(&stops, 0.5), [0.0, 255.0, 0.0, 255.0]);
        assert_eq!(sample_stops(&stops, 1.0), [0.0, 0.0, 255.0, 255.0]);
        assert_eq!(sample_stops(&stops, 0.25), [127.5, 127.5, 0.0, 255.0]);

        let mut px = vec![0u8; 11 * 4];
        gradient_stops(&mut px, 11, 1, None, (0.0, 0.0), (11.0, 0.0), false, &stops);
        assert!(px[5 * 4 + 1] > 200, "middle pixel should be mostly green");
    }

    #[test]
    fn zero_sized_inputs_do_not_panic() {
        let kinds = [
            FilterKind::GaussianBlur { radius: 3.0 },
            FilterKind::Sharpen {
                amount: 1.0,
                radius: 2.0,
            },
            FilterKind::Noise {
                amount: 1.0,
                monochrome: false,
                seed: 1,
            },
            FilterKind::HueSaturation {
                hue: 30.0,
                saturation: 20.0,
                lightness: 10.0,
            },
            FilterKind::BrightnessContrast {
                brightness: 10.0,
                contrast: 10.0,
            },
            FilterKind::Levels {
                black: 10,
                white: 200,
                gamma: 1.2,
            },
            FilterKind::Invert,
            FilterKind::Desaturate,
        ];
        let mut px: Vec<u8> = Vec::new();
        for kind in kinds {
            apply(kind, &mut px, 0, 0);
            apply(kind, &mut px, 0, 5);
            apply(kind, &mut px, 5, 0);
            let mut short = vec![1u8, 2, 3];
            apply(kind, &mut short, 1, 1);
            assert_eq!(short, [1, 2, 3]);
        }
        gradient(
            &mut px,
            0,
            0,
            None,
            (0.0, 0.0),
            (1.0, 1.0),
            true,
            [0; 4],
            [0; 4],
        );
        gradient(
            &mut px,
            0,
            4,
            None,
            (0.0, 0.0),
            (1.0, 1.0),
            false,
            [0; 4],
            [0; 4],
        );
    }
}
