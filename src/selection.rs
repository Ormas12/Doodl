//! Selection geometry: rectangle, ellipse, free lasso, click-polygon, and
//! smooth (Catmull-Rom) curve selections.
//!
//! A [`Selection`] is canvas-space bounds plus an optional binary mask
//! (`None` = the full rectangle, fast path). Masks are bounds-sized row-major
//! 0/255 bytes. Everything here is pure and unit-tested; `app.rs` owns the
//! interaction state machine.

use crate::common::IRect;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionShape {
    Rect,
    Ellipse,
    Lasso,
    Polygon,
    Smooth,
}

impl SelectionShape {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Rect => "Rectangle",
            Self::Ellipse => "Ellipse",
            Self::Lasso => "Lasso",
            Self::Polygon => "Polygon",
            Self::Smooth => "Smooth curve",
        }
    }

    pub fn all() -> &'static [SelectionShape] {
        &[
            Self::Rect,
            Self::Ellipse,
            Self::Lasso,
            Self::Polygon,
            Self::Smooth,
        ]
    }
}

#[derive(Debug, Clone)]
pub struct Selection {
    pub shape: SelectionShape,
    /// Canvas-clamped bounds.
    pub bounds: IRect,
    /// Bounds-sized mask, None = whole rectangle.
    pub mask: Option<Vec<u8>>,
    /// Canvas-space outline for marching ants.
    pub outline: Vec<(f32, f32)>,
}

