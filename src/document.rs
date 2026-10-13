//! Document model: canvas dimensions, layers, blend modes, compositing.
//!
//! Invariants:
//! - `width`, `height` always pass [`crate::common::validate_dimensions`].
//! - Every layer's `pixels.len() == width * height * 4` (straight-alpha sRGB RGBA8).
//! - There is always at least one layer.
//! - `active` is always a valid index into `layers`.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::common::{validate_dimensions, ForgeError, ForgeResult, IRect};

/// Professional blend modes implemented correctly in sRGB straight-alpha space.
///
/// NOTE: we deliberately do blending in sRGB display space for v0.1. Linear-light
/// compositing is deferred (see ARCHITECTURE.md). We do NOT claim full color
/// management.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum BlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    Difference,
    Add,
    Subtract,
}

impl BlendMode {
    pub fn all() -> &'static [BlendMode] {
        &[
            BlendMode::Normal,
            BlendMode::Multiply,
            BlendMode::Screen,
            BlendMode::Overlay,
            BlendMode::Darken,
            BlendMode::Lighten,
            BlendMode::Difference,
            BlendMode::Add,
            BlendMode::Subtract,
        ]
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Multiply => "Multiply",
            Self::Screen => "Screen",
            Self::Overlay => "Overlay",
            Self::Darken => "Darken",
            Self::Lighten => "Lighten",
            Self::Difference => "Difference",
            Self::Add => "Add",
            Self::Subtract => "Subtract",
        }
    }

    /// Blend two non-premultiplied sRGB colors (backdrop `dst`, source `src`
    /// already weighted by effective source alpha) channel-wise.
    fn blend_channel(&self, src: f32, dst: f32) -> f32 {
        match self {
            Self::Normal => src,
            Self::Multiply => src * dst,
            Self::Screen => 1.0 - (1.0 - src) * (1.0 - dst),
            Self::Overlay => {
                if dst < 0.5 {
                    2.0 * src * dst
                } else {
                    1.0 - 2.0 * (1.0 - src) * (1.0 - dst)
                }
            }
            Self::Darken => src.min(dst),
            Self::Lighten => src.max(dst),
            Self::Difference => (src - dst).abs(),
            Self::Add => (src + dst).min(1.0),
            Self::Subtract => (dst - src).max(0.0),
        }
    }
}

impl std::str::FromStr for BlendMode {
    type Err = ForgeError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "normal" => Ok(Self::Normal),
            "multiply" => Ok(Self::Multiply),
            "screen" => Ok(Self::Screen),
            "overlay" => Ok(Self::Overlay),
            "darken" => Ok(Self::Darken),
            "lighten" => Ok(Self::Lighten),
            "difference" => Ok(Self::Difference),
            "add" => Ok(Self::Add),
            "subtract" => Ok(Self::Subtract),
            _ => Err(ForgeError::Unsupported(format!("blend mode '{s}'"))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Layer {
    pub id: Uuid,
    pub name: String,
    pub visible: bool,
    /// 0.0..=1.0
    pub opacity: f32,
    pub blend: BlendMode,
    /// Straight-alpha sRGB, row-major, len == w*h*4. Dimensions live on Document.
    pub pixels: Vec<u8>,
    /// Bumps on every pixel mutation; feeds the compositor below-cache key.
    #[serde(default)]
    pub gen: u64,
}

impl Layer {
    pub fn new_filled(w: u32, h: u32, name: impl Into<String>, fill: [u8; 4]) -> ForgeResult<Self> {
        let (w, h) = validate_dimensions(w as i64, h as i64)?;
        let n = w as usize * h as usize;
        let mut pixels = Vec::with_capacity(n * 4);
        for _ in 0..n {
            pixels.extend_from_slice(&fill);
        }
        Ok(Self {
            id: Uuid::new_v4(),
            name: name.into(),
            visible: true,
            opacity: 1.0,
            blend: BlendMode::Normal,
            pixels,
            gen: 0,
        })
    }

    pub fn transparent(w: u32, h: u32, name: impl Into<String>) -> ForgeResult<Self> {
        Self::new_filled(w, h, name, [0, 0, 0, 0])
    }

    pub fn meta(&self) -> LayerMeta {
        LayerMeta {
            id: self.id,
            name: self.name.clone(),
            visible: self.visible,
            opacity: self.opacity,
            blend: self.blend,
        }
    }

    pub fn apply_meta(&mut self, m: &LayerMeta) {
        debug_assert_eq!(self.id, m.id);
        self.name = m.name.clone();
        self.visible = m.visible;
        self.opacity = m.opacity.clamp(0.0, 1.0);
        self.blend = m.blend;
    }

    #[inline]
    pub fn pixel(&self, w: u32, x: u32, y: u32) -> [u8; 4] {
        let i = (y as usize * w as usize + x as usize) * 4;
        [
            self.pixels[i],
            self.pixels[i + 1],
            self.pixels[i + 2],
            self.pixels[i + 3],
        ]
    }

    pub fn thumbnail(&self, w: u32, h: u32, max_w: u32) -> Vec<u8> {
        // Nearest-neighbor downscale to max_w wide, RGBA.
        if w == 0 || h == 0 {
            return vec![];
        }
        let scale = (w as f32 / max_w as f32).max(1.0);
        let tw = ((w as f32 / scale).ceil() as u32).max(1);
        let th = ((h as f32 / scale).ceil() as u32).max(1);
        let mut out = vec![0u8; tw as usize * th as usize * 4];
        for ty in 0..th {
            for tx in 0..tw {
                let sx = ((tx as f32 * scale) as u32).min(w - 1);
                let sy = ((ty as f32 * scale) as u32).min(h - 1);
                let s = self.pixel(w, sx, sy);
                let d = (ty as usize * tw as usize + tx as usize) * 4;
                out[d..d + 4].copy_from_slice(&s);
            }
        }
        out
    }
}

/// Serializable layer metadata (for history without pixel copies).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerMeta {
    pub id: Uuid,
    pub name: String,
    pub visible: bool,
    pub opacity: f32,
    pub blend: BlendMode,
}

#[derive(Debug, Clone)]
pub struct Document {
    pub width: u32,
    pub height: u32,
    pub layers: Vec<Layer>,
    pub active: usize,
    /// Background fill shown under transparent regions on export to
    /// opaque formats. None = checkerboard in UI, white on JPEG export.
    pub background: Option<[u8; 3]>,
    pub dirty: bool,
    /// Bumps on structural changes (add/remove/reorder/merge/flatten).
    /// Feeds the compositor below-cache key with per-layer `gen` counters.
    pub struct_rev: u64,
}

impl Document {
    pub fn new(width: u32, height: u32) -> ForgeResult<Self> {
        let (width, height) = validate_dimensions(width as i64, height as i64)?;
        let layer = Layer::transparent(width, height, "Layer 1")?;
        Ok(Self {
            width,
            height,
            layers: vec![layer],
            active: 0,
            background: None,
            dirty: false,
            struct_rev: 0,
        })
    }

