//! Liquify warp: a per-pixel displacement field built from brush dabs and
//! applied to straight-alpha RGBA buffers with premultiplied bilinear sampling.

/// Brush behaviour for a single liquify dab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiquifyMode {
    Push,
    TwirlCw,
    TwirlCcw,
    Bloat,
    Pucker,
}

/// Per-pixel displacement field. Output pixel `p` samples the source at `p - d(p)`.
pub struct LiquifyWarp {
    w: usize,
    h: usize,
    dx: Vec<f32>,
    dy: Vec<f32>,
}

/// Total displacement per pixel is capped at this multiple of the dab radius.
const MAX_DISPLACEMENT_RADII: f32 = 2.0;

/// Smooth falloff: 1 at the centre, 0 at the radius.
#[inline]
fn falloff(d: f32, r: f32) -> f32 {
    let t = 1.0 - d / r;
    t * t
}

fn clamp_magnitude(x: &mut f32, y: &mut f32, max: f32) {
    let m2 = *x * *x + *y * *y;
    if m2 > max * max {
        let s = max / m2.sqrt();
        *x *= s;
        *y *= s;
    }
}

/// Floors a float coordinate into `0..=n` without ever exceeding `n`.
fn clamp_index(v: f32, n: usize) -> usize {
    (v.floor().max(0.0) as usize).min(n)
}

/// Bilinear sample at index-space coordinates `(fx, fy)`. Colour is interpolated
/// premultiplied by alpha, then un-premultiplied; out-of-bounds corners count as transparent.
fn sample_bilinear(src: &[u8], w: usize, h: usize, fx: f32, fy: f32) -> [u8; 4] {
    let x0 = fx.floor();
    let y0 = fy.floor();
    let tx = fx - x0;
    let ty = fy - y0;
    // acc[0..3] = sum(weight * alpha * channel), acc[3] = sum(weight * alpha)
    let mut acc = [0.0f32; 4];
    for (yy, wy) in [(y0, 1.0 - ty), (y0 + 1.0, ty)] {
        for (xx, wx) in [(x0, 1.0 - tx), (x0 + 1.0, tx)] {
            let weight = wx * wy;
            if weight <= 0.0 || xx < 0.0 || yy < 0.0 || xx >= w as f32 || yy >= h as f32 {
                continue;
            }
            let o = (yy as usize * w + xx as usize) * 4;
            let wa = weight * src[o + 3] as f32;
            for c in 0..3 {
                acc[c] += wa * src[o + c] as f32;
            }
            acc[3] += wa;
        }
    }
    if acc[3] <= 0.0 {
        return [0; 4];
    }
    let alpha = (acc[3] + 0.5).clamp(0.0, 255.0) as u8;
    [
        (acc[0] / acc[3] + 0.5).clamp(0.0, 255.0) as u8,
        (acc[1] / acc[3] + 0.5).clamp(0.0, 255.0) as u8,
        (acc[2] / acc[3] + 0.5).clamp(0.0, 255.0) as u8,
        alpha,
    ]
}

impl LiquifyWarp {
    /// Creates a warp with zero displacement. Zero-sized canvases are allowed and inert.
    pub fn new(w: usize, h: usize) -> Self {
        let n = w.checked_mul(h).unwrap_or(0);
        let (w, h) = if n == 0 { (0, 0) } else { (w, h) };
        Self {
            w,
            h,
            dx: vec![0.0; n],
            dy: vec![0.0; n],
        }
    }

