//! Projective (perspective) warp for the free-distort transform. Homographies
//! are solved in f64; the warp samples the source patch bilinearly and
//! composites it over the destination the same way `composite_transformed` does.

use crate::common::IRect;
use crate::selection::sample_premul;

pub type Mat3 = [[f64; 3]; 3];

/// Maps the unit square's corners (0,0), (1,0), (1,1), (0,1) onto `q` (Heckbert).
fn unit_square_to_quad(q: &[(f64, f64); 4]) -> Option<Mat3> {
    let [(x0, y0), (x1, y1), (x2, y2), (x3, y3)] = *q;
    let dx1 = x1 - x2;
    let dx2 = x3 - x2;
    let dx3 = x0 - x1 + x2 - x3;
    let dy1 = y1 - y2;
    let dy2 = y3 - y2;
    let dy3 = y0 - y1 + y2 - y3;
    if dx3.abs() < 1e-9 && dy3.abs() < 1e-9 {
        return Some([
            [x1 - x0, x2 - x1, x0],
            [y1 - y0, y2 - y1, y0],
            [0.0, 0.0, 1.0],
        ]);
    }
    let den = dx1 * dy2 - dx2 * dy1;
    if den.abs() < 1e-12 {
        return None;
    }
    let g = (dx3 * dy2 - dx2 * dy3) / den;
    let h = (dx1 * dy3 - dx3 * dy1) / den;
    Some([
        [x1 - x0 + g * x1, x3 - x0 + h * x3, x0],
        [y1 - y0 + g * y1, y3 - y0 + h * y3, y0],
        [g, h, 1.0],
    ])
}

/// Homography from the source patch's pixel space (`0..sw`, `0..sh`) onto the
/// quad `corners` (TL, TR, BR, BL in canvas pixels).
pub fn src_to_quad(sw: u32, sh: u32, corners: &[(f32, f32); 4]) -> Option<Mat3> {
    let unit = unit_square_to_quad(&corners.map(|(x, y)| (x as f64, y as f64)))?;
    let (iw, ih) = (1.0 / sw.max(1) as f64, 1.0 / sh.max(1) as f64);
    // Pre-scale so pixel coordinates feed the unit-square map directly.
    Some(mul(&unit, &[[iw, 0.0, 0.0], [0.0, ih, 0.0], [0.0, 0.0, 1.0]]))
}

