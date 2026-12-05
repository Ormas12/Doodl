//! Magic wand selection over straight-alpha sRGB RGBA8 buffers.

/// Result of a magic wand selection.
#[derive(Debug, Clone)]
pub struct WandSelection {
    /// x0, y0, x1_exclusive, y1_exclusive: tight bounding box of the selected pixels.
    pub bounds: (usize, usize, usize, usize),
    /// Length (x1-x0)*(y1-y0). 255 = selected, 0 = not selected.
    pub mask: Vec<u8>,
    /// Closed boundary rings in canvas pixel-corner coordinates, outer and hole rings alike.
    pub loops: Vec<Vec<(f32, f32)>>,
}

type Pt = (isize, isize);

/// Edge directions: 0 = +x, 1 = +y, 2 = -x, 3 = -y.
const DIRS: [Pt; 4] = [(1, 0), (0, 1), (-1, 0), (0, -1)];

/// Selects pixels similar to the seed pixel.
///
/// Colour distance is the max absolute channel difference over RGBA. With `contiguous`,
/// a 4-connected flood fill from the seed is used; otherwise every matching pixel is selected.
/// Returns `None` for an out-of-bounds seed, zero-sized canvas, or a short buffer.
pub fn select(
    px: &[u8],
    w: usize,
    h: usize,
    seed_x: usize,
    seed_y: usize,
    tolerance: u8,
    contiguous: bool,
) -> Option<WandSelection> {
    if w == 0 || h == 0 || seed_x >= w || seed_y >= h {
        return None;
    }
    let n = w.checked_mul(h)?;
    if px.len() < n.checked_mul(4)? {
        return None;
    }

    let seed = seed_y * w + seed_x;
    let b = seed * 4;
    let target = [px[b], px[b + 1], px[b + 2], px[b + 3]];
    let mut sel = vec![0u8; n];

    if contiguous {
        flood(px, w, h, seed_x, seed_y, &target, tolerance, &mut sel);
    } else {
        for i in 0..n {
            if matches(px, i, &target, tolerance) {
                sel[i] = 1;
            }
        }
    }

    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0usize, 0usize);
    for y in 0..h {
        let row = &sel[y * w..(y + 1) * w];
        if let Some(first) = row.iter().position(|&v| v != 0) {
            let last = row.iter().rposition(|&v| v != 0).unwrap_or(first);
            x0 = x0.min(first);
            x1 = x1.max(last + 1);
            y0 = y0.min(y);
            y1 = y + 1;
        }
    }
    if y1 == 0 {
        return None;
    }

    let bw = x1 - x0;
    let bh = y1 - y0;
    let mut mask = vec![0u8; bw * bh];
    for y in y0..y1 {
        let src = &sel[y * w + x0..y * w + x1];
        let dst = &mut mask[(y - y0) * bw..(y - y0 + 1) * bw];
        for (d, &s) in dst.iter_mut().zip(src) {
            *d = if s != 0 { 255 } else { 0 };
        }
    }

    let loops = trace_loops(&sel, w, h);

    Some(WandSelection {
        bounds: (x0, y0, x1, y1),
        mask,
        loops,
    })
}

fn matches(px: &[u8], idx: usize, target: &[u8; 4], tol: u8) -> bool {
    let b = idx * 4;
    (0..4).all(|k| (px[b + k] as i16 - target[k] as i16).unsigned_abs() <= tol as u16)
}

/// Scanline 4-connected flood fill. Each popped seed expands to its full horizontal run of
/// matching pixels, and the runs found in the rows above and below are pushed as new seeds.
#[allow(clippy::too_many_arguments)]
fn flood(
    px: &[u8],
    w: usize,
    h: usize,
    seed_x: usize,
    seed_y: usize,
    target: &[u8; 4],
    tol: u8,
    sel: &mut [u8],
) {
    let mut stack = vec![(seed_x, seed_y)];
    while let Some((x, y)) = stack.pop() {
        let row = y * w;
        if sel[row + x] != 0 {
            continue;
        }
        let mut l = x;
        while l > 0 && sel[row + l - 1] == 0 && matches(px, row + l - 1, target, tol) {
            l -= 1;
        }
        let mut r = x;
        while r + 1 < w && sel[row + r + 1] == 0 && matches(px, row + r + 1, target, tol) {
            r += 1;
        }
        sel[row + l..=row + r].fill(1);
        for ny in [y.wrapping_sub(1), y + 1] {
            if ny >= h {
                continue;
            }
            let nrow = ny * w;
            let mut in_run = false;
            for xi in l..=r {
                let i = nrow + xi;
                let hit = sel[i] == 0 && matches(px, i, target, tol);
                if hit && !in_run {
                    stack.push((xi, ny));
                }
                in_run = hit;
            }
        }
    }
}