    pub fn new_with_background(width: u32, height: u32, bg: [u8; 3]) -> ForgeResult<Self> {
        let mut doc = Self::new(width, height)?;
        doc.layers[0].pixels = {
            let n = width as usize * height as usize;
            let mut v = Vec::with_capacity(n * 4);
            for _ in 0..n {
                v.extend_from_slice(&[bg[0], bg[1], bg[2], 255]);
            }
            v
        };
        doc.layers[0].name = "Background".to_string();
        Ok(doc)
    }

    pub fn check_invariants(&self) -> ForgeResult<()> {
        let _ = validate_dimensions(self.width as i64, self.height as i64)?;
        if self.layers.is_empty() {
            return Err(ForgeError::Corrupt("document has no layers".into()));
        }
        if self.active >= self.layers.len() {
            return Err(ForgeError::Corrupt(
                "active layer index out of range".into(),
            ));
        }
        let expect = self.width as usize * self.height as usize * 4;
        for l in &self.layers {
            if l.pixels.len() != expect {
                return Err(ForgeError::Corrupt(format!(
                    "layer '{}' has {} pixels, expected {}",
                    l.name,
                    l.pixels.len(),
                    expect
                )));
            }
            if !(0.0..=1.0).contains(&l.opacity) {
                return Err(ForgeError::Corrupt(format!(
                    "layer '{}' has invalid opacity {}",
                    l.name, l.opacity
                )));
            }
        }
        Ok(())
    }

    pub fn active_layer(&self) -> &Layer {
        &self.layers[self.active]
    }

    pub fn active_layer_mut(&mut self) -> &mut Layer {
        let i = self.active;
        &mut self.layers[i]
    }