pub fn mul(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut out = [[0.0f64; 3]; 3];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            *cell = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

pub fn inverse(m: &Mat3) -> Option<Mat3> {
    let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    if !(det.abs() > 1e-30) || !det.is_finite() {
        return None;
    }
    let i = 1.0 / det;
    Some([
        [
            (m[1][1] * m[2][2] - m[1][2] * m[2][1]) * i,
            -(m[0][1] * m[2][2] - m[0][2] * m[2][1]) * i,
            (m[0][1] * m[1][2] - m[0][2] * m[1][1]) * i,
        ],
        [
            -(m[1][0] * m[2][2] - m[1][2] * m[2][0]) * i,
            (m[0][0] * m[2][2] - m[0][2] * m[2][0]) * i,
            -(m[0][0] * m[1][2] - m[0][2] * m[1][0]) * i,
        ],
        [
            (m[1][0] * m[2][1] - m[1][1] * m[2][0]) * i,
            -(m[0][0] * m[2][1] - m[0][1] * m[2][0]) * i,
            (m[0][0] * m[1][1] - m[0][1] * m[1][0]) * i,
        ],
    ])
}

pub fn apply(m: &Mat3, x: f64, y: f64) -> Option<(f64, f64)> {
    let w = m[2][0] * x + m[2][1] * y + m[2][2];
    if w.abs() < 1e-12 {
        return None;
    }
    Some((
        (m[0][0] * x + m[0][1] * y + m[0][2]) / w,
        (m[1][0] * x + m[1][1] * y + m[1][2]) / w,
    ))
}

/// Applies `m` to f32 points. Points that map to infinity are left unchanged.
pub fn map_points(m: &Mat3, pts: &[(f32, f32)]) -> Vec<(f32, f32)> {
    pts.iter()
        .map(|&(x, y)| match apply(m, x as f64, y as f64) {
            Some((u, v)) => (u as f32, v as f32),
            None => (x, y),
        })
        .collect()
}

/// True when the quad is convex and wound consistently, so the warp cannot fold over itself.
pub fn quad_is_valid(q: &[(f32, f32); 4]) -> bool {
    let mut sign = 0.0f32;
    for i in 0..4 {
        let (ax, ay) = q[i];
        let (bx, by) = q[(i + 1) % 4];
        let (cx, cy) = q[(i + 2) % 4];
        let cross = (bx - ax) * (cy - by) - (by - ay) * (cx - bx);
        if cross.abs() < 1e-3 {
            return false;
        }
        if sign == 0.0 {
            sign = cross.signum();
        } else if cross.signum() != sign {
            return false;
        }
    }
    true
}

pub fn quad_contains(q: &[(f32, f32); 4], x: f32, y: f32) -> bool {
    let mut sign = 0.0f32;
    for i in 0..4 {
        let (ax, ay) = q[i];
        let (bx, by) = q[(i + 1) % 4];
        let cross = (bx - ax) * (y - ay) - (by - ay) * (x - ax);
        if cross == 0.0 {
            continue;
        }
        if sign == 0.0 {
            sign = cross.signum();
        } else if cross.signum() != sign {
            return false;
        }
    }
    true
}

/// Warps the `sw`×`sh` RGBA patch `src` through `src_to_canvas` and composites
/// it over `dst`. Returns the touched canvas rect and a coverage mask (255
/// where a destination pixel is inside the quad and `keep` accepts its source
/// pixel). `keep` receives source pixel coordinates.
pub fn warp(
    dst: &mut [u8],
    canvas_w: u32,
    canvas_h: u32,
    src: &[u8],
    sw: i32,
    sh: i32,
    src_to_canvas: &Mat3,
    keep: impl Fn(i32, i32) -> bool,
) -> Option<(IRect, Vec<u8>)> {
    let inv = inverse(src_to_canvas)?;
    let (fw, fh) = (sw as f64, sh as f64);
    let pts = [(0.0, 0.0), (fw, 0.0), (fw, fh), (0.0, fh)]
        .map(|(x, y)| apply(src_to_canvas, x, y));
    let mut mn = (f64::MAX, f64::MAX);
    let mut mx = (f64::MIN, f64::MIN);
    for (x, y) in pts.into_iter().flatten() {
        mn = (mn.0.min(x), mn.1.min(y));
        mx = (mx.0.max(x), mx.1.max(y));
    }
    if !mn.0.is_finite() || !mx.0.is_finite() {
        return None;
    }
    let (x0, y0) = (mn.0.floor(), mn.1.floor());
    let area = IRect::new(
        x0 as i32,
        y0 as i32,
        (mx.0.ceil() - x0).max(1.0) as u32,
        (mx.1.ceil() - y0).max(1.0) as u32,
    )
    .clamp(canvas_w, canvas_h)?;

    let mut cov = vec![0u8; area.w as usize * area.h as usize];
    for y in area.y..area.y + area.h as i32 {
        for x in area.x..area.x + area.w as i32 {
            let Some((lx, ly)) = apply(&inv, x as f64 + 0.5, y as f64 + 0.5) else {
                continue;
            };
            if lx < 0.0 || ly < 0.0 || lx >= fw || ly >= fh {
                continue;
            }
            let (px, py) = (lx.floor() as i32, ly.floor() as i32);
            let p = sample_premul(src, sw, sh, lx as f32, ly as f32);
            let sa = p[3];
            if sa > 0.0 {
                let di = (y as usize * canvas_w as usize + x as usize) * 4;
                let da = dst[di + 3] as f32 / 255.0;
                let oa = sa + da * (1.0 - sa);
                for c in 0..3 {
                    let out_pm = p[c] + dst[di + c] as f32 / 255.0 * da * (1.0 - sa);
                    dst[di + c] = ((out_pm / oa) * 255.0).round().clamp(0.0, 255.0) as u8;
                }
                dst[di + 3] = (oa * 255.0).round().clamp(0.0, 255.0) as u8;
            }
            if keep(px, py) {
                let ci = (y - area.y) as usize * area.w as usize + (x - area.x) as usize;
                cov[ci] = 255;
            }
        }
    }
    Some((area, cov))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect_quad(x: f32, y: f32, w: f32, h: f32) -> [(f32, f32); 4] {
        [(x, y), (x + w, y), (x + w, y + h), (x, y + h)]
    }

    #[test]
    fn identity_quad_maps_pixels_to_themselves() {
        let m = src_to_quad(10, 6, &rect_quad(0.0, 0.0, 10.0, 6.0)).unwrap();
        let (x, y) = apply(&m, 3.5, 2.25).unwrap();
        assert!((x - 3.5).abs() < 1e-6 && (y - 2.25).abs() < 1e-6);
    }

    #[test]
    fn corners_land_on_quad_corners() {
        let q = [(12.0, 4.0), (40.0, 9.0), (36.0, 30.0), (5.0, 25.0)];
        let m = src_to_quad(20, 15, &q).unwrap();
        let got = [(0.0, 0.0), (20.0, 0.0), (20.0, 15.0), (0.0, 15.0)]
            .map(|(x, y)| apply(&m, x, y).unwrap());
        for (g, want) in got.iter().zip(q.iter()) {
            assert!((g.0 - want.0 as f64).abs() < 1e-4);
            assert!((g.1 - want.1 as f64).abs() < 1e-4);
        }
    }

    #[test]
    fn inverse_round_trips_a_projective_map() {
        let q = [(10.0, 10.0), (60.0, 4.0), (70.0, 50.0), (2.0, 40.0)];
        let m = src_to_quad(32, 24, &q).unwrap();
        let inv = inverse(&m).unwrap();
        let (x, y) = apply(&m, 7.0, 11.0).unwrap();
        let (u, v) = apply(&inv, x, y).unwrap();
        assert!((u - 7.0).abs() < 1e-6 && (v - 11.0).abs() < 1e-6);
    }

    #[test]
    fn translated_quad_shifts_origin() {
        let m = src_to_quad(8, 8, &rect_quad(10.0, 5.0, 8.0, 8.0)).unwrap();
        let (x, y) = apply(&m, 0.0, 0.0).unwrap();
        assert!((x - 10.0).abs() < 1e-6 && (y - 5.0).abs() < 1e-6);
    }

    #[test]
    fn quad_containment_and_validity() {
        let q = rect_quad(0.0, 0.0, 10.0, 10.0);
        assert!(quad_contains(&q, 5.0, 5.0));
        assert!(!quad_contains(&q, 12.0, 5.0));
        assert!(quad_is_valid(&q));
        let bowtie = [(0.0, 0.0), (10.0, 10.0), (10.0, 0.0), (0.0, 10.0)];
        assert!(!quad_is_valid(&bowtie));
    }

    #[test]
    fn warp_identity_copies_patch_and_reports_coverage() {
        let (cw, ch) = (8u32, 8u32);
        let mut dst = vec![0u8; (cw * ch * 4) as usize];
        let src: Vec<u8> = [200u8, 10, 20, 255].repeat(16);
        let m = src_to_quad(4, 4, &rect_quad(2.0, 2.0, 4.0, 4.0)).unwrap();
        let (area, cov) = warp(&mut dst, cw, ch, &src, 4, 4, &m, |_, _| true).unwrap();
        assert_eq!((area.x, area.y, area.w, area.h), (2, 2, 4, 4));
        assert!(cov.iter().all(|&c| c == 255));
        let i = (3 * cw as usize + 3) * 4;
        assert_eq!(&dst[i..i + 4], &[200, 10, 20, 255]);
        assert_eq!(dst[3], 0);
    }

    #[test]
    fn warp_coverage_respects_keep_filter() {
        let (cw, ch) = (8u32, 8u32);
        let mut dst = vec![0u8; (cw * ch * 4) as usize];
        let src: Vec<u8> = [9u8, 9, 9, 255].repeat(16);
        let m = src_to_quad(4, 4, &rect_quad(0.0, 0.0, 4.0, 4.0)).unwrap();
        let (_, cov) = warp(&mut dst, cw, ch, &src, 4, 4, &m, |_, _| false).unwrap();
        assert!(cov.iter().all(|&c| c == 0));
    }
}
