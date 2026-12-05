//! Smudge brush: drags existing paint along a stroke by blending each stamp
//! toward a pickup buffer that is carried from one stamp to the next.

const MIN_RADIUS: f32 = 0.5;
const MAX_RADIUS: f32 = 512.0;

pub struct Smudge {
    /// Premultiplied RGBA (0..255 floats), a `size` x `size` grid in stamp-local coordinates.
    pickup: Vec<[f32; 4]>,
    /// Brush diameter in pixels; the pickup grid is `size` cells per side.
    size: usize,
    active: bool,
}

impl Default for Smudge {
    fn default() -> Self {
        Self::new()
    }
}

impl Smudge {
    pub fn new() -> Self {
        Self {
            pickup: Vec::new(),
            size: 0,
            active: false,
        }
    }

    pub fn start(&mut self, px: &[u8], w: usize, h: usize, x: f32, y: f32, radius: f32) {
        if !(x.is_finite() && y.is_finite() && radius.is_finite()) {
            self.stop();
            return;
        }
        let r = clamp_radius(radius);
        let size = diameter_cells(r);
        let avg = disc_average(px, w, h, x, y, r);
        self.pickup = vec![avg; size * size];
        self.size = size;
        self.active = true;
    }

    pub fn dab(
        &mut self,
        px: &mut [u8],
        w: usize,
        h: usize,
        x: f32,
        y: f32,
        radius: f32,
        strength: f32,
    ) -> Option<(usize, usize, usize, usize)> {
        if !self.active || !x.is_finite() || !y.is_finite() || !radius.is_finite() || !strength.is_finite() {
            return None;
        }
        let size = self.size;
        if size == 0 || self.pickup.len() != size * size || !canvas_fits(px.len(), w, h) {
            return None;
        }

        let r = clamp_radius(radius);
        let s = strength.clamp(0.0, 1.0);
        let (ax, bx) = span(x - r, x + r, w);
        let (ay, by) = span(y - r, y + r, h);
        let mut rect: Option<(usize, usize, usize, usize)> = None;

        for iy in ay..by {
            let cy = iy as f32 + 0.5 - y;
            for ix in ax..bx {
                let cx = ix as f32 + 0.5 - x;
                let d = (cx * cx + cy * cy).sqrt();
                if d >= r {
                    continue;
                }
                rect = Some(match rect {
                    None => (ix, iy, ix + 1, iy + 1),
                    Some((x0, y0, x1, y1)) => (x0.min(ix), y0.min(iy), x1.max(ix + 1), y1.max(iy + 1)),
                });

                let falloff = (1.0 - d / r).powi(2);
                let amt = s * falloff;
                if amt <= 0.0 {
                    continue;
                }

                let gx = (((cx / r + 1.0) * 0.5 * size as f32).floor()).clamp(0.0, (size - 1) as f32) as usize;
                let gy = (((cy / r + 1.0) * 0.5 * size as f32).floor()).clamp(0.0, (size - 1) as f32) as usize;
                let cell = gy * size + gx;

                let o = (iy * w + ix) * 4;
                let under = to_premul(&px[o..o + 4]);
                let pick = self.pickup[cell];

                let mut out = [0.0f32; 4];
                for c in 0..4 {
                    out[c] = lerp(under[c], pick[c], amt);
                }
                let mut carry = [0.0f32; 4];
                for c in 0..4 {
                    carry[c] = lerp(pick[c], under[c], 0.5 * amt);
                }
                self.pickup[cell] = carry;
                write_straight(&mut px[o..o + 4], out);
            }
        }

        rect
    }

    pub fn stop(&mut self) {
        self.active = false;
    }

    pub fn is_active(&self) -> bool {
        self.active
    }
}