    /// Applies one brush dab. `radius` and `cx`/`cy` are in pixels; `strength` is 0..1.
    pub fn dab(
        &mut self,
        mode: LiquifyMode,
        cx: f32,
        cy: f32,
        radius: f32,
        strength: f32,
        dir: (f32, f32),
    ) {
        let finite = [cx, cy, radius, strength, dir.0, dir.1]
            .iter()
            .all(|v| v.is_finite());
        if self.w == 0 || self.h == 0 || !finite || radius <= 0.0 || strength == 0.0 {
            return;
        }

        let r = radius;
        let r2 = r * r;
        let max_disp = MAX_DISPLACEMENT_RADII * r;
        let x_start = clamp_index(cx - r, self.w);
        let x_end = clamp_index(cx + r + 1.0, self.w);
        let y_start = clamp_index(cy - r, self.h);
        let y_end = clamp_index(cy + r + 1.0, self.h);

        // Twirl moves the sampling position around the centre rather than accumulating
        // a rotated offset, so repeated dabs compose correctly with existing displacement.
        let twirl_sign = match mode {
            LiquifyMode::TwirlCw => Some(1.0f32),
            LiquifyMode::TwirlCcw => Some(-1.0f32),
            _ => None,
        };

        for y in y_start..y_end {
            let py = y as f32 + 0.5;
            let ddy = py - cy;
            for x in x_start..x_end {
                let px = x as f32 + 0.5;
                let ddx = px - cx;
                let d2 = ddx * ddx + ddy * ddy;
                if d2 >= r2 {
                    continue;
                }
                let f = falloff(d2.sqrt(), r);
                let i = y * self.w + x;
                let (cur_x, cur_y) = (self.dx[i], self.dy[i]);

                let (mut nx, mut ny) = match mode {
                    LiquifyMode::Push => (cur_x + strength * f * dir.0, cur_y + strength * f * dir.1),
                    LiquifyMode::Bloat => {
                        let k = strength * f * 0.25;
                        (cur_x + ddx * k, cur_y + ddy * k)
                    }
                    LiquifyMode::Pucker => {
                        let k = strength * f * 0.25;
                        (cur_x - ddx * k, cur_y - ddy * k)
                    }
                    LiquifyMode::TwirlCw | LiquifyMode::TwirlCcw => {
                        let angle = twirl_sign.unwrap_or(1.0) * strength * f * 0.5;
                        // Content rotates by +angle (clockwise on screen, y down), so the
                        // sampling position rotates by -angle about the centre.
                        let (sin, cos) = (-angle).sin_cos();
                        let rx = px - cur_x - cx;
                        let ry = py - cur_y - cy;
                        let sx = cx + rx * cos - ry * sin;
                        let sy = cy + rx * sin + ry * cos;
                        (px - sx, py - sy)
                    }
                };
                clamp_magnitude(&mut nx, &mut ny, max_disp);
                self.dx[i] = nx;
                self.dy[i] = ny;
            }
        }
    }

    /// Writes the warped image into `dst`. Both buffers must be `w * h * 4` bytes;
    /// shorter buffers are left untouched.
    pub fn warp_into(&self, src: &[u8], dst: &mut [u8]) {
        self.warp_region_into(src, dst, (0, 0, self.w, self.h));
    }

    /// Like `warp_into`, but only rewrites pixels inside `region`
    /// `(x0, y0, x1_exclusive, y1_exclusive)`. Coordinates are clamped to the canvas.
    pub fn warp_region_into(&self, src: &[u8], dst: &mut [u8], region: (usize, usize, usize, usize)) {
        let n = match self.w.checked_mul(self.h).and_then(|p| p.checked_mul(4)) {
            Some(n) => n,
            None => return,
        };
        if n == 0 || src.len() < n || dst.len() < n {
            return;
        }
        let (rx0, ry0, rx1, ry1) = region;
        let (rx1, ry1) = (rx1.min(self.w), ry1.min(self.h));
        for y in ry0.min(ry1)..ry1 {
            for x in rx0.min(rx1)..rx1 {
                let i = y * self.w + x;
                let o = i * 4;
                let (ddx, ddy) = (self.dx[i], self.dy[i]);
                if ddx == 0.0 && ddy == 0.0 {
                    dst[o..o + 4].copy_from_slice(&src[o..o + 4]);
                    continue;
                }
                // Pixel centre (x + 0.5) minus displacement, expressed in index space.
                let px = sample_bilinear(src, self.w, self.h, x as f32 - ddx, y as f32 - ddy);
                dst[o..o + 4].copy_from_slice(&px);
            }
        }
    }

    pub fn is_identity(&self) -> bool {
        self.dx.iter().all(|&v| v == 0.0) && self.dy.iter().all(|&v| v == 0.0)
    }

