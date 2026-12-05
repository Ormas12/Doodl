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
use crate::filters::{self, FilterKind};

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
    /// Group marker. Its own pixels stay transparent; the layers stacked
    /// directly beneath it whose `parent` is this marker form the group.
    #[serde(default)]
    pub is_group: bool,
    /// Id of the group marker this layer belongs to (members only).
    #[serde(default)]
    pub parent: Option<Uuid>,
    /// Grayscale mask, row-major w*h. 255 = visible, 0 = hidden.
    #[serde(default)]
    pub mask: Option<Vec<u8>>,
    #[serde(default = "default_true")]
    pub mask_enabled: bool,
    /// Clipping mask: this layer is only visible where the plain layer
    /// directly beneath it is opaque (see [`Document::clip_base`]).
    #[serde(default)]
    pub clip_to_below: bool,
    /// Alpha lock: strokes may recolour existing pixels but never change their alpha.
    #[serde(default)]
    pub alpha_lock: bool,
    /// Non-destructive adjustment applied to everything beneath this layer.
    /// Adjustment layers keep a transparent buffer and never paint.
    #[serde(default)]
    pub adjust: Option<FilterKind>,
}

pub(crate) fn default_true() -> bool {
    true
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
            is_group: false,
            parent: None,
            mask: None,
            mask_enabled: true,
            clip_to_below: false,
            alpha_lock: false,
            adjust: None,
        })
    }

    /// Mask to apply when compositing, if one is set and enabled.
    fn active_mask(&self) -> Option<&[u8]> {
        if self.mask_enabled {
            self.mask.as_deref()
        } else {
            None
        }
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
            if let Some(m) = &l.mask {
                if m.len() != expect / 4 {
                    return Err(ForgeError::Corrupt(format!(
                        "layer '{}' mask has {} bytes, expected {}",
                        l.name,
                        m.len(),
                        expect / 4
                    )));
                }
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
        let mut layer = Layer::transparent(self.width, self.height, name).expect("dims already valid");
        let id = layer.id;
        // Insert above active. A layer added above a group member joins that
        // group; anywhere else it starts outside any group.
        let at = (self.active + 1).min(self.layers.len());
        if self.layers.get(self.active).is_some_and(|l| !l.is_group) {
            layer.parent = self.layers[self.active].parent;
        }
        self.layers.insert(at, layer);
        self.active = at;
        self.normalize_groups();
        self.bump_structure();
        id
    }

    /// Adds a non-destructive adjustment layer above the active layer. It never
    /// joins a group (it sits above the group's marker) and is never painted on.
    pub fn add_adjustment_layer(&mut self, kind: FilterKind, name: Option<String>) -> ForgeResult<Uuid> {
        if !filters::is_pointwise(kind) {
            return Err(ForgeError::History(
                "Only colour adjustments can be layers".to_string(),
            ));
        }
        let mut at = (self.active + 1).min(self.layers.len());
        if let Some(active) = self.layers.get(self.active) {
            let marker = if active.is_group {
                Some(self.active)
            } else {
                active.parent.and_then(|p| {
                    self.layers[self.active + 1..]
                        .iter()
                        .position(|m| m.is_group && m.id == p)
                        .map(|k| self.active + 1 + k)
                })
            };
            if let Some(m) = marker {
                at = m + 1;
            }
        }
        if self.layers.get(at).is_some_and(|l| l.clip_to_below) {
            return Err(ForgeError::History(
                "Turn off clipping on the layer above first".to_string(),
            ));
        }
        let n = self.layers.len() + 1;
        let name = name.unwrap_or_else(|| format!("Adjustment {n}"));
        let mut layer = Layer::transparent(self.width, self.height, name)?;
        layer.adjust = Some(kind);
        let id = layer.id;
        self.layers.insert(at, layer);
        self.active = at;
        self.normalize_groups();
        self.bump_structure();
        Ok(id)
    }

    /// Changes the settings of an existing adjustment layer (undoable as structure).
    pub fn set_adjustment(&mut self, index: usize, kind: FilterKind) -> ForgeResult<()> {
        if !filters::is_pointwise(kind) {
            return Err(ForgeError::History(
                "Only colour adjustments can be layers".to_string(),
            ));
        }
        let layer = self
            .layers
            .get_mut(index)
            .filter(|l| l.adjust.is_some())
            .ok_or_else(|| ForgeError::History("Not an adjustment layer".to_string()))?;
        layer.adjust = Some(kind);
        self.bump_structure();
        Ok(())
    }

    /// Removes the layer at `index`. Removing a group marker removes its
    /// members too. Returns the layer that was at `index`.
    pub fn remove_layer(&mut self, index: usize) -> ForgeResult<Layer> {
        if index >= self.layers.len() {
            return Err(ForgeError::History("Layer index out of range".to_string()));
        }
        let range = self.block_range(index);
        if self.layers.len() - range.len() < 1 {
            return Err(ForgeError::History(
                "Cannot delete the last layer".to_string(),
            ));
        }
        let removed: Vec<Layer> = self.layers.drain(range.clone()).collect();
        let len = range.len();
        if self.active >= range.end {
            self.active -= len;
        } else if self.active >= range.start {
            self.active = range.start;
        }
        self.active = self.active.min(self.layers.len() - 1);
        self.normalize_groups();
        self.bump_structure();
        Ok(removed.into_iter().nth(index - range.start).expect("index in block"))
    }


    /// Duplicates the layer at `index`. A group marker is duplicated together
    /// with its members, placed above the original block. Returns the id of
    /// the copy of `index`.
    pub fn duplicate_layer(&mut self, index: usize) -> ForgeResult<Uuid> {
        if index >= self.layers.len() {
            return Err(ForgeError::History("Layer index out of range".to_string()));
        }
        let range = self.block_range(index);
        let mut copies: Vec<Layer> = Vec::with_capacity(range.len());
        let mut remap: Vec<(Uuid, Uuid)> = Vec::with_capacity(range.len());
        for i in range.clone() {
            let mut c = self.layers[i].clone();
            let new_id = Uuid::new_v4();
            remap.push((self.layers[i].id, new_id));
            c.id = new_id;
            copies.push(c);
        }
        for c in &mut copies {
            if let Some(p) = c.parent {
                if let Some((_, new)) = remap.iter().find(|(old, _)| *old == p) {
                    c.parent = Some(*new);
                }
            }
        }
        let offset = index - range.start;
        copies[offset].name = format!("{} copy", self.layers[index].name);
        let target = copies[offset].id;
        let at = range.end;
        for (k, c) in copies.into_iter().enumerate() {
            self.layers.insert(at + k, c);
        }
        self.active = at + offset;
        self.normalize_groups();
        self.bump_structure();
        Ok(target)
    }


    /// Moves the layer at `from` so its top (for a group, the marker) lands at
    /// index `to` of the final list. A group marker moves together with its
    /// members. A plain layer dropped directly above a group joins it.
    pub fn move_layer(&mut self, from: usize, to: usize) -> ForgeResult<()> {
        if from >= self.layers.len() || to >= self.layers.len() {
            return Err(ForgeError::History("Layer index out of range".to_string()));
        }
        let range = self.block_range(from);
        let len = range.len();
        let at = (to + 1).saturating_sub(len);
        if at == range.start {
            return Ok(());
        }
        let active_id = self.layers[self.active].id;
        let block: Vec<Layer> = self.layers.drain(range).collect();
        let at = at.min(self.layers.len());
        for (k, l) in block.into_iter().enumerate() {
            self.layers.insert(at + k, l);
        }
        self.active = self.find_layer(active_id).unwrap_or(0);
        if len == 1 && !self.layers[at].is_group {
            self.settle_membership(at);
        }
        self.normalize_groups();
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
        if self.layers[index].is_group || self.layers[index - 1].is_group {
            return Err(ForgeError::History(
                "Groups can't be merged; ungroup first".to_string(),
            ));
        }
        if self.layers[index].adjust.is_some() || self.layers[index - 1].adjust.is_some() {
            return Err(ForgeError::History(
                "Adjustment layers can't be merged; delete or hide them instead".to_string(),
            ));
        }
        let top = self.layers[index].clone();
        if top.visible && top.opacity > 0.0 {
            let w = self.width as usize;
            let full = IRect::new(0, 0, self.width, self.height);
            let clip_px = self.clip_base(index).map(|b| self.layers[b].pixels.clone());
            let src = Src {
                pixels: &top.pixels,
                w,
                org: (0, 0),
                eff: top.opacity.clamp(0.0, 1.0),
                blend: top.blend,
                mask: top.active_mask(),
                clip: clip_px.as_deref(),
            };
            blend_rect(&mut self.layers[index - 1].pixels, &full, w, &src);
        }
        self.layers.remove(index);
        self.active = (index - 1).min(self.layers.len() - 1);
        self.normalize_groups();
        self.bump_structure();
        Ok(())
    }

    /// Re-validates group membership after a structural edit. A member must
    /// sit directly beneath its marker or beneath another member of the same
    /// group; anything else becomes ungrouped. Markers never belong to a group.
    pub fn normalize_groups(&mut self) {
        let mut expect: Option<Uuid> = None;
        for l in self.layers.iter_mut().rev() {
            if l.is_group {
                l.parent = None;
                expect = Some(l.id);
            } else if l.adjust.is_none() && l.parent.is_some() && l.parent == expect {
                // Valid member: the run continues below it.
            } else {
                l.parent = None;
                expect = None;
            }
        }
    }

    /// Index range that moves, removes or duplicates together with the layer
    /// at `i`: a group marker brings its members along, anything else is alone.
    fn block_range(&self, i: usize) -> std::ops::Range<usize> {
        if !self.layers[i].is_group {
            return i..i + 1;
        }
        let id = self.layers[i].id;
        let mut s = i;
        while s > 0 && !self.layers[s - 1].is_group && self.layers[s - 1].parent == Some(id) {
            s -= 1;
        }
        s..i + 1
    }

    /// Gives plain layer `i` the group of the layer directly above it.
    fn settle_membership(&mut self, i: usize) {
        let parent = match self.layers.get(i + 1) {
            Some(above) if above.is_group => Some(above.id),
            Some(above) => above.parent,
            None => None,
        };
        self.layers[i].parent = parent;
    }

    /// Wraps the plain layer at `index` in a new group marker placed above it.
    pub fn new_group(&mut self, index: usize) -> ForgeResult<Uuid> {
        if index >= self.layers.len() {
            return Err(ForgeError::History("Layer index out of range".to_string()));
        }
        if self.layers[index].is_group || self.layers[index].parent.is_some() {
            return Err(ForgeError::History(
                "Pick a layer that isn't in a group".to_string(),
            ));
        }
        let n = self.layers.iter().filter(|l| l.is_group).count() + 1;
        let mut marker = Layer::transparent(self.width, self.height, format!("Group {n}"))
            .expect("dims already valid");
        marker.is_group = true;
        let id = marker.id;
        self.layers[index].parent = Some(id);
        self.layers.insert(index + 1, marker);
        self.active = index + 1;
        self.normalize_groups();
        self.bump_structure();
        Ok(id)
    }

    /// Dissolves the group marker at `index`; its members stay in place as
    /// ungrouped layers.
    pub fn ungroup(&mut self, index: usize) -> ForgeResult<()> {
        if index >= self.layers.len() || !self.layers[index].is_group {
            return Err(ForgeError::History("Not a group".to_string()));
        }
        let id = self.layers[index].id;
        self.layers.remove(index);
        for l in &mut self.layers {
            if l.parent == Some(id) {
                l.parent = None;
            }
        }
        self.active = self.active.min(self.layers.len() - 1);
        if self.active > index {
            self.active -= 1;
        }
        self.normalize_groups();
        self.bump_structure();
        Ok(())
    }

    /// Takes member `index` out of its group and places it directly above
    /// the group's marker.
    pub fn move_out_of_group(&mut self, index: usize) -> ForgeResult<()> {
        let Some(marker_id) = self.layers.get(index).and_then(|l| l.parent) else {
            return Err(ForgeError::History("Layer isn't in a group".to_string()));
        };
        let active_id = self.layers[self.active].id;
        let mut layer = self.layers.remove(index);
        layer.parent = None;
        let marker_at = self
            .find_layer(marker_id)
            .ok_or_else(|| ForgeError::History("Group marker missing".to_string()))?;
        self.layers.insert(marker_at + 1, layer);
        self.active = self.find_layer(active_id).unwrap_or(0);
        self.normalize_groups();
        self.bump_structure();
        Ok(())
    }

    /// Puts plain layer `index` into the group whose marker is `marker_id`,
    /// directly beneath the marker.
    pub fn move_into_group(&mut self, index: usize, marker_id: Uuid) -> ForgeResult<()> {
        if index >= self.layers.len() {
            return Err(ForgeError::History("Layer index out of range".to_string()));
        }
        let Some(marker_at) = self.find_layer(marker_id) else {
            return Err(ForgeError::History("Group marker missing".to_string()));
        };
        if !self.layers[marker_at].is_group || marker_at == index {
            return Err(ForgeError::History("Not a group".to_string()));
        }
        let active_id = self.layers[self.active].id;
        let mut layer = self.layers.remove(index);
        layer.parent = Some(marker_id);
        let insert_at = if index < marker_at {
            marker_at - 1
        } else {
            marker_at
        };
        self.layers.insert(insert_at, layer);
        self.active = self.find_layer(active_id).unwrap_or(0);
        self.normalize_groups();
        self.bump_structure();
        Ok(())
    }

    /// Sets a grayscale mask (w*h bytes, 255 = visible) on layer `index`.
    pub fn set_mask(&mut self, index: usize, mask: Vec<u8>) -> ForgeResult<()> {
        if index >= self.layers.len() {
            return Err(ForgeError::History("Layer index out of range".to_string()));
        }
        if mask.len() != self.width as usize * self.height as usize {
            return Err(ForgeError::History("Mask size doesn't match canvas".to_string()));
        }
        let l = &mut self.layers[index];
        l.mask = Some(mask);
        l.mask_enabled = true;
        self.touch_layer(index);
        Ok(())
    }

    /// Copies one byte per pixel of layer `index`'s mask inside `rect`
    /// (canvas-clamped). Returns None when the layer has no mask.
    pub fn mask_rect(&self, index: usize, rect: &IRect) -> Option<Vec<u8>> {
        let mask = self.layers.get(index)?.mask.as_ref()?;
        let w = self.width as usize;
        let mut out = Vec::with_capacity(rect.w as usize * rect.h as usize);
        for ry in 0..rect.h as usize {
            let row = (rect.y as usize + ry) * w + rect.x as usize;
            out.extend_from_slice(&mask[row..row + rect.w as usize]);
        }
        Some(out)
    }

    /// Writes one byte per pixel into layer `layer_idx`'s mask. `rect` must
    /// be canvas-clamped. Used by mask-paint undo/redo and stroke commits.
    pub fn put_mask_rect(&mut self, layer_idx: usize, rect: &IRect, data: &[u8]) -> ForgeResult<()> {
        let clamped = rect
            .clamp(self.width, self.height)
            .ok_or_else(|| ForgeError::History("mask rect outside canvas".into()))?;
        if clamped != *rect || data.len() != rect.w as usize * rect.h as usize {
            return Err(ForgeError::History("mask rect must be clamped and sized to data".into()));
        }
        let w = self.width as usize;
        let mask = self
            .layers
            .get_mut(layer_idx)
            .and_then(|l| l.mask.as_mut())
            .ok_or_else(|| ForgeError::History("Layer has no mask".into()))?;
        let rw = rect.w as usize;
        for ry in 0..rect.h as usize {
            let row = (rect.y as usize + ry) * w + rect.x as usize;
            mask[row..row + rw].copy_from_slice(&data[ry * rw..(ry + 1) * rw]);
        }
        self.touch_layer(layer_idx);
        Ok(())
    }

    pub fn remove_mask(&mut self, index: usize) -> ForgeResult<()> {
        self.with_mask(index, |l| {
            l.mask = None;
            l.mask_enabled = true;
        })
    }

    pub fn set_mask_enabled(&mut self, index: usize, enabled: bool) -> ForgeResult<()> {
        self.with_mask(index, |l| l.mask_enabled = enabled)
    }

    pub fn invert_mask(&mut self, index: usize) -> ForgeResult<()> {
        self.with_mask(index, |l| {
            if let Some(m) = l.mask.as_mut() {
                for v in m.iter_mut() {
                    *v = 255 - *v;
                }
            }
        })
    }

    /// Bakes the mask into the layer's alpha and removes it.
    pub fn apply_mask(&mut self, index: usize) -> ForgeResult<()> {
        if index >= self.layers.len() || self.layers[index].is_group {
            return Err(ForgeError::History("Layer can't take a mask".to_string()));
        }
        let l = &mut self.layers[index];
        let Some(mask) = l.mask.take() else {
            return Err(ForgeError::History("Layer has no mask".to_string()));
        };
        for (px, m) in l.pixels.chunks_exact_mut(4).zip(mask.iter()) {
            px[3] = ((px[3] as u32 * *m as u32 + 127) / 255) as u8;
        }
        l.mask_enabled = true;
        self.touch_layer(index);
        Ok(())
    }

    fn with_mask(&mut self, index: usize, f: impl FnOnce(&mut Layer)) -> ForgeResult<()> {
        if index >= self.layers.len() {
            return Err(ForgeError::History("Layer index out of range".to_string()));
        }
        f(&mut self.layers[index]);
        self.touch_layer(index);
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
            if let Some(m) = layer.mask.as_mut() {
                for y in 0..h {
                    m[y * w..(y + 1) * w].reverse();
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
            if let Some(m) = layer.mask.as_mut() {
                for y in 0..h / 2 {
                    let a = y * w;
                    let b = (h - 1 - y) * w;
                    for k in 0..w {
                        m.swap(a + k, b + k);
                    }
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
            if let Some(m) = layer.mask.take() {
                let mut nm = vec![0u8; c.w as usize * c.h as usize];
                for ry in 0..c.h as usize {
                    let s = (c.y as usize + ry) * old_w + c.x as usize;
                    let d = ry * c.w as usize;
                    nm[d..d + c.w as usize].copy_from_slice(&m[s..s + c.w as usize]);
                }
                layer.mask = Some(nm);
            }
        }
        self.width = c.w;
        self.height = c.h;
        self.active = self.active.min(self.layers.len().saturating_sub(1));
        self.bump_structure();
        Ok(())
    }

    /// Full-document composite, bottom -> top, straight-alpha sRGB.
    pub fn composite(&self) -> Vec<u8> {
        self.composite_fast()
    }

    /// Sample the composited image at canvas pixel coords.
    pub fn sample_composite(&self, x: i32, y: i32) -> Option<[u8; 4]> {
        let (_, px) = self.composite_region(&IRect::new(x, y, 1, 1))?;
        Some([px[0], px[1], px[2], px[3]])
    }

    /// Source description for one plain layer, or None when it contributes
    /// nothing (hidden or zero opacity).
    fn layer_src(&self, i: usize) -> Option<Src<'_>> {
        let l = &self.layers[i];
        let eff = l.opacity.clamp(0.0, 1.0);
        if !l.visible || eff <= 0.0 || l.adjust.is_some() {
            return None;
        }
        let clip = match (l.clip_to_below, self.clip_base(i)) {
            (_, Some(b)) => Some(self.layers[b].pixels.as_slice()),
            (true, None) => return None,
            (false, None) => None,
        };
        Some(Src {
            pixels: &l.pixels,
            w: self.width as usize,
            org: (0, 0),
            eff,
            blend: l.blend,
            mask: l.active_mask(),
            clip,
        })
    }

    /// Index of the layer that clips layer `i`, when clipping is enabled and
    /// valid. A clipped layer with no valid base is hidden by `layer_src`.
    pub fn clip_base(&self, i: usize) -> Option<usize> {
        if !self.layers.get(i)?.clip_to_below {
            return None;
        }
        self.clip_target(i)
    }

    /// True when layer `i` could clip to the layer beneath it.
    pub fn can_clip_to_below(&self, i: usize) -> bool {
        self.clip_target(i).is_some()
    }

    fn clip_target(&self, i: usize) -> Option<usize> {
        let l = self.layers.get(i)?;
        if l.is_group || l.adjust.is_some() || i == 0 {
            return None;
        }
        let b = &self.layers[i - 1];
        if b.is_group || b.adjust.is_some() || b.parent != l.parent {
            return None;
        }
        Some(i - 1)
    }

    /// Enables or disables clipping to the layer beneath (undoable as structure).
    pub fn set_clip_to_below(&mut self, index: usize, clip: bool) -> ForgeResult<()> {
        if index >= self.layers.len() {
            return Err(ForgeError::History("Layer index out of range".to_string()));
        }
        if clip && !self.can_clip_to_below(index) {
            return Err(ForgeError::History(
                "Layer has no plain layer beneath it to clip to".to_string(),
            ));
        }
        self.layers[index].clip_to_below = clip;
        self.bump_structure();
        Ok(())
    }

    /// Turns alpha lock on or off for a layer (undoable as structure).
    pub fn set_alpha_lock(&mut self, index: usize, lock: bool) -> ForgeResult<()> {
        let layer = self
            .layers
            .get_mut(index)
            .ok_or_else(|| ForgeError::History("Layer index out of range".to_string()))?;
        layer.alpha_lock = lock;
        self.bump_structure();
        Ok(())
    }

    /// Splits the stack (bottom -> top) into draw steps. A group marker and
    /// its contiguous members become one step so the group can be blended as
    /// a unit. Orphaned members are drawn as plain layers.
    fn draw_plan(&self) -> Vec<Draw> {
        let n = self.layers.len();
        let mut plan = Vec::with_capacity(n);
        let mut i = 0;
        while i < n {
            let l = &self.layers[i];
            if !l.is_group && l.adjust.is_none() {
                if let Some(p) = l.parent {
                    let mut j = i;
                    while j < n
                        && !self.layers[j].is_group
                        && self.layers[j].adjust.is_none()
                        && self.layers[j].parent == Some(p)
                    {
                        j += 1;
                    }
                    if j < n && self.layers[j].is_group && self.layers[j].id == p {
                        plan.push(Draw::Group {
                            marker: j,
                            members: i..j,
                        });
                        i = j + 1;
                        continue;
                    }
                }
            }
            plan.push(Draw::Layer(i));
            i += 1;
        }
        plan
    }

    /// Composite canvas rect `c` (already clamped) bottom -> top. Returns
    /// `c.w * c.h` straight-alpha RGBA pixels.
    fn composite_rect(&self, c: &IRect) -> Vec<u8> {
        let doc_w = self.width as usize;
        let mut out = vec![0u8; c.w as usize * c.h as usize * 4];
        for item in self.draw_plan() {
            match item {
                Draw::Layer(i) => {
                    if self.layers[i].adjust.is_some() {
                        self.apply_adjust_rect(&mut out, c, i);
                    } else if let Some(src) = self.layer_src(i) {
                        blend_rect(&mut out, c, doc_w, &src);
                    }
                }
                Draw::Group { marker, members } => {
                    let m = &self.layers[marker];
                    if !m.visible || m.opacity <= 0.0 {
                        continue;
                    }
                    let mut buf = vec![0u8; out.len()];
                    for i in members {
                        if let Some(src) = self.layer_src(i) {
                            blend_rect(&mut buf, c, doc_w, &src);
                        }
                    }
                    let src = Src {
                        pixels: &buf,
                        w: c.w as usize,
                        org: (c.x, c.y),
                        eff: m.opacity.clamp(0.0, 1.0),
                        blend: m.blend,
                        mask: m.active_mask(),
                        clip: None,
                    };
                    blend_rect(&mut out, c, doc_w, &src);
                }
            }
        }
        out
    }

    /// Blend plain layer `i` over a full-canvas buffer.
    fn blend_layer_full(&self, dst: &mut [u8], i: usize) {
        let full = IRect::new(0, 0, self.width, self.height);
        if self.layers[i].adjust.is_some() {
            self.apply_adjust_rect(dst, &full, i);
        } else if let Some(src) = self.layer_src(i) {
            blend_rect(dst, &full, self.width as usize, &src);
        }
    }

    /// Applies adjustment layer `i` to `out`, which holds canvas rect `c`.
    /// The filter runs on a copy and is mixed back by layer opacity times the
    /// layer mask. Alpha is never changed.
    fn apply_adjust_rect(&self, out: &mut [u8], c: &IRect, i: usize) {
        let l = &self.layers[i];
        let Some(kind) = l.adjust else { return };
        let eff = l.opacity.clamp(0.0, 1.0);
        if !l.visible || eff <= 0.0 {
            return;
        }
        let (w, h) = (c.w as usize, c.h as usize);
        let mut tile = out.to_vec();
        filters::apply(kind, &mut tile, w, h);
        let doc_w = self.width as usize;
        let mask = l.active_mask();
        for ry in 0..h {
            for rx in 0..w {
                let mut t = eff;
                if let Some(m) = mask {
                    let mi = (c.y as usize + ry) * doc_w + (c.x as usize + rx);
                    t *= m[mi] as f32 / 255.0;
                }
                if t <= 0.0 {
                    continue;
                }
                let o = (ry * w + rx) * 4;
                for k in 0..3 {
                    let a = out[o + k] as f32;
                    let b = tile[o + k] as f32;
                    out[o + k] = (a + (b - a) * t).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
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
        // Groups composite as units; the per-layer cache can't express that.
        if self.layers.iter().any(|l| l.is_group) {
            return self.composite_fast();
        }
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
            for i in 0..active.min(end) {
                self.blend_layer_full(&mut flat, i);
            }
            cache.below = flat;
            cache.key = Some(key);
        }
        let mut out = cache.below.clone();
        for i in active.min(end)..end {
            self.blend_layer_full(&mut out, i);
        }
        out
    }

    /// Full-canvas composite. Same result as [`Self::composite`]; kept as a
    /// separate name for callers that want the integer path explicitly.
    pub fn composite_fast(&self) -> Vec<u8> {
        self.composite_rect(&IRect::new(0, 0, self.width, self.height))
    }

    /// Composite only `rect` (clamped to the canvas). Returns the clamped rect
    /// and its row-major straight-alpha pixels. Powers dirty-rect display
    /// refresh so strokes never pay for a full-canvas composite.
    pub fn composite_region(&self, rect: &IRect) -> Option<(IRect, Vec<u8>)> {
        let c = rect.clamp(self.width, self.height)?;
        if c.is_empty() {
            return None;
        }
        Some((c, self.composite_rect(&c)))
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

/// One source for [`blend_rect`]: pixels sized `w` wide, placed at `org` in
/// canvas space, with layer opacity and an optional doc-sized mask.
struct Src<'a> {
    pixels: &'a [u8],
    w: usize,
    org: (i32, i32),
    eff: f32,
    blend: BlendMode,
    mask: Option<&'a [u8]>,
    /// Full-canvas RGBA of the clip base; its alpha multiplies this source.
    clip: Option<&'a [u8]>,
}

/// A step in the bottom -> top draw order: a plain layer, or a group marker
/// with its member run (`members` are indices below `marker`).
enum Draw {
    Layer(usize),
    Group {
        marker: usize,
        members: std::ops::Range<usize>,
    },
}

/// Blend `src` over `dst`, where `dst` holds the canvas rect `c` row-major.
/// Mask lookups use canvas coordinates (`doc_w` wide).
fn blend_rect(dst: &mut [u8], c: &IRect, doc_w: usize, src: &Src) {
    let sw = src.w.max(1);
    let sh = src.pixels.len() / 4 / sw;
    let eff_u = (src.eff * 255.0).round() as u32;
    let normal = src.blend == BlendMode::Normal;
    let cw = c.w as usize;
    for ry in 0..c.h as usize {
        let y = c.y + ry as i32;
        let sy = y - src.org.1;
        if sy < 0 || sy as usize >= sh {
            continue;
        }
        for rx in 0..cw {
            let x = c.x + rx as i32;
            let sx = x - src.org.0;
            if sx < 0 || sx as usize >= sw {
                continue;
            }
            let mut m = match src.mask {
                Some(mk) => mk[y as usize * doc_w + x as usize] as u32,
                None => 255,
            };
            if let Some(cp) = src.clip {
                let a = cp[(y as usize * doc_w + x as usize) * 4 + 3] as u32;
                m = (m * a + 127) / 255;
            }
            if m == 0 {
                continue;
            }
            let si = (sy as usize * sw + sx as usize) * 4;
            let di = (ry * cw + rx) * 4;
            let s = &src.pixels[si..si + 4];
            let d = &mut dst[di..di + 4];
            if normal {
                over_normal(d, s, (eff_u * m + 127) / 255);
            } else {
                over_blend(d, s, src.blend, src.eff * (m as f32 / 255.0));
            }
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

    #[test]
    fn clip_to_below_uses_base_alpha() {
        let mut d = Document::new(2, 1).unwrap();
        d.put_rect(0, &IRect::new(0, 0, 2, 1), &[255, 0, 0, 255, 0, 0, 0, 0])
            .unwrap();
        let id = d.add_layer(None);
        let idx = d.find_layer(id).unwrap();
        d.put_rect(idx, &IRect::new(0, 0, 2, 1), &[0, 255, 0, 255, 0, 255, 0, 255])
            .unwrap();
        assert!(d.set_clip_to_below(0, true).is_err());
        assert!(d.can_clip_to_below(idx));
        d.set_clip_to_below(idx, true).unwrap();
        let comp = d.composite();
        assert_eq!(&comp[0..4], &[0, 255, 0, 255]);
        assert_eq!(comp[7], 0, "clipped layer must vanish where the base is empty");
        d.set_clip_to_below(idx, false).unwrap();
        assert_eq!(d.composite()[7], 255);
    }

    #[test]
    fn clipped_layer_stays_correct_in_cache() {
        let mut d = Document::new(4, 1).unwrap();
        d.put_rect(0, &IRect::new(0, 0, 4, 1), &[255, 0, 0, 255, 255, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
            .unwrap();
        d.add_layer(None);
        let top = d.active;
        d.fill_active_layer([0, 255, 0, 255]);
        let mut cache = BelowCache::default();
        d.set_clip_to_below(top, true).unwrap();
        assert_eq!(d.composite_cached(&mut cache), d.composite_fast());
        assert_eq!(d.composite_cached(&mut cache)[15], 0, "right side has no base, stays hidden");
        // Paint the base (below the active top layer): clip result must refresh.
        d.active = top;
        d.put_rect(0, &IRect::new(2, 0, 2, 1), &[0, 0, 255, 255, 0, 0, 255, 255])
            .unwrap();
        let c = d.composite_cached(&mut cache);
        assert_eq!(c, d.composite_fast());
        assert_eq!(&c[8..12], &[0, 255, 0, 255], "green now shows where the base was painted");
        // Turning the clip off must refresh the cached below result too.
        d.set_clip_to_below(top, false).unwrap();
        let c = d.composite_cached(&mut cache);
        assert_eq!(c, d.composite_fast());
        assert_eq!(c[15], 255);
    }

    #[test]
    fn clipped_layer_without_base_is_hidden() {
        let mut d = Document::new(2, 1).unwrap();
        d.fill_active_layer([255, 0, 0, 255]);
        d.layers[0].clip_to_below = true;
        assert!(d.clip_base(0).is_none());
        assert_eq!(d.composite()[3], 0, "no valid base means the layer draws nothing");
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

    /// Red base, blue member in a group whose marker is at 50% opacity.
    fn grouped_doc() -> Document {
        let mut d = Document::new(2, 2).unwrap();
        d.fill_active_layer([255, 0, 0, 255]);
        d.add_layer(None);
        d.fill_active_layer([0, 0, 255, 255]);
        d.new_group(1).unwrap();
        d
    }

    #[test]
    fn group_opacity_applies_to_members() {
        let mut d = grouped_doc();
        assert!(d.layers[2].is_group);
        assert_eq!(d.layers[1].parent, Some(d.layers[2].id));
        d.layers[2].opacity = 0.5;
        d.touch_layer(2);
        let comp = d.composite();
        assert!((comp[0] as i16 - 128).abs() <= 3, "r {}", comp[0]);
        assert!((comp[2] as i16 - 127).abs() <= 3, "b {}", comp[2]);
    }

    #[test]
    fn invert_adjustment_flips_layer_below() {
        let mut d = Document::new(2, 2).unwrap();
        d.fill_active_layer([255, 0, 0, 255]);
        d.add_adjustment_layer(FilterKind::Invert, None).unwrap();
        assert_eq!(d.active, 1);
        assert!(d.layers[1].pixels.iter().all(|&v| v == 0), "adjust layer holds no pixels");
        let comp = d.composite();
        assert_eq!(&comp[0..4], &[0, 255, 255, 255]);
        assert!(d.check_invariants().is_ok());
    }

    #[test]
    fn adjustment_opacity_mixes_with_original() {
        let mut d = Document::new(2, 2).unwrap();
        d.fill_active_layer([255, 0, 0, 255]);
        d.add_adjustment_layer(FilterKind::Invert, None).unwrap();
        d.layers[1].opacity = 0.5;
        let comp = d.composite();
        assert!((comp[0] as i16 - 128).abs() <= 1, "r {}", comp[0]);
        assert!((comp[1] as i16 - 128).abs() <= 1, "g {}", comp[1]);
        assert_eq!(comp[3], 255);
    }

    #[test]
    fn hidden_adjustment_is_noop() {
        let mut d = Document::new(2, 2).unwrap();
        d.fill_active_layer([255, 0, 0, 255]);
        d.add_adjustment_layer(FilterKind::Invert, None).unwrap();
        d.layers[1].visible = false;
        assert_eq!(&d.composite()[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn adjustment_mask_limits_where_it_applies() {
        let mut d = Document::new(2, 1).unwrap();
        d.fill_active_layer([255, 0, 0, 255]);
        d.add_adjustment_layer(FilterKind::Invert, None).unwrap();
        d.set_mask(1, vec![0, 255]).unwrap();
        let comp = d.composite();
        assert_eq!(&comp[0..4], &[255, 0, 0, 255]);
        assert_eq!(&comp[4..8], &[0, 255, 255, 255]);
    }

    #[test]
    fn only_pointwise_filters_become_layers() {
        let mut d = Document::new(4, 4).unwrap();
        assert!(d.add_adjustment_layer(FilterKind::GaussianBlur { radius: 2.0 }, None).is_err());
        assert_eq!(d.layers.len(), 1);
        assert!(d.set_adjustment(0, FilterKind::Invert).is_err());
    }

    #[test]
    fn adjustment_layers_cannot_merge_down() {
        let mut d = Document::new(4, 4).unwrap();
        d.add_adjustment_layer(FilterKind::Desaturate, None).unwrap();
        assert!(d.merge_down(1).is_err());
        assert_eq!(d.layers.len(), 2);
    }

    #[test]
    fn adjustment_kind_round_trips_through_json() {
        let kind = FilterKind::Levels { black: 10, white: 240, gamma: 1.5 };
        let s = serde_json::to_string(&kind).unwrap();
        assert_eq!(serde_json::from_str::<FilterKind>(&s).unwrap(), kind);
    }

    #[test]
    fn mask_zeroes_hidden_pixels() {
        let mut d = Document::new(2, 2).unwrap();
        d.fill_active_layer([255, 0, 0, 255]);
        d.set_mask(0, vec![255, 0, 0, 0]).unwrap();
        let comp = d.composite();
        assert_eq!(&comp[0..4], &[255, 0, 0, 255]);
        assert_eq!(comp[7], 0);
        assert_eq!(comp[11], 0);
        d.set_mask_enabled(0, false).unwrap();
        assert_eq!(d.composite()[7], 255);
    }

    #[test]
    fn apply_mask_bakes_alpha() {
        let mut d = Document::new(2, 2).unwrap();
        d.fill_active_layer([255, 0, 0, 255]);
        d.set_mask(0, vec![0, 255, 255, 255]).unwrap();
        d.apply_mask(0).unwrap();
        assert!(d.layers[0].mask.is_none());
        assert_eq!(d.layers[0].pixel(2, 0, 0)[3], 0);
        assert_eq!(d.layers[0].pixel(2, 1, 0)[3], 255);
        assert!(d.apply_mask(0).is_err());
    }

    #[test]
    fn normalize_clears_orphan_members() {
        let mut d = Document::new(2, 2).unwrap();
        d.add_layer(None);
        d.layers[0].parent = Some(Uuid::new_v4());
        d.normalize_groups();
        assert!(d.layers[0].parent.is_none());
    }

    #[test]
    fn removing_group_takes_members() {
        let mut d = grouped_doc();
        d.add_layer(None);
        assert_eq!(d.layers.len(), 4);
        d.remove_layer(2).unwrap();
        assert_eq!(d.layers.len(), 2);
        assert!(d.check_invariants().is_ok());
    }

    #[test]
    fn move_group_moves_members_with_it() {
        let mut d = grouped_doc();
        let base_id = d.layers[0].id;
        let marker_id = d.layers[2].id;
        let member_id = d.layers[1].id;
        d.add_layer(None);
        d.move_layer(2, 3).unwrap();
        assert_eq!(d.layers[0].id, base_id);
        assert!(d.layers[1].parent.is_none());
        assert_eq!(d.layers[2].id, member_id);
        assert_eq!(d.layers[3].id, marker_id);
        assert_eq!(d.layers[2].parent, Some(marker_id));
        assert!(d.check_invariants().is_ok());
    }

    #[test]
    fn merge_down_refuses_groups() {
        let mut d = grouped_doc();
        assert!(d.merge_down(2).is_err());
        assert_eq!(d.layers.len(), 3);
    }

    #[test]
    fn ungroup_keeps_members() {
        let mut d = grouped_doc();
        d.ungroup(2).unwrap();
        assert_eq!(d.layers.len(), 2);
        assert!(d.layers.iter().all(|l| !l.is_group && l.parent.is_none()));
    }
}