fn dir_index(e: Pt) -> usize {
    DIRS.iter().position(|&d| d == e).unwrap_or(0)
}

fn vertex_index(v: Pt, vw: usize) -> usize {
    v.1 as usize * vw + v.0 as usize
}

fn is_sel(sel: &[u8], w: usize, h: usize, p: Pt) -> bool {
    p.0 >= 0 && p.1 >= 0 && (p.0 as usize) < w && (p.1 as usize) < h && sel[p.1 as usize * w + p.0 as usize] != 0
}

/// True if the directed unit edge `v -> v+e` separates a selected pixel on its left-normal side
/// `n = (-e.y, e.x)` from an unselected pixel (or the canvas border) on the other side.
fn is_out(sel: &[u8], w: usize, h: usize, v: Pt, e: Pt) -> bool {
    if v.0 < 0 || v.1 < 0 || v.0 as usize > w || v.1 as usize > h {
        return false;
    }
    let (nx, ny) = (-e.1, e.0);
    let inside = ((2 * v.0 + e.0 + nx).div_euclid(2), (2 * v.1 + e.1 + ny).div_euclid(2));
    let outside = ((2 * v.0 + e.0 - nx).div_euclid(2), (2 * v.1 + e.1 - ny).div_euclid(2));
    is_sel(sel, w, h, inside) && !is_sel(sel, w, h, outside)
}

fn trace_loops(sel: &[u8], w: usize, h: usize) -> Vec<Vec<(f32, f32)>> {
    let vw = w + 1;
    let mut used = vec![0u8; vw * (h + 1)];
    let mut loops = Vec::new();
    for y in 0..h {
        for x in 0..w {
            if sel[y * w + x] == 0 {
                continue;
            }
            let open_up = y == 0 || sel[(y - 1) * w + x] == 0;
            let open_down = y + 1 == h || sel[(y + 1) * w + x] == 0;
            let open_left = x == 0 || sel[y * w + x - 1] == 0;
            let open_right = x + 1 == w || sel[y * w + x + 1] == 0;
            let (xi, yi) = (x as isize, y as isize);
            let edges = [
                (open_up, (xi, yi), (1, 0)),
                (open_right, (xi + 1, yi), (0, 1)),
                (open_down, (xi + 1, yi + 1), (-1, 0)),
                (open_left, (xi, yi + 1), (0, -1)),
            ];
            for (open, v, e) in edges {
                if !open || used[vertex_index(v, vw)] & (1 << dir_index(e)) != 0 {
                    continue;
                }
                if let Some(ring) = walk(sel, w, h, &mut used, v, e) {
                    loops.push(ring);
                }
            }
        }
    }
    loops
}