    /// Bounding box `(x0, y0, x1_exclusive, y1_exclusive)` of displaced pixels, or `None`.
    pub fn bounds(&self) -> Option<(usize, usize, usize, usize)> {
        let mut found: Option<(usize, usize, usize, usize)> = None;
        for y in 0..self.h {
            for x in 0..self.w {
                let i = y * self.w + x;
                if self.dx[i] != 0.0 || self.dy[i] != 0.0 {
                    found = Some(match found {
                        None => (x, y, x + 1, y + 1),
                        Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1)),
                    });
                }
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_is_identity_with_no_bounds() {
        let warp = LiquifyWarp::new(5, 3);
        assert!(warp.is_identity());
        assert_eq!(warp.bounds(), None);
    }

    #[test]
    fn identity_warp_copies_exactly() {
        let (w, h) = (5usize, 4usize);
        let src: Vec<u8> = (0..w * h * 4).map(|i| (i * 37 % 256) as u8).collect();
        let mut dst = vec![0u8; src.len()];
        LiquifyWarp::new(w, h).warp_into(&src, &mut dst);
        assert_eq!(dst, src);
    }

    #[test]
    fn push_drags_red_column_right() {
        let (w, h) = (16usize, 16usize);
        let mut src = vec![0u8; w * h * 4];
        for y in 0..h {
            let o = (y * w + 8) * 4;
            src[o..o + 4].copy_from_slice(&[255, 0, 0, 255]);
        }
        let mut warp = LiquifyWarp::new(w, h);
        warp.dab(LiquifyMode::Push, 8.5, 8.5, 6.0, 1.0, (2.0, 0.0));
        assert!(warp.bounds().is_some());

        let mut dst = vec![0u8; src.len()];
        warp.warp_into(&src, &mut dst);
        let o = (8 * w + 9) * 4;
        assert_ne!(&dst[o..o + 4], &src[o..o + 4]);
        assert!(dst[o + 3] > 100, "alpha was {}", dst[o + 3]);
        assert!(dst[o] > 200 && dst[o + 1] < 10, "pixel was {:?}", &dst[o..o + 4]);
    }

    #[test]
    fn bloat_then_pucker_cancels() {
        let mut warp = LiquifyWarp::new(12, 12);
        warp.dab(LiquifyMode::Bloat, 6.0, 6.0, 4.0, 0.5, (0.0, 0.0));
        assert!(warp.bounds().is_some());
        warp.dab(LiquifyMode::Pucker, 6.0, 6.0, 4.0, 0.5, (0.0, 0.0));
        assert!(warp.is_identity());
    }

    #[test]
    fn twirl_keeps_opaque_pixels_opaque() {
        let (w, h) = (20usize, 20usize);
        let mut src = vec![0u8; w * h * 4];
        for (i, px) in src.chunks_exact_mut(4).enumerate() {
            px.copy_from_slice(&[(i * 7 % 256) as u8, (i * 13 % 256) as u8, 90, 255]);
        }
        for mode in [LiquifyMode::TwirlCw, LiquifyMode::TwirlCcw] {
            let mut warp = LiquifyWarp::new(w, h);
            warp.dab(mode, 10.0, 10.0, 6.0, 1.0, (0.0, 0.0));
            assert!(warp.bounds().is_some());
            let mut dst = vec![0u8; src.len()];
            warp.warp_into(&src, &mut dst);
            for px in dst.chunks_exact(4) {
                assert!(px[3] >= 254, "alpha dropped to {}", px[3]);
            }
        }
    }

    #[test]
    fn zero_sized_canvas_is_noop() {
        let mut warp = LiquifyWarp::new(0, 0);
        warp.dab(LiquifyMode::Push, 0.0, 0.0, 5.0, 1.0, (1.0, 1.0));
        assert!(warp.is_identity());
        assert_eq!(warp.bounds(), None);
        warp.warp_into(&[], &mut []);

        let mut warp = LiquifyWarp::new(0, 7);
        warp.dab(LiquifyMode::Bloat, 0.0, 3.0, 5.0, 1.0, (0.0, 0.0));
        assert!(warp.is_identity());
        warp.warp_into(&[], &mut []);
    }

    #[test]
    fn short_buffers_and_out_of_canvas_dabs_do_not_panic() {
        let mut warp = LiquifyWarp::new(4, 4);
        warp.dab(LiquifyMode::Push, -100.0, 500.0, 3.0, 1.0, (5.0, 5.0));
        assert!(warp.is_identity());

        warp.dab(LiquifyMode::TwirlCcw, f32::MAX, -f32::MAX, f32::MAX, 1.0, (0.0, 0.0));
        warp.dab(LiquifyMode::Bloat, -1.0, -1.0, 3.0, 1.0, (0.0, 0.0));
        assert!(warp.bounds().is_some());

        let src = vec![255u8; 4 * 4 * 4];
        let mut dst = vec![0u8; 4 * 4 * 4];
        warp.warp_into(&src, &mut dst);
        warp.warp_into(&src[..3], &mut dst);
        warp.warp_into(&src, &mut dst[..3]);
    }
}