/// Premultiplied average of the pixels whose centres lie inside the disc.
pub fn disc_average(px: &[u8], w: usize, h: usize, x: f32, y: f32, radius: f32) -> [f32; 4] {
    if !canvas_fits(px.len(), w, h) || !x.is_finite() || !y.is_finite() || !radius.is_finite() {
        return [0.0; 4];
    }
    let r = clamp_radius(radius);
    let (ax, bx) = span(x - r, x + r, w);
    let (ay, by) = span(y - r, y + r, h);

    let mut sum = [0.0f32; 4];
    let mut n = 0usize;
    for iy in ay..by {
        let cy = iy as f32 + 0.5 - y;
        for ix in ax..bx {
            let cx = ix as f32 + 0.5 - x;
            if (cx * cx + cy * cy).sqrt() >= r {
                continue;
            }
            let o = (iy * w + ix) * 4;
            let p = to_premul(&px[o..o + 4]);
            for c in 0..4 {
                sum[c] += p[c];
            }
            n += 1;
        }
    }

    if n == 0 {
        // Radius too small to contain a pixel centre: fall back to the containing pixel.
        if x >= 0.0 && y >= 0.0 && x < w as f32 && y < h as f32 {
            let o = (y as usize * w + x as usize) * 4;
            return to_premul(&px[o..o + 4]);
        }
        return [0.0; 4];
    }
    let nf = n as f32;
    [sum[0] / nf, sum[1] / nf, sum[2] / nf, sum[3] / nf]
}

fn clamp_radius(r: f32) -> f32 {
    r.clamp(MIN_RADIUS, MAX_RADIUS)
}

fn diameter_cells(r: f32) -> usize {
    ((2.0 * r).ceil() as usize).max(1)
}

fn canvas_fits(len: usize, w: usize, h: usize) -> bool {
    if w == 0 || h == 0 {
        return false;
    }
    w.checked_mul(h)
        .and_then(|n| n.checked_mul(4))
        .is_some_and(|need| need <= len)
}