    pub fn find_layer(&self, id: Uuid) -> Option<usize> {
        self.layers.iter().position(|l| l.id == id)
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Record a pixel mutation of one layer (bumps its generation so the
    /// compositor cache invalidates) and mark dirty.
    pub fn touch_layer(&mut self, idx: usize) {
        if let Some(l) = self.layers.get_mut(idx) {
            l.gen = l.gen.wrapping_add(1);
        }
        self.mark_dirty();
    }

    /// Record pixel mutations of all layers.
    pub fn touch_all(&mut self) {
        for l in &mut self.layers {
            l.gen = l.gen.wrapping_add(1);
        }
        self.mark_dirty();
    }

    /// Record a structural change (layer add/remove/reorder/merge/flatten).
    pub fn bump_structure(&mut self) {
        self.struct_rev = self.struct_rev.wrapping_add(1);
        self.mark_dirty();
    }

    pub fn mark_saved(&mut self) {
        self.dirty = false;
    }

    // ---- layer ops (each marks dirty) ----

    pub fn add_layer(&mut self, name: Option<String>) -> Uuid {
        let n = self.layers.len() + 1;
        let name = name.unwrap_or_else(|| format!("Layer {n}"));
        let layer = Layer::transparent(self.width, self.height, name).expect("dims already valid");
        let id = layer.id;
        // Insert above active.
        let at = (self.active + 1).min(self.layers.len());
        self.layers.insert(at, layer);
        self.active = at;
        self.bump_structure();
        id
    }

    pub fn remove_layer(&mut self, index: usize) -> ForgeResult<Layer> {
        if self.layers.len() <= 1 {
            return Err(ForgeError::History(
                "Cannot delete the last layer".to_string(),
            ));
        }
        if index >= self.layers.len() {
            return Err(ForgeError::History("Layer index out of range".to_string()));
        }
        let removed = self.layers.remove(index);
        if self.active >= self.layers.len() {
            self.active = self.layers.len() - 1;
        } else if index < self.active {
            self.active -= 1;
        } else if index == self.active {
            self.active = self.active.min(self.layers.len() - 1);
        }
        self.bump_structure();
        Ok(removed)
    }

    pub fn duplicate_layer(&mut self, index: usize) -> ForgeResult<Uuid> {
        if index >= self.layers.len() {
            return Err(ForgeError::History("Layer index out of range".to_string()));
        }
        let mut copy = self.layers[index].clone();
        copy.id = Uuid::new_v4();
        copy.name = format!("{} copy", self.layers[index].name);
        let id = copy.id;
        self.layers.insert(index + 1, copy);
        self.active = index + 1;
        self.bump_structure();
        Ok(id)
    }

    pub fn move_layer(&mut self, from: usize, to: usize) -> ForgeResult<()> {
        if from >= self.layers.len() || to >= self.layers.len() {
            return Err(ForgeError::History("Layer index out of range".to_string()));
        }
        if from == to {
            return Ok(());
        }
        let active_id = self.layers[self.active].id;
        let layer = self.layers.remove(from);
        self.layers.insert(to, layer);
        self.active = self.find_layer(active_id).unwrap_or(0);
        self.bump_structure();
        Ok(())
    }

    pub fn merge_down(&mut self, index: usize) -> ForgeResult<()> {
        // Merge layers[index] down onto layers[index-1]. Layers are stored
        // bottom(0) -> top(n-1).
        if index == 0 || index >= self.layers.len() {
            return Err(ForgeError::History(
                "Nothing below to merge with".to_string(),
            ));
        }
        let top = self.layers[index].clone();
        let below = &mut self.layers[index - 1];
        if !top.visible {
            // Merging an invisible layer is a no-op visually but we still
            // remove it to match user expectation.
            self.layers.remove(index);
            self.active = (index - 1).min(self.layers.len() - 1);
            self.bump_structure();
            return Ok(());
        }
        let w = self.width as usize;
        let h = self.height as usize;
        let eff = top.opacity.clamp(0.0, 1.0);
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                let sa = (top.pixels[i + 3] as f32 / 255.0) * eff;
                if sa <= 0.0 {
                    continue;
                }
                let sr = top.pixels[i] as f32 / 255.0;
                let sg = top.pixels[i + 1] as f32 / 255.0;
                let sb = top.pixels[i + 2] as f32 / 255.0;
                let dr = below.pixels[i] as f32 / 255.0;
                let dg = below.pixels[i + 1] as f32 / 255.0;
                let db = below.pixels[i + 2] as f32 / 255.0;
                let da = below.pixels[i + 3] as f32 / 255.0;
                let (br, bg, bb) = (
                    top.blend.blend_channel(sr, dr),
                    top.blend.blend_channel(sg, dg),
                    top.blend.blend_channel(sb, db),
                );
                let out_a = sa + da * (1.0 - sa);
                let (or, og, ob) = if out_a > 1e-6 {
                    (
                        (br * sa + dr * da * (1.0 - sa)) / out_a,
                        (bg * sa + dg * da * (1.0 - sa)) / out_a,
                        (bb * sa + db * da * (1.0 - sa)) / out_a,
                    )
                } else {
                    (0.0, 0.0, 0.0)
                };
                below.pixels[i] = (or.clamp(0.0, 1.0) * 255.0).round() as u8;
                below.pixels[i + 1] = (og.clamp(0.0, 1.0) * 255.0).round() as u8;
                below.pixels[i + 2] = (ob.clamp(0.0, 1.0) * 255.0).round() as u8;
                below.pixels[i + 3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
        self.layers.remove(index);
        self.active = (index - 1).min(self.layers.len() - 1);
        self.bump_structure();
        Ok(())
    }

    pub fn flatten(&mut self) {
        let comp = self.composite();
        let mut base =
            Layer::transparent(self.width, self.height, "Flattened").expect("dims valid");
        base.pixels = comp;
        base.opacity = 1.0;
        base.blend = BlendMode::Normal;
        base.visible = true;
        self.layers = vec![base];
        self.active = 0;
        self.bump_structure();
    }

    pub fn clear_active_layer(&mut self) {
        let idx = self.active;
        self.layers[idx].pixels.fill(0);
        self.touch_layer(idx);
    }

    pub fn fill_active_layer(&mut self, color: [u8; 4]) {
        let idx = self.active;
        {
            let layer = &mut self.layers[idx];
            let n = layer.pixels.len() / 4;
            for i in 0..n {
                layer.pixels[i * 4..i * 4 + 4].copy_from_slice(&color);
            }
        }
        self.touch_layer(idx);
    }

    pub fn flip_horizontal(&mut self) {
        let w = self.width as usize;
        let h = self.height as usize;
        for layer in &mut self.layers {
            for y in 0..h {
                for x in 0..w / 2 {
                    let a = (y * w + x) * 4;
                    let b = (y * w + (w - 1 - x)) * 4;
                    for k in 0..4 {
                        layer.pixels.swap(a + k, b + k);
                    }
                }
            }
        }
        self.touch_all();
    }

    pub fn flip_vertical(&mut self) {
        let w = self.width as usize;
        let h = self.height as usize;
        let row = w * 4;
        for layer in &mut self.layers {
            for y in 0..h / 2 {
                let a = y * row;
                let b = (h - 1 - y) * row;
                for k in 0..row {
                    layer.pixels.swap(a + k, b + k);
                }
            }
        }
        self.touch_all();
    }

    /// Crop the document to `rect` (clamped). All layers are rebuilt at the
    /// new size; active index is preserved when possible.
    pub fn crop(&mut self, rect: &IRect) -> ForgeResult<()> {
        let c = rect
            .clamp(self.width, self.height)
            .ok_or_else(|| ForgeError::History("Crop rect is outside the canvas".into()))?;
        if c.is_empty() {
            return Err(ForgeError::History("Crop rect is empty".into()));
        }
        let old_w = self.width as usize;
        for layer in &mut self.layers {
            let mut np = vec![0u8; c.w as usize * c.h as usize * 4];
            for ry in 0..c.h {
                for rx in 0..c.w {
                    let s = (((c.y + ry as i32) as usize) * old_w + (c.x + rx as i32) as usize) * 4;
                    let d = (ry as usize * c.w as usize + rx as usize) * 4;
                    np[d..d + 4].copy_from_slice(&layer.pixels[s..s + 4]);
                }
            }
            layer.pixels = np;
        }
        self.width = c.w;
        self.height = c.h;
        self.active = self.active.min(self.layers.len().saturating_sub(1));
        self.bump_structure();
        Ok(())
    }

    /// Full-document composite, bottom -> top, straight-alpha sRGB.
    pub fn composite(&self) -> Vec<u8> {
        let w = self.width as usize;
        let h = self.height as usize;
        let mut out = vec![0u8; w * h * 4];
        let mut acc_r = vec![0f32; w * h];
        let mut acc_g = vec![0f32; w * h];
        let mut acc_b = vec![0f32; w * h];
        let mut acc_a = vec![0f32; w * h];
        for layer in &self.layers {
            if !layer.visible {
                continue;
            }
            let eff = layer.opacity.clamp(0.0, 1.0);
            if eff <= 0.0 {
                continue;
            }
            for y in 0..h {
                for x in 0..w {
                    let px = y * w + x;
                    let i = px * 4;
                    let sa = (layer.pixels[i + 3] as f32 / 255.0) * eff;
                    if sa <= 0.0 {
                        continue;
                    }
                    let sr = layer.pixels[i] as f32 / 255.0;
                    let sg = layer.pixels[i + 1] as f32 / 255.0;
                    let sb = layer.pixels[i + 2] as f32 / 255.0;
                    let (br, bg, bb) = (
                        layer.blend.blend_channel(sr, acc_r[px]),
                        layer.blend.blend_channel(sg, acc_g[px]),
                        layer.blend.blend_channel(sb, acc_b[px]),
                    );
                    let da = acc_a[px];
                    let out_a = sa + da * (1.0 - sa);
                    if out_a > 1e-6 {
                        acc_r[px] = (br * sa + acc_r[px] * da * (1.0 - sa)) / out_a;
                        acc_g[px] = (bg * sa + acc_g[px] * da * (1.0 - sa)) / out_a;
                        acc_b[px] = (bb * sa + acc_b[px] * da * (1.0 - sa)) / out_a;
                    }
                    acc_a[px] = out_a;
                }
            }
        }
        for px in 0..w * h {
            let i = px * 4;
            out[i] = (acc_r[px].clamp(0.0, 1.0) * 255.0).round() as u8;
            out[i + 1] = (acc_g[px].clamp(0.0, 1.0) * 255.0).round() as u8;
            out[i + 2] = (acc_b[px].clamp(0.0, 1.0) * 255.0).round() as u8;
            out[i + 3] = (acc_a[px].clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        out
    }

    /// Sample the composited image at canvas pixel coords.
    pub fn sample_composite(&self, x: i32, y: i32) -> Option<[u8; 4]> {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return None;
        }
        // Composite on demand for a single pixel by walking layers.
        let (mut r, mut g, mut b, mut a) = (0f32, 0f32, 0f32, 0f32);
        for layer in &self.layers {
            if !layer.visible {
                continue;
            }
            let eff = layer.opacity.clamp(0.0, 1.0);
            let i = (y as usize * self.width as usize + x as usize) * 4;
            let sa = (layer.pixels[i + 3] as f32 / 255.0) * eff;
            if sa <= 0.0 {
                continue;
            }
            let sr = layer.pixels[i] as f32 / 255.0;
            let sg = layer.pixels[i + 1] as f32 / 255.0;
            let sb = layer.pixels[i + 2] as f32 / 255.0;
            let (br, bg, bb) = (
                layer.blend.blend_channel(sr, r),
                layer.blend.blend_channel(sg, g),
                layer.blend.blend_channel(sb, b),
            );
            let out_a = sa + a * (1.0 - sa);
            if out_a > 1e-6 {
                r = (br * sa + r * a * (1.0 - sa)) / out_a;
                g = (bg * sa + g * a * (1.0 - sa)) / out_a;
                b = (bb * sa + b * a * (1.0 - sa)) / out_a;
            }
            a = out_a;
        }
        Some([
            (r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (b.clamp(0.0, 1.0) * 255.0).round() as u8,
            (a.clamp(0.0, 1.0) * 255.0).round() as u8,
        ])
    }

    /// Extract a rect of a layer's pixels (row-major RGBA).
    pub fn get_rect(&self, layer_idx: usize, rect: &IRect) -> ForgeResult<(IRect, Vec<u8>)> {
        let clamped = rect
            .clamp(self.width, self.height)
            .ok_or_else(|| ForgeError::History("stroke rect outside canvas".into()))?;
        let mut out = vec![0u8; clamped.w as usize * clamped.h as usize * 4];
        let layer = &self.layers[layer_idx];
        for ry in 0..clamped.h {
            let sy = (clamped.y + ry as i32) as u32 as usize;
            for rx in 0..clamped.w {
                let sx = (clamped.x + rx as i32) as u32 as usize;
                let s = (sy * self.width as usize + sx) * 4;
                let d = (ry as usize * clamped.w as usize + rx as usize) * 4;
                out[d..d + 4].copy_from_slice(&layer.pixels[s..s + 4]);
            }
        }
        Ok((clamped, out))
    }

    /// Write a rect of pixels into a layer.
    pub fn put_rect(&mut self, layer_idx: usize, rect: &IRect, data: &[u8]) -> ForgeResult<()> {
        let clamped = rect
            .clamp(self.width, self.height)
            .ok_or_else(|| ForgeError::History("rect outside canvas".into()))?;
        let expect = clamped.w as usize * clamped.h as usize * 4;
        if data.len() != expect {
            return Err(ForgeError::History(format!(
                "rect data size mismatch: got {}, expected {}",
                data.len(),
                expect
            )));
        }
        // If caller passed an unclamped rect whose clamp differs, we only
        // support the clamped-equal case for history (we always store clamped).
        if clamped != *rect {
            return Err(ForgeError::History(
                "put_rect requires a canvas-clamped rect".into(),
            ));
        }
        let w = self.width as usize;
        let layer = &mut self.layers[layer_idx];
        for ry in 0..clamped.h {
            let dy = (clamped.y + ry as i32) as u32 as usize;
            for rx in 0..clamped.w {
                let dx = (clamped.x + rx as i32) as u32 as usize;
                let d = (dy * w + dx) * 4;
                let s = (ry as usize * clamped.w as usize + rx as usize) * 4;
                layer.pixels[d..d + 4].copy_from_slice(&data[s..s + 4]);
            }
        }
        self.touch_layer(layer_idx);
        Ok(())
    }

    /// Cache key input: signature of one layer (gen included only where the
    /// compositor caches pixel content — see `composite_cached`).
    fn layer_sig(l: &Layer, with_gen: bool) -> (Uuid, u64, bool, u32, BlendMode) {
        (
            l.id,
            if with_gen { l.gen } else { 0 },
            l.visible,
            l.opacity.to_bits(),
            l.blend,
        )
    }

    /// Full-document composite with a below-active-layer cache.
    ///
    /// Correctness: layers below `active` are re-flattened only when their
    /// content or blend state changes (tracked by per-layer `gen` counters
    /// plus `struct_rev`); the active layer and everything above it are
    /// always composited fresh, so stroke previews can never go stale.
    pub fn composite_cached(&self, cache: &mut BelowCache) -> Vec<u8> {
        let end = self.layers.len();
        let active = self.active.min(end.saturating_sub(1).max(0)).min(end);
        let below: Vec<_> = self.layers[..active.min(end)]
            .iter()
            .map(|l| Self::layer_sig(l, true))
            .collect();
        let active_sig = self
            .layers
            .get(active)
            .map(|l| Self::layer_sig(l, false))
            .unwrap_or((Uuid::nil(), 0, false, 0, BlendMode::Normal));
        let above: Vec<_> = self.layers[active.saturating_add(1).min(end)..]
            .iter()
            .map(|l| Self::layer_sig(l, false))
            .collect();
        let key = CacheKey {
            w: self.width,
            h: self.height,
            active,
            struct_rev: self.struct_rev,
            below,
            active_sig,
            above,
        };
        if cache.key.as_ref() != Some(&key) {
            let mut flat = vec![0u8; self.width as usize * self.height as usize * 4];
            for l in &self.layers[..active.min(end)] {
                apply_layer_over_bytes(&mut flat, l);
            }
            cache.below = flat;
            cache.key = Some(key);
        }
        let mut out = cache.below.clone();
        if let Some(l) = self.layers.get(active) {
            apply_layer_over_bytes(&mut out, l);
        }
        for l in &self.layers[active.saturating_add(1).min(end)..] {
            apply_layer_over_bytes(&mut out, l);
        }
        out
    }

    /// Integer fast-path composite (Normal layers) with float fallback for
    /// exotic blend modes. Matches [`Self::composite`] within ±2 LSB.
    pub fn composite_fast(&self) -> Vec<u8> {
        let mut out = vec![0u8; self.width as usize * self.height as usize * 4];
        for l in &self.layers {
            apply_layer_over_bytes(&mut out, l);
        }
        out
    }

    /// Composite only `rect` (clamped to the canvas) with the same integer
    /// path as [`Self::composite_fast`]. Returns the clamped rect and its
    /// row-major straight-alpha pixels. Powers dirty-rect display refresh so
    /// strokes never pay for a full-canvas composite.
    pub fn composite_region(&self, rect: &IRect) -> Option<(IRect, Vec<u8>)> {
        let c = rect.clamp(self.width, self.height)?;
        if c.is_empty() {
            return None;
        }
        let mut out = vec![0u8; c.w as usize * c.h as usize * 4];
        let stride = self.width as usize;
        for l in &self.layers {
            if !l.visible {
                continue;
            }
            let eff = l.opacity.clamp(0.0, 1.0);
            if eff <= 0.0 {
                continue;
            }
            if l.blend == BlendMode::Normal {
                let sa_scale = (eff * 255.0).round() as u32;
                for ry in 0..c.h {
                    for rx in 0..c.w {
                        let si = (((c.y + ry as i32) as usize) * stride
                            + (c.x + rx as i32) as usize)
                            * 4;
                        let di = (ry as usize * c.w as usize + rx as usize) * 4;
                        over_normal(&mut out[di..di + 4], &l.pixels[si..si + 4], sa_scale);
                    }
                }
            } else {
                for ry in 0..c.h {
                    for rx in 0..c.w {
                        let si = (((c.y + ry as i32) as usize) * stride
                            + (c.x + rx as i32) as usize)
                            * 4;
                        let di = (ry as usize * c.w as usize + rx as usize) * 4;
                        over_blend(&mut out[di..di + 4], &l.pixels[si..si + 4], l.blend, eff);
                    }
                }
            }
        }
        Some((c, out))
    }
}

/// Compositor below-cache. Held by the app; keyed inside `composite_cached`.
#[derive(Debug, Default)]
pub struct BelowCache {
    key: Option<CacheKey>,
    below: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
struct CacheKey {
    w: u32,
    h: u32,
    active: usize,
    struct_rev: u64,
    below: Vec<(Uuid, u64, bool, u32, BlendMode)>,
    active_sig: (Uuid, u64, bool, u32, BlendMode),
    above: Vec<(Uuid, u64, bool, u32, BlendMode)>,
}

/// Blend one layer over a straight-alpha RGBA accumulator using integer
/// src-over for Normal layers (fast in both opt and debug builds) and a
/// per-pixel float path for exotic blend modes.
fn apply_layer_over_bytes(dst: &mut [u8], layer: &Layer) {
    if !layer.visible {
        return;
    }
    let eff = layer.opacity.clamp(0.0, 1.0);
    if eff <= 0.0 {
        return;
    }
    if layer.blend == BlendMode::Normal {
        let sa_scale = (eff * 255.0).round() as u32;
        for (d, s) in dst.chunks_exact_mut(4).zip(layer.pixels.chunks_exact(4)) {
            over_normal(d, s, sa_scale);
        }
    } else {
        for (d, s) in dst.chunks_exact_mut(4).zip(layer.pixels.chunks_exact(4)) {
            over_blend(d, s, layer.blend, eff);
        }
    }
}

/// Integer src-over of one straight-alpha pixel. `sa_scale` folds layer
/// opacity into source alpha (255 == opaque layer).
fn over_normal(d: &mut [u8], s: &[u8], sa_scale: u32) {
    let sa = (s[3] as u32 * sa_scale + 127) / 255;
    if sa == 0 {
        return;
    }
    let da = d[3] as u32;
    let t = 255 - sa;
    let out_a = sa + (da * t + 127) / 255;
    if out_a == 0 {
        d[0] = 0;
        d[1] = 0;
        d[2] = 0;
        d[3] = 0;
    } else {
        let den = out_a * 255;
        for k in 0..3 {
            let num = s[k] as u32 * sa * 255 + d[k] as u32 * da * t;
            d[k] = ((num + den / 2) / den).min(255) as u8;
        }
        d[3] = out_a.min(255) as u8;
    }
}

/// Float src-over of one pixel with an exotic blend mode.
fn over_blend(d: &mut [u8], s: &[u8], blend: BlendMode, eff: f32) {
    let sa = (s[3] as f32 / 255.0) * eff;
    if sa <= 0.0 {
        return;
    }
    let (sr, sg, sb) = (
        s[0] as f32 / 255.0,
        s[1] as f32 / 255.0,
        s[2] as f32 / 255.0,
    );
    let (dr, dg, db, da) = (
        d[0] as f32 / 255.0,
        d[1] as f32 / 255.0,
        d[2] as f32 / 255.0,
        d[3] as f32 / 255.0,
    );
    let (br, bg, bb) = (
        blend.blend_channel(sr, dr),
        blend.blend_channel(sg, dg),
        blend.blend_channel(sb, db),
    );
    let out_a = sa + da * (1.0 - sa);
    if out_a > 1e-6 {
        d[0] = ((br * sa + dr * da * (1.0 - sa)) / out_a)
            .clamp(0.0, 1.0)
            .mul_add(255.0, 0.0)
            .round() as u8;
        d[1] = ((bg * sa + dg * da * (1.0 - sa)) / out_a)
            .clamp(0.0, 1.0)
            .mul_add(255.0, 0.0)
            .round() as u8;
        d[2] = ((bb * sa + db * da * (1.0 - sa)) / out_a)
            .clamp(0.0, 1.0)
            .mul_add(255.0, 0.0)
            .round() as u8;
        d[3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_doc_invariants() {
        let d = Document::new(64, 64).unwrap();
        assert!(d.check_invariants().is_ok());
        assert_eq!(d.layers.len(), 1);
    }

    #[test]
    fn layer_crud() {
        let mut d = Document::new(32, 32).unwrap();
        let id = d.add_layer(None);
        assert_eq!(d.layers.len(), 2);
        assert!(d.find_layer(id).is_some());
        d.duplicate_layer(1).unwrap();
        assert_eq!(d.layers.len(), 3);
        d.move_layer(2, 0).unwrap();
        assert_eq!(d.layers.len(), 3);
        d.remove_layer(0).unwrap();
        assert_eq!(d.layers.len(), 2);
        assert!(d.check_invariants().is_ok());
    }

    #[test]
    fn cannot_delete_last_layer() {
        let mut d = Document::new(16, 16).unwrap();
        assert!(d.remove_layer(0).is_err());
    }

    #[test]
    fn composite_opaque_red() {
        let mut d = Document::new(4, 4).unwrap();
        d.fill_active_layer([255, 0, 0, 255]);
        let comp = d.composite();
        assert_eq!(&comp[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn composite_transparent_is_zero() {
        let d = Document::new(4, 4).unwrap();
        assert_eq!(d.composite(), vec![0u8; 4 * 4 * 4]);
    }

    #[test]
    fn multiply_blend() {
        let mut d = Document::new(1, 1).unwrap();
        d.fill_active_layer([255, 255, 255, 255]);
        let id = d.add_layer(None);
        let idx = d.find_layer(id).unwrap();
        d.layers[idx].blend = BlendMode::Multiply;
        d.layers[idx].pixels = vec![255, 0, 0, 255];
        let comp = d.composite();
        // red multiply white = red
        assert_eq!(&comp[0..4], &[255, 0, 0, 255]);
        // white multiply red: swap
        let mut d2 = Document::new(1, 1).unwrap();
        d2.fill_active_layer([255, 0, 0, 255]);
        let id2 = d2.add_layer(None);
        let idx2 = d2.find_layer(id2).unwrap();
        d2.layers[idx2].blend = BlendMode::Multiply;
        d2.layers[idx2].pixels = vec![0, 255, 0, 255];
        let comp2 = d2.composite();
        // red * green = black
        assert_eq!(&comp2[0..4], &[0, 0, 0, 255]);
    }

    #[test]
    fn rect_roundtrip() {
        let mut d = Document::new(8, 8).unwrap();
        d.fill_active_layer([10, 20, 30, 255]);
        let r = IRect::new(2, 2, 4, 4);
        let (rc, data) = d.get_rect(0, &r).unwrap();
        assert_eq!(rc, r);
        let replacement = vec![200u8; 4 * 4 * 4];
        d.put_rect(0, &rc, &replacement).unwrap();
        let (_, data2) = d.get_rect(0, &r).unwrap();
        assert_eq!(data2, replacement);
        assert_ne!(data, data2);
    }

    #[test]
    fn merge_down_normal() {
        let mut d = Document::new(2, 2).unwrap();
        d.fill_active_layer([255, 0, 0, 255]);
        let id = d.add_layer(None);
        let idx = d.find_layer(id).unwrap();
        d.layers[idx].pixels = vec![
            0, 0, 255, 128, 0, 0, 255, 128, 0, 0, 255, 128, 0, 0, 255, 128,
        ];
        d.merge_down(idx).unwrap();
        assert_eq!(d.layers.len(), 1);
        let comp = d.composite();
        // semi blue over opaque red: b channel > 100, r channel > 100
        assert!(comp[2] > 100 && comp[0] > 100);
    }

    fn mixed_doc() -> Document {
        let mut d = Document::new(16, 12).unwrap();
        d.fill_active_layer([255, 0, 0, 255]);
        d.add_layer(Some("Top".into()));
        let idx = d.active;
        let mut px = vec![0u8; 16 * 12 * 4];
        for (i, p) in px.chunks_exact_mut(4).enumerate() {
            let v = (i % 3 == 0) as u8 * 255;
            p.copy_from_slice(&[0, v, 255 - v, (100 + (i % 156)) as u8]);
        }
        let r = IRect::new(0, 0, 16, 12);
        d.put_rect(idx, &r, &px).unwrap();
        d.layers[idx].blend = BlendMode::Multiply;
        d.touch_layer(idx);
        d
    }

    #[test]
    fn fast_matches_float() {
        let d = mixed_doc();
        let a = d.composite();
        let b = d.composite_fast();
        assert_eq!(a.len(), b.len());
        let max_diff = a
            .iter()
            .zip(b.iter())
            .map(|(x, y)| (*x as i16 - *y as i16).abs())
            .max()
            .unwrap();
        assert!(max_diff <= 2, "max diff {max_diff}");
    }

    #[test]
    fn cached_matches_and_invalidates() {
        let mut d = mixed_doc();
        // Paint on the top (active) layer: below-cache must stay valid.
        let mut cache = BelowCache::default();
        let c1 = d.composite_cached(&mut cache);
        assert_eq!(c1, d.composite_fast());
        let c2 = d.composite_cached(&mut cache);
        assert_eq!(c1, c2);
        // Mutate a BELOW layer via the tracked path: cache must refresh.
        d.active = 1;
        let r = IRect::new(0, 0, 4, 4);
        d.put_rect(0, &r, &vec![0u8; 4 * 4 * 4]).unwrap();
        let c3 = d.composite_cached(&mut cache);
        assert_eq!(c3, d.composite_fast());
        assert_ne!(c1, c3);
        // Structural change also invalidates.
        d.add_layer(None);
        let c4 = d.composite_cached(&mut cache);
        assert_eq!(c4, d.composite_fast());
    }

    #[test]
    fn region_matches_full() {
        let d = mixed_doc();
        let full = d.composite_fast();
        let r = IRect::new(4, 3, 8, 6);
        let (c, part) = d.composite_region(&r).unwrap();
        assert_eq!(c, r);
        for ry in 0..6 {
            for rx in 0..8 {
                let fi = (((3 + ry) * 16 + (4 + rx)) * 4) as usize;
                let pi = (ry * 8 + rx) as usize * 4;
                assert_eq!(
                    &full[fi..fi + 4],
                    &part[pi..pi + 4],
                    "mismatch at {rx},{ry}"
                );
            }
        }
        // Outside-canvas rects clamp or vanish.
        assert!(d
            .composite_region(&IRect::new(-100, -100, 10, 10))
            .is_none());
        let (c2, _) = d.composite_region(&IRect::new(14, 10, 10, 10)).unwrap();
        assert_eq!((c2.w, c2.h), (2, 2));
    }

    #[test]
    fn crop_rebuilds_layers() {
        let mut d = Document::new(16, 16).unwrap();
        d.fill_active_layer([9, 9, 9, 255]);
        d.crop(&IRect::new(4, 4, 8, 8)).unwrap();
        assert_eq!((d.width, d.height), (8, 8));
        assert!(d.check_invariants().is_ok());
        let comp = d.composite();
        assert_eq!(&comp[0..4], &[9, 9, 9, 255]);
        assert!(d.crop(&IRect::new(100, 100, 4, 4)).is_err());
        assert!(d.crop(&IRect::new(0, 0, 0, 5)).is_err());
    }
}