impl Selection {
    pub fn rect(r: IRect) -> Self {
        let (x0, y0) = (r.x as f32, r.y as f32);
        let (x1, y1) = ((r.x + r.w as i32) as f32, (r.y + r.h as i32) as f32);
        Self {
            shape: SelectionShape::Rect,
            bounds: r,
            mask: None,
            outline: vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)],
        }
    }

    pub fn ellipse(r: IRect) -> Option<Self> {
        if r.w < 2 || r.h < 2 {
            return None;
        }
        let cx = r.x as f32 + r.w as f32 * 0.5;
        let cy = r.y as f32 + r.h as f32 * 0.5;
        let (rx, ry) = (r.w as f32 * 0.5, r.h as f32 * 0.5);
        let mut mask = vec![0u8; r.w as usize * r.h as usize];
        for y in 0..r.h {
            for x in 0..r.w {
                let dx = (x as f32 + 0.5 - r.w as f32 * 0.5) / rx;
                let dy = (y as f32 + 0.5 - r.h as f32 * 0.5) / ry;
                if dx * dx + dy * dy <= 1.0 {
                    mask[(y * r.w + x) as usize] = 255;
                }
            }
        }
        // Outline for ants: sampled perimeter.
        let n = ((2.0 * std::f32::consts::PI * rx.max(ry) / 3.0).ceil() as usize).clamp(24, 512);
        let outline = (0..=n)
            .map(|i| {
                let t = i as f32 / n as f32 * std::f32::consts::TAU;
                (cx + rx * t.cos(), cy + ry * t.sin())
            })
            .collect();
        Some(Self {
            shape: SelectionShape::Ellipse,
            bounds: r,
            mask: Some(mask),
            outline,
        })
    }

    /// Build from a closed point loop (lasso drag path, clicked polygon, or
    /// sampled smooth curve). Returns None for degenerate input.
    pub fn polygon(
        shape: SelectionShape,
        points: &[(f32, f32)],
        canvas_w: u32,
        canvas_h: u32,
    ) -> Option<Self> {
        if points.len() < 3 {
            return None;
        }
        let (mut x0, mut y0) = (f32::INFINITY, f32::INFINITY);
        let (mut x1, mut y1) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
        for &(x, y) in points {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
        if !(x1 - x0 >= 2.0 && y1 - y0 >= 2.0) {
            return None;
        }
        let full = IRect::new(
            x0.floor() as i32,
            y0.floor() as i32,
            (x1.ceil() - x0.floor()).max(0.0) as u32,
            (y1.ceil() - y0.floor()).max(0.0) as u32,
        );
        let bounds = full.clamp(canvas_w, canvas_h)?;
        if bounds.is_empty() {
            return None;
        }
        let mut mask = vec![0u8; bounds.w as usize * bounds.h as usize];
        // Even-odd scanline fill over the (clamped) bounds.
        let mut loop_pts = points.to_vec();
        loop_pts.push(points[0]);
        for ry in 0..bounds.h {
            let y = bounds.y as f32 + ry as f32 + 0.5;
            let mut xs = Vec::new();
            for seg in loop_pts.windows(2) {
                let ((ax, ay), (bx, by)) = (seg[0], seg[1]);
                if (ay <= y) != (by <= y) {
                    let t = (y - ay) / (by - ay);
                    xs.push(ax + t * (bx - ax));
                }
            }
            xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            for pair in xs.chunks_exact(2) {
                let xa = (pair[0].ceil() as i32).max(bounds.x);
                let xb = (pair[1].floor() as i32).min(bounds.x + bounds.w as i32 - 1);
                for x in xa..=xb {
                    mask[(ry * bounds.w + (x - bounds.x) as u32) as usize] = 255;
                }
            }
        }
        if mask.iter().all(|&m| m == 0) {
            return None;
        }
        Some(Self {
            shape,
            bounds,
            mask: Some(mask),
            outline: points.to_vec(),
        })
    }

    /// Sample a closed Catmull-Rom curve through `points` (~4px steps) for
    /// the Smooth selection mode.
    pub fn smooth_curve(points: &[(f32, f32)]) -> Vec<(f32, f32)> {
        if points.len() < 3 {
            return points.to_vec();
        }
        let n = points.len();
        let mut out = Vec::new();
        for i in 0..n {
            let p0 = points[(i + n - 1) % n];
            let p1 = points[i];
            let p2 = points[(i + 1) % n];
            let p3 = points[(i + 2) % n];
            let seg_len = ((p2.0 - p1.0).hypot(p2.1 - p1.1) / 4.0).ceil().max(1.0) as usize;
            for j in 0..seg_len {
                let t = j as f32 / seg_len as f32;
                let t2 = t * t;
                let t3 = t2 * t;
                // Catmull-Rom basis.
                let x = 0.5
                    * ((2.0 * p1.0)
                        + (-p0.0 + p2.0) * t
                        + (2.0 * p0.0 - 5.0 * p1.0 + 4.0 * p2.0 - p3.0) * t2
                        + (-p0.0 + 3.0 * p1.0 - 3.0 * p2.0 + p3.0) * t3);
                let y = 0.5
                    * ((2.0 * p1.1)
                        + (-p0.1 + p2.1) * t
                        + (2.0 * p0.1 - 5.0 * p1.1 + 4.0 * p2.1 - p3.1) * t2
                        + (-p0.1 + 3.0 * p1.1 - 3.0 * p2.1 + p3.1) * t3);
                out.push((x, y));
            }
        }
        out
    }

    /// Shift by whole canvas pixels (mask travels unchanged).
    pub fn shifted(&self, dx: i32, dy: i32) -> Self {
        let mut s = self.clone();
        s.bounds.x += dx;
        s.bounds.y += dy;
        for p in &mut s.outline {
            p.0 += dx as f32;
            p.1 += dy as f32;
        }
        s
    }

    /// Clamp to the canvas, cropping the mask. None when fully outside.
    pub fn clamp_to_canvas(&self, w: u32, h: u32) -> Option<Self> {
        let c = self.bounds.clamp(w, h)?;
        if c.is_empty() {
            return None;
        }
        if c == self.bounds {
            return Some(self.clone());
        }
        let mask = self.mask.as_ref().map(|m| {
            let mut out = vec![0u8; c.w as usize * c.h as usize];
            for ry in 0..c.h {
                for rx in 0..c.w {
                    let sx = (c.x - self.bounds.x + rx as i32) as usize;
                    let sy = (c.y - self.bounds.y + ry as i32) as usize;
                    out[(ry * c.w + rx) as usize] = m[sy * self.bounds.w as usize + sx];
                }
            }
            out
        });
        // Outline points outside are harmless (ants clip to canvas).
        Some(Self {
            shape: self.shape,
            bounds: c,
            mask,
            outline: self.outline.clone(),
        })
    }

    pub fn covers(&self, x: i32, y: i32) -> bool {
        if !self.bounds.contains(x, y) {
            return false;
        }
        match &self.mask {
            None => true,
            Some(m) => {
                let i = ((y - self.bounds.y) as u32 * self.bounds.w + (x - self.bounds.x) as u32)
                    as usize;
                m.get(i).copied().unwrap_or(0) > 0
            }
        }
    }

    /// Extract bounds-sized pixels with the mask applied (masked-out areas
    /// become transparent). `layer_pixels` is the full-canvas layer.
    pub fn extract(&self, layer_pixels: &[u8], canvas_w: u32) -> Vec<u8> {
        let mut out = vec![0u8; self.bounds.w as usize * self.bounds.h as usize * 4];
        for ry in 0..self.bounds.h {
            for rx in 0..self.bounds.w {
                let sx = (self.bounds.x + rx as i32) as usize;
                let sy = (self.bounds.y + ry as i32) as usize;
                let si = (sy * canvas_w as usize + sx) * 4;
                let di = (ry as usize * self.bounds.w as usize + rx as usize) * 4;
                let keep = match &self.mask {
                    None => true,
                    Some(m) => m[di / 4] > 0,
                };
                if keep {
                    out[di..di + 4].copy_from_slice(&layer_pixels[si..si + 4]);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_covers() {
        let s = Selection::rect(IRect::new(4, 4, 8, 8));
        assert!(s.covers(4, 4));
        assert!(s.covers(11, 11));
        assert!(!s.covers(12, 12));
        assert!(s.mask.is_none());
    }

    #[test]
    fn ellipse_masks_corners() {
        let s = Selection::ellipse(IRect::new(0, 0, 20, 20)).unwrap();
        assert!(!s.covers(0, 0));
        assert!(s.covers(10, 10));
        assert!(s.covers(10, 1));
        assert!(!s.covers(19, 19));
    }

    #[test]
    fn lasso_triangle_fill() {
        let pts = vec![(0.0, 0.0), (20.0, 0.0), (10.0, 20.0)];
        let s = Selection::polygon(SelectionShape::Lasso, &pts, 64, 64).unwrap();
        assert!(s.covers(10, 5));
        assert!(!s.covers(2, 15));
        assert!(!s.covers(18, 15));
    }

    #[test]
    fn degenerate_rejected() {
        assert!(
            Selection::polygon(SelectionShape::Lasso, &[(0.0, 0.0), (1.0, 1.0)], 64, 64).is_none()
        );
        assert!(Selection::ellipse(IRect::new(0, 0, 1, 1)).is_none());
    }

    #[test]
    fn smooth_curve_closed_and_clamped() {
        let pts = vec![(0.0, 0.0), (30.0, 5.0), (25.0, 30.0), (5.0, 25.0)];
        let curve = Selection::smooth_curve(&pts);
        assert!(curve.len() > pts.len());
        let s = Selection::polygon(SelectionShape::Smooth, &curve, 64, 64).unwrap();
        assert!(s.covers(15, 15));
        // Shift + clamp round trip.
        let moved = s.shifted(100, 100).clamp_to_canvas(64, 64);
        assert!(moved.is_none());
        let moved_in = s.shifted(5, 5).clamp_to_canvas(64, 64).unwrap();
        assert!(moved_in.covers(20, 20));
    }
}