/// Follows boundary edges from `start` along `e0` until the ring closes, then drops collinear
/// vertices. At a diagonal pinch the walk turns toward the selected side, so diagonally touching
/// selected pixels yield separate rings (selection is 4-connected).
fn walk(sel: &[u8], w: usize, h: usize, used: &mut [u8], start: Pt, e0: Pt) -> Option<Vec<(f32, f32)>> {
    let vw = w + 1;
    let max_steps = used.len() * 4 + 1;
    let mut pts: Vec<Pt> = Vec::new();
    let (mut v, mut d) = (start, e0);
    let mut closed = false;

    for _ in 0..max_steps {
        used[vertex_index(v, vw)] |= 1 << dir_index(d);
        pts.push(v);
        let nv = (v.0 + d.0, v.1 + d.1);
        if nv == start {
            closed = true;
            break;
        }
        let n = (-d.1, d.0);
        let next = [n, d, (-n.0, -n.1)]
            .into_iter()
            .find(|&c| is_out(sel, w, h, nv, c));
        match next {
            Some(c) => {
                v = nv;
                d = c;
            }
            None => break,
        }
    }

    if !closed {
        return None;
    }
    let m = pts.len();
    let step = |i: usize| -> Pt {
        let a = pts[i];
        let b = pts[(i + 1) % m];
        (b.0 - a.0, b.1 - a.1)
    };
    let mut ring = Vec::new();
    for i in 0..m {
        if step((i + m - 1) % m) != step(i) {
            ring.push((pts[i].0 as f32, pts[i].1 as f32));
        }
    }
    if ring.len() < 4 {
        None
    } else {
        Some(ring)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: usize, h: usize, c: [u8; 4]) -> Vec<u8> {
        c.iter().copied().cycle().take(w * h * 4).collect()
    }

    fn put(px: &mut [u8], w: usize, x: usize, y: usize, c: [u8; 4]) {
        let b = (y * w + x) * 4;
        px[b..b + 4].copy_from_slice(&c);
    }

    const A: [u8; 4] = [10, 20, 30, 255];
    const B: [u8; 4] = [200, 100, 50, 255];

    fn count_selected(s: &WandSelection) -> usize {
        s.mask.iter().filter(|&&v| v == 255).count()
    }

    #[test]
    fn seed_out_of_bounds_is_none() {
        let px = solid(3, 3, A);
        assert!(select(&px, 3, 3, 3, 0, 0, true).is_none());
        assert!(select(&px, 3, 3, 0, 3, 0, false).is_none());
    }

    #[test]
    fn zero_size_is_none() {
        assert!(select(&[], 0, 5, 0, 0, 0, true).is_none());
        assert!(select(&[], 5, 0, 0, 0, 0, true).is_none());
    }

    #[test]
    fn uniform_tolerance_zero_selects_everything() {
        let (w, h) = (4, 3);
        let px = solid(w, h, A);
        let s = select(&px, w, h, 1, 1, 0, true).unwrap();
        assert_eq!(s.bounds, (0, 0, 4, 3));
        assert_eq!(s.mask.len(), 12);
        assert!(s.mask.iter().all(|&v| v == 255));
        assert_eq!(s.loops.len(), 1);
        assert_eq!(s.loops[0].len(), 4);
    }

    #[test]
    fn single_different_pixel_makes_hole() {
        let (w, h) = (5, 5);
        let mut px = solid(w, h, A);
        put(&mut px, w, 2, 2, B);
        let s = select(&px, w, h, 0, 0, 0, true).unwrap();
        assert_eq!(count_selected(&s), 24);
        assert_eq!(s.bounds, (0, 0, 5, 5));
        assert_eq!(s.mask[2 * 5 + 2], 0);
        assert_eq!(s.loops.len(), 2);
    }

    #[test]
    fn tolerance_255_selects_all() {
        let (w, h) = (3, 3);
        let mut px = solid(w, h, A);
        for i in 0..w * h {
            px[i * 4] = (i * 29) as u8;
            px[i * 4 + 3] = (i * 13) as u8;
        }
        let s = select(&px, w, h, 0, 0, 255, true).unwrap();
        assert_eq!(s.bounds, (0, 0, 3, 3));
        assert!(s.mask.iter().all(|&v| v == 255));
    }

    #[test]
    fn contiguous_differs_from_global() {
        let w = 5;
        let mut px = solid(w, 1, A);
        put(&mut px, w, 2, 0, B);
        put(&mut px, w, 3, 0, B);
        let c = select(&px, w, 1, 0, 0, 0, true).unwrap();
        let g = select(&px, w, 1, 0, 0, 0, false).unwrap();
        assert_eq!(count_selected(&c), 2);
        assert_eq!(count_selected(&g), 3);

        let mut px2 = solid(w, 1, A);
        put(&mut px2, w, 2, 0, B);
        let c2 = select(&px2, w, 1, 0, 0, 0, true).unwrap();
        let g2 = select(&px2, w, 1, 0, 0, 0, false).unwrap();
        assert_eq!(count_selected(&c2), 2);
        assert_eq!(count_selected(&g2), 4);
        assert_eq!(g2.bounds, (0, 0, 5, 1));
    }

    #[test]
    fn two_by_two_square_loop() {
        let (w, h) = (5, 5);
        let mut px = solid(w, h, B);
        for y in 1..3 {
            for x in 1..3 {
                put(&mut px, w, x, y, A);
            }
        }
        let s = select(&px, w, h, 1, 1, 0, true).unwrap();
        assert_eq!(s.bounds, (1, 1, 3, 3));
        assert_eq!(s.mask, vec![255; 4]);
        assert_eq!(s.loops.len(), 1);
        let ring = &s.loops[0];
        assert_eq!(ring.len(), 4);
        for corner in [(1.0, 1.0), (3.0, 1.0), (3.0, 3.0), (1.0, 3.0)] {
            assert!(ring.contains(&corner), "missing corner {:?}", corner);
        }
    }

    #[test]
    fn diagonal_pinch_gives_two_rings() {
        let w = 2;
        let mut px = solid(w, 2, B);
        put(&mut px, w, 0, 0, A);
        put(&mut px, w, 1, 1, A);
        let s = select(&px, w, 2, 0, 0, 0, false).unwrap();
        assert_eq!(s.loops.len(), 2);
        assert!(s.loops.iter().all(|r| r.len() == 4));
    }

    #[test]
    fn zero_width_returns_none_for_any_seed() {
        assert!(select(&[0u8; 4], 0, 1, 0, 0, 255, false).is_none());
    }
}