/// Pixel index range [lo, hi) covering a span in continuous coordinates, clamped to `max`.
fn span(lo: f32, hi: f32, max: usize) -> (usize, usize) {
    let m = max as f32;
    let a = lo.floor().clamp(0.0, m) as usize;
    let b = (hi.ceil() + 1.0).clamp(0.0, m) as usize;
    (a, b)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn to_premul(p: &[u8]) -> [f32; 4] {
    let a = p[3] as f32;
    let k = a / 255.0;
    [p[0] as f32 * k, p[1] as f32 * k, p[2] as f32 * k, a]
}

fn write_straight(p: &mut [u8], v: [f32; 4]) {
    let an = v[3].clamp(0.0, 255.0).round();
    if an <= 0.0 {
        p.copy_from_slice(&[0, 0, 0, 0]);
        return;
    }
    for c in 0..3 {
        p[c] = (v[c] * 255.0 / an).clamp(0.0, 255.0).round() as u8;
    }
    p[3] = an as u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: usize, h: usize, rgba: [u8; 4]) -> Vec<u8> {
        let mut v = Vec::with_capacity(w * h * 4);
        for _ in 0..w * h {
            v.extend_from_slice(&rgba);
        }
        v
    }

    fn at(px: &[u8], w: usize, x: usize, y: usize) -> [u8; 4] {
        let o = (y * w + x) * 4;
        [px[o], px[o + 1], px[o + 2], px[o + 3]]
    }

    #[test]
    fn new_is_inactive_and_dab_returns_none() {
        let mut s = Smudge::new();
        assert!(!s.is_active());
        let mut px = solid(8, 8, [255, 0, 0, 255]);
        assert_eq!(s.dab(&mut px, 8, 8, 4.0, 4.0, 2.0, 1.0), None);
    }

    #[test]
    fn dab_changes_pixels_near_stripe() {
        let (w, h) = (16, 16);
        let mut px = solid(w, h, [255, 0, 0, 255]);
        for y in 0..h {
            let o = (y * w + 8) * 4;
            px[o..o + 4].copy_from_slice(&[0, 0, 255, 255]);
        }
        let before = at(&px, w, 8, 8);

        let mut s = Smudge::new();
        s.start(&px, w, h, 8.5, 8.5, 2.0);
        assert!(s.is_active());
        let rect = s.dab(&mut px, w, h, 8.5, 8.5, 2.0, 0.5);

        assert_ne!(at(&px, w, 8, 8), before);
        assert_eq!(at(&px, w, 0, 0), [255, 0, 0, 255]);
        let (x0, y0, x1, y1) = rect.expect("dab should touch pixels");
        assert!(x0 <= 8 && 8 < x1 && y0 <= 8 && 8 < y1);
    }

    #[test]
    fn zero_strength_leaves_pixels_unchanged() {
        let (w, h) = (16, 16);
        let mut px = solid(w, h, [255, 0, 0, 255]);
        for y in 0..h {
            let o = (y * w + 8) * 4;
            px[o..o + 4].copy_from_slice(&[0, 0, 255, 255]);
        }
        let orig = px.clone();

        let mut s = Smudge::new();
        s.start(&px, w, h, 8.5, 8.5, 2.0);
        s.dab(&mut px, w, h, 8.5, 8.5, 2.0, 0.0);
        assert_eq!(px, orig);
    }

    #[test]
    fn dab_rect_contains_stamp_centre() {
        let (w, h) = (32, 32);
        let mut px = solid(w, h, [10, 20, 30, 255]);
        let mut s = Smudge::new();
        s.start(&px, w, h, 10.5, 10.5, 3.0);
        let (x0, y0, x1, y1) = s
            .dab(&mut px, w, h, 10.5, 10.5, 3.0, 0.5)
            .expect("dab should touch pixels");
        assert!(x0 <= 10 && 10 < x1);
        assert!(y0 <= 10 && 10 < y1);
        assert!(x1 <= w && y1 <= h);
    }

    #[test]
    fn disc_average_of_uniform_colour_is_that_colour() {
        let (w, h) = (16, 16);
        let px = solid(w, h, [200, 100, 50, 255]);
        let avg = disc_average(&px, w, h, 8.0, 8.0, 4.0);
        assert!((avg[0] - 200.0).abs() < 1e-3);
        assert!((avg[1] - 100.0).abs() < 1e-3);
        assert!((avg[2] - 50.0).abs() < 1e-3);
        assert!((avg[3] - 255.0).abs() < 1e-3);
    }

    #[test]
    fn zero_width_canvas_does_not_panic() {
        let mut s = Smudge::new();
        s.start(&[], 0, 0, 0.0, 0.0, 3.0);
        let mut px: Vec<u8> = Vec::new();
        assert_eq!(s.dab(&mut px, 0, 0, 0.0, 0.0, 3.0, 1.0), None);
        assert_eq!(disc_average(&[], 0, 0, 0.0, 0.0, 3.0), [0.0; 4]);
    }

    #[test]
    fn dab_far_outside_canvas_returns_none() {
        let (w, h) = (16, 16);
        let mut px = solid(w, h, [255, 0, 0, 255]);
        let mut s = Smudge::new();
        s.start(&px, w, h, 8.0, 8.0, 2.0);
        assert_eq!(s.dab(&mut px, w, h, -100.0, -100.0, 3.0, 1.0), None);
        assert_eq!(s.dab(&mut px, w, h, 500.0, 8.0, 3.0, 1.0), None);
        assert_eq!(px, solid(w, h, [255, 0, 0, 255]));
    }

    #[test]
    fn stop_deactivates() {
        let (w, h) = (8, 8);
        let mut px = solid(w, h, [0, 0, 0, 255]);
        let mut s = Smudge::new();
        s.start(&px, w, h, 4.0, 4.0, 2.0);
        s.stop();
        assert!(!s.is_active());
        assert_eq!(s.dab(&mut px, w, h, 4.0, 4.0, 2.0, 1.0), None);
    }
}
