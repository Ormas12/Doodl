//! CanvasForge application: window, UI panels, canvas viewport, stroke loop.
//! Targets eframe/egui 0.36 (Panel + MenuBar + App::ui API).

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::{Color32, ColorImage, TextureHandle, TextureOptions, Vec2};
use uuid::Uuid;

use crate::brush::{build_dabs, default_presets, BrushConfig, BrushPreset, BrushTip, BrushTool};
use crate::common::{ForgeError, IRect};
use crate::document::{BelowCache, BlendMode, Document};
use crate::history::UndoStack;
use crate::selection::{Selection, SelectionShape};

/// Color picker model for the right-panel Color section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColorMode {
    Wheel,
    Square,
    Triangle,
}

impl ColorMode {
    fn name(&self) -> &'static str {
        match self {
            Self::Wheel => "Wheel",
            Self::Square => "Square",
            Self::Triangle => "Triangle",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tool {
    Brush,
    Pencil,
    Eraser,
    Line,
    Rectangle,
    Ellipse,
    Fill,
    Eyedropper,
    RectSelect,
    Move,
    Crop,
    Hand,
}

impl Tool {
    fn name(&self) -> &'static str {
        match self {
            Self::Brush => "Brush (B)",
            Self::Pencil => "Pencil (P)",
            Self::Eraser => "Eraser (E)",
            Self::Line => "Line (L)",
            Self::Rectangle => "Rectangle (U)",
            Self::Ellipse => "Ellipse (O)",
            Self::Fill => "Fill (G)",
            Self::Eyedropper => "Picker (I)",
            Self::RectSelect => "Select (M)",
            Self::Move => "Move (V)",
            Self::Crop => "Crop (C)",
            Self::Hand => "Hand (H)",
        }
    }

    fn shortcut_glyph(&self) -> &'static str {
        match self {
            Self::Brush => "B",
            Self::Pencil => "P",
            Self::Eraser => "E",
            Self::Line => "L",
            Self::Rectangle => "U",
            Self::Ellipse => "O",
            Self::Fill => "G",
            Self::Eyedropper => "I",
            Self::RectSelect => "M",
            Self::Move => "V",
            Self::Crop => "C",
            Self::Hand => "H",
        }
    }

    fn icon(&self) -> egui::ImageSource<'static> {
        match self {
            Self::Brush => egui::include_image!("../assets/icons/brush.svg"),
            Self::Pencil => egui::include_image!("../assets/icons/pencil.svg"),
            Self::Eraser => egui::include_image!("../assets/icons/eraser.svg"),
            Self::Line => egui::include_image!("../assets/icons/line.svg"),
            Self::Rectangle => egui::include_image!("../assets/icons/rect.svg"),
            Self::Ellipse => egui::include_image!("../assets/icons/ellipse.svg"),
            Self::Fill => egui::include_image!("../assets/icons/fill.svg"),
            Self::Eyedropper => egui::include_image!("../assets/icons/picker.svg"),
            Self::RectSelect => egui::include_image!("../assets/icons/select.svg"),
            Self::Move => egui::include_image!("../assets/icons/move.svg"),
            Self::Crop => egui::include_image!("../assets/icons/crop.svg"),
            Self::Hand => egui::include_image!("../assets/icons/hand.svg"),
        }
    }

    fn is_shape(&self) -> bool {
        matches!(self, Self::Line | Self::Rectangle | Self::Ellipse)
    }

    fn brush_tool(&self) -> Option<BrushTool> {
        match self {
            Self::Brush => Some(BrushTool::Brush),
            Self::Pencil => Some(BrushTool::Pencil),
            Self::Eraser => Some(BrushTool::Eraser),
            _ => None,
        }
    }
}

struct ActiveStroke {
    layer_idx: usize,
    before_full: Vec<u8>,
    bounds: Option<IRect>,
    last_canvas: (f32, f32),
    last_pressure: f32,
    smoothed: (f32, f32),
    /// Raw input trail for the windowed stabilizer (capped).
    trail: Vec<(f32, f32)>,
    /// True if any dab was laid with the pen's eraser end.
    pen_erase: bool,
}

#[derive(Debug, Clone, Copy)]
struct ShapeDraft {
    tool: Tool,
    start: (f32, f32),
    end: (f32, f32),
}

#[derive(Debug, Clone)]
struct Clipboard {
    w: u32,
    h: u32,
    pixels: Vec<u8>,
}

struct MoveOp {
    layer_idx: usize,
    before_full: Vec<u8>,
    /// Selection rect at drag start (None = whole layer).
    sel_origin: Option<Selection>,
    /// Selected pixels when moving a selection.
    sel_pixels: Option<Vec<u8>>,
    start_canvas: (f32, f32),
    dx: f32,
    dy: f32,
}

/// Cached layer thumbnail for the Layers panel.
struct ThumbEntry {
    gen: u64,
    tex: TextureHandle,
    size: Vec2,
}

pub struct CanvasForgeApp {
    doc: Document,
    history: UndoStack,
    tool: Tool,
    brush: BrushConfig,
    fg: [u8; 4],
    bg: [u8; 4],
    presets: Vec<BrushPreset>,

    zoom: f32,
    pan: Vec2,
    fit_requested: bool,

    texture: Option<TextureHandle>,
    /// Opaque checker-baked full-canvas image; mirrors `texture`.
    display: Vec<u8>,
    display_dirty: bool,
    /// Unclamped dirty region awaiting partial patch (cleared by full refresh).
    pending_rect: Option<IRect>,
    below_cache: BelowCache,
    /// Perf overlay (EMA milliseconds + build tag).
    perf: bool,
    perf_frame_ms: f32,
    perf_comp_ms: f32,
    perf_tex_ms: f32,

    active_stroke: Option<ActiveStroke>,
    shape_draft: Option<ShapeDraft>,
    shape_fill: bool,
    select_draft: Option<((f32, f32), (f32, f32))>,
    /// Active Select-tool mode.
    select_shape: SelectionShape,
    /// Lasso path being dragged (canvas coords).
    lasso_path: Vec<(f32, f32)>,
    /// Clicked points for Polygon / Smooth modes.
    poly_points: Vec<(f32, f32)>,
    selection: Option<Selection>,
    /// Crop rect being defined/edited (canvas pixels).
    crop_rect: Option<IRect>,
    /// Crop drag anchor (canvas coords).
    crop_anchor: Option<(f32, f32)>,
    clipboard: Option<Clipboard>,
    move_op: Option<MoveOp>,
    active_preset: Option<String>,
    /// Imported brush tips (PNG stamps), persisted under the data dir.
    tips: Vec<BrushTip>,
    /// Layer thumbnail cache: layer id -> rendered thumb.
    thumbs: HashMap<Uuid, ThumbEntry>,
    /// Active tip preview: (tip name, texture).
    tip_tex: Option<(String, TextureHandle)>,
    /// Stroke preview cache: (config signature, texture).
    preview_sig: u64,
    preview_tex: Option<TextureHandle>,
    /// Right-panel color picker model + cached picker textures.
    color_mode: ColorMode,
    wheel_tex: Option<TextureHandle>,
    sv_tex: Option<(u8, u32, TextureHandle)>,
    cursor_canvas: Option<(f32, f32)>,
    last_pressure: Option<f32>,
    panning: bool,
    /// True while the pen's inverted (eraser) end is in contact.
    pen_eraser: bool,
    /// Latest pen tilt degrees, when the driver reports it.
    pen_tilt: Option<(f32, f32)>,

    current_path: Option<PathBuf>,
    recent: Vec<String>,
    status: String,
    error: Option<String>,
    show_welcome: bool,
    show_shortcuts: bool,
    show_about: bool,
    show_new_doc: bool,
    new_w: u32,
    new_h: u32,
    new_bg_white: bool,
    confirm_pending: Option<String>,
    rename_target: Option<usize>,
    /// Set once the user confirms exit (with or without saving) so the
    /// close-request interceptor below stops re-cancelling the shutdown.
    exit_confirmed: bool,

    last_autosave: Instant,
    autosave_interval: Duration,
    frame_count: u64,
}

impl CanvasForgeApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        crate::platform::ensure_dirs();
        egui_extras::install_image_loaders(&cc.egui_ctx);
        let mut visuals = egui::Visuals::dark();
        visuals.selection.bg_fill = Color32::from_rgb(0, 150, 220);
        cc.egui_ctx.set_visuals(visuals);

        let doc = Document::new(1920, 1080).expect("default dims valid");
        let composite = doc.composite();
        let display = composite_over_checker(&composite, doc.width, doc.height);
        let mut app = Self {
            doc,
            history: UndoStack::new(),
            tool: Tool::Brush,
            brush: BrushConfig::default(),
            fg: [20, 20, 20, 255],
            bg: [255, 255, 255, 255],
            presets: default_presets(),
            zoom: 0.5,
            pan: Vec2::ZERO,
            fit_requested: true,
            texture: None,
            display,
            display_dirty: true,
            pending_rect: None,
            below_cache: BelowCache::default(),
            perf: true,
            perf_frame_ms: 0.0,
            perf_comp_ms: 0.0,
            perf_tex_ms: 0.0,
            active_stroke: None,
            shape_draft: None,
            shape_fill: false,
            select_draft: None,
            select_shape: SelectionShape::Rect,
            lasso_path: Vec::new(),
            poly_points: Vec::new(),
            selection: None,
            crop_rect: None,
            crop_anchor: None,
            clipboard: None,
            move_op: None,
            active_preset: None,
            tips: load_tips(),
            thumbs: HashMap::new(),
            tip_tex: None,
            preview_sig: 0,
            preview_tex: None,
            color_mode: ColorMode::Wheel,
            wheel_tex: None,
            sv_tex: None,
            cursor_canvas: None,
            last_pressure: None,
            panning: false,
            pen_eraser: false,
            pen_tilt: None,
            current_path: None,
            recent: load_recent(),
            status: "Ready. Draw with left mouse. Middle-drag to pan, wheel to zoom.".into(),
            error: None,
            show_welcome: true,
            show_shortcuts: false,
            show_about: false,
            show_new_doc: false,
            new_w: 1920,
            new_h: 1080,
            new_bg_white: false,
            confirm_pending: None,
            rename_target: None,
            exit_confirmed: false,
            last_autosave: Instant::now(),
            autosave_interval: Duration::from_secs(60),
            frame_count: 0,
        };
        app.brush.color = app.fg;
        let rec = crate::platform::recovery_file();
        if rec.exists() {
            app.status = "Recovery snapshot found — File > Open Recovery to restore.".into();
        }
        app
    }

    fn image_rect(&self, available: egui::Rect) -> egui::Rect {
        let size = Vec2::new(
            self.doc.width as f32 * self.zoom,
            self.doc.height as f32 * self.zoom,
        );
        let center = available.center() + self.pan;
        egui::Rect::from_center_size(center, size)
    }

    fn screen_to_canvas(&self, img: egui::Rect, p: egui::Pos2) -> (f32, f32) {
        to_canvas(img, self.zoom, p)
    }

    fn mark_composite_dirty(&mut self) {
        self.display_dirty = true;
        self.pending_rect = None;
    }

    /// Mark a (possibly unclamped) canvas region for partial display refresh.
    /// Strokes and selection moves use this so frames cost ∝ dirty area.
    fn mark_display_rect(&mut self, rect: IRect) {
        if rect.is_empty() {
            return;
        }
        self.pending_rect = Some(match self.pending_rect {
            Some(b) => b.union(&rect),
            None => rect,
        });
    }

    fn refresh_display(&mut self, ctx: &egui::Context) {
        if self.display_dirty {
            let t0 = Instant::now();
            let comp = self.doc.composite_cached(&mut self.below_cache);
            // Bake the transparency checkerboard into the *display* image so
            // it always covers the full canvas exactly (no tile caps, seams).
            // Sampling and export use the document composite (unaffected).
            self.display = composite_over_checker(&comp, self.doc.width, self.doc.height);
            let img = ColorImage::from_rgba_unmultiplied(
                [self.doc.width as usize, self.doc.height as usize],
                &self.display,
            );
            let t1 = Instant::now();
            match &mut self.texture {
                Some(t) => t.set(img, TextureOptions::NEAREST),
                None => {
                    self.texture = Some(ctx.load_texture("canvas", img, TextureOptions::NEAREST));
                }
            }
            let t2 = Instant::now();
            self.perf_comp_ms = ema(
                self.perf_comp_ms,
                t1.duration_since(t0).as_secs_f32() * 1000.0,
            );
            self.perf_tex_ms = ema(
                self.perf_tex_ms,
                t2.duration_since(t1).as_secs_f32() * 1000.0,
            );
            self.pending_rect = None;
            self.display_dirty = false;
        } else if let Some(r) = self.pending_rect.take() {
            // Partial path: re-composite + re-upload only the dirty rect.
            let t0 = Instant::now();
            if let Some((c, raw)) = self.doc.composite_region(&r) {
                let patch = bake_patch(&raw, &c);
                // Mirror into the display buffer.
                for ry in 0..c.h {
                    let dy = ((c.y + ry as i32) as usize) * self.doc.width as usize * 4
                        + c.x as usize * 4;
                    let sy = ry as usize * c.w as usize * 4;
                    self.display[dy..dy + c.w as usize * 4]
                        .copy_from_slice(&patch[sy..sy + c.w as usize * 4]);
                }
                let patch_img =
                    ColorImage::from_rgba_unmultiplied([c.w as usize, c.h as usize], &patch);
                let t1 = Instant::now();
                if let Some(t) = &mut self.texture {
                    t.set_partial(
                        [c.x as usize, c.y as usize],
                        patch_img,
                        TextureOptions::NEAREST,
                    );
                } else {
                    self.display_dirty = true;
                }
                let t2 = Instant::now();
                self.perf_comp_ms = ema(
                    self.perf_comp_ms,
                    t1.duration_since(t0).as_secs_f32() * 1000.0,
                );
                self.perf_tex_ms = ema(
                    self.perf_tex_ms,
                    t2.duration_since(t1).as_secs_f32() * 1000.0,
                );
            }
        }
    }

    fn doc_texture_ok(&self) -> bool {
        self.texture.is_some()
    }

    fn begin_stroke(&mut self, canvas: (f32, f32), pressure: f32) {
        if self.doc.layers.is_empty() {
            return;
        }
        if !self.doc.active_layer().visible {
            self.status = "Active layer is hidden — unhide it to paint.".into();
            return;
        }
        let idx = self.doc.active;
        let before_full = self.doc.layers[idx].pixels.clone();
        self.active_stroke = Some(ActiveStroke {
            layer_idx: idx,
            before_full,
            bounds: None,
            last_canvas: canvas,
            last_pressure: pressure,
            smoothed: canvas,
            trail: vec![canvas],
            pen_erase: false,
        });
        self.extend_stroke(canvas, pressure);
    }

    fn extend_stroke(&mut self, canvas: (f32, f32), pressure: f32) {
        let st = match &mut self.active_stroke {
            Some(s) => s,
            None => return,
        };
        let tool = match self.tool.brush_tool() {
            Some(t) => t,
            None => return,
        };
        self.brush.color = if tool.is_eraser() || self.pen_eraser {
            [0, 0, 0, 255]
        } else {
            self.fg
        };
        // Remember pen-eraser use so undo labels stay truthful.
        if self.pen_eraser {
            st.pen_erase = true;
        }
        let cfg = self.brush.sanitized();
        // Windowed-trail stabilizer: uniform at any brush size.
        st.trail.push(canvas);
        if st.trail.len() > 32 {
            st.trail.drain(..st.trail.len() - 32);
        }
        let sm = crate::brush::stabilize_trail(&st.trail, cfg.stabilizer);
        st.smoothed = sm;
        let dabs = build_dabs(
            tool,
            &cfg,
            st.last_canvas.0,
            st.last_canvas.1,
            st.last_pressure,
            sm.0,
            sm.1,
            pressure,
        );
        let w = self.doc.width;
        let h = self.doc.height;
        let tip = self.brush.tip.clone();
        let layer = &mut self.doc.layers[st.layer_idx];
        let mut local: Option<IRect> = None;
        for d in &dabs {
            crate::brush::apply_dab(&mut layer.pixels, w, h, d, tip.as_ref());
            let r = (d.size * 0.5).ceil() as i32 + 1;
            let dr = IRect::new(
                (d.x as i32) - r,
                (d.y as i32) - r,
                (2 * r) as u32,
                (2 * r) as u32,
            );
            st.bounds = Some(match st.bounds {
                Some(b) => b.union(&dr),
                None => dr,
            });
            local = Some(match local {
                Some(b) => b.union(&dr),
                None => dr,
            });
        }
        st.last_canvas = sm;
        st.last_pressure = pressure;
        let idx = st.layer_idx;
        self.doc.touch_layer(idx);
        // Partial display refresh: this motion's dabs only.
        match local {
            Some(r) => self.mark_display_rect(r),
            None => self.mark_composite_dirty(),
        }
    }

    fn end_stroke(&mut self, label: &str) {
        let st = match self.active_stroke.take() {
            Some(s) => s,
            None => return,
        };
        let bounds = match st.bounds {
            Some(b) => b,
            None => return,
        };
        let clamped = match bounds.clamp(self.doc.width, self.doc.height) {
            Some(c) => c,
            None => return,
        };
        if clamped.is_empty() {
            return;
        }
        let w = self.doc.width as usize;
        let mut before = vec![0u8; clamped.w as usize * clamped.h as usize * 4];
        let mut after = vec![0u8; clamped.w as usize * clamped.h as usize * 4];
        let cur = &self.doc.layers[st.layer_idx].pixels;
        for ry in 0..clamped.h {
            for rx in 0..clamped.w {
                let sx = (clamped.x + rx as i32) as usize;
                let sy = (clamped.y + ry as i32) as usize;
                let si = (sy * w + sx) * 4;
                let di = (ry as usize * clamped.w as usize + rx as usize) * 4;
                before[di..di + 4].copy_from_slice(&st.before_full[si..si + 4]);
                after[di..di + 4].copy_from_slice(&cur[si..si + 4]);
            }
        }
        let layer_id = self.doc.layers[st.layer_idx].id;
        self.history
            .push_pixels(label, layer_id, clamped, before, after);
        self.status = format!(
            "{} — undo: {}",
            label,
            self.history.undo_label().unwrap_or("")
        );
    }

    /// Shared rect-diff commit: `before_full` is a full-layer snapshot taken
    /// before the edit; `rect` should cover all touched pixels (unclamped ok).
    fn push_rect_history(
        &mut self,
        layer_idx: usize,
        rect: IRect,
        before_full: &[u8],
        label: String,
    ) {
        let clamped = match rect.clamp(self.doc.width, self.doc.height) {
            Some(c) if !c.is_empty() => c,
            _ => return,
        };
        let w = self.doc.width as usize;
        let mut before = vec![0u8; clamped.w as usize * clamped.h as usize * 4];
        let mut after = vec![0u8; clamped.w as usize * clamped.h as usize * 4];
        let cur = &self.doc.layers[layer_idx].pixels;
        if before_full.len() != cur.len() {
            return;
        }
        for ry in 0..clamped.h {
            for rx in 0..clamped.w {
                let sx = (clamped.x + rx as i32) as usize;
                let sy = (clamped.y + ry as i32) as usize;
                let si = (sy * w + sx) * 4;
                let di = (ry as usize * clamped.w as usize + rx as usize) * 4;
                before[di..di + 4].copy_from_slice(&before_full[si..si + 4]);
                after[di..di + 4].copy_from_slice(&cur[si..si + 4]);
            }
        }
        let layer_id = self.doc.layers[layer_idx].id;
        if self
            .history
            .push_pixels(label.clone(), layer_id, clamped, before, after)
        {
            self.status = format!(
                "{} — undo: {}",
                label,
                self.history.undo_label().unwrap_or("")
            );
        } else {
            self.status = format!("{label}: no visible change (outside canvas?).");
        }
    }

    /// Normalize a shape/select drag into an integer rect. With `square`,
    /// the rect is constrained to a square extending from the anchor.
    pub(crate) fn normalize_drag(a: (f32, f32), b: (f32, f32), square: bool) -> IRect {
        let (mut x0, mut y0) = (a.0, a.1);
        let (mut x1, mut y1) = (b.0, b.1);
        if square {
            let dx = x1 - x0;
            let dy = y1 - y0;
            let side = dx.abs().max(dy.abs());
            // Extend from the anchor along the drag direction.
            x1 = x0 + side * if dx >= 0.0 { 1.0 } else { -1.0 };
            y1 = y0 + side * if dy >= 0.0 { 1.0 } else { -1.0 };
        }
        if x1 < x0 {
            std::mem::swap(&mut x0, &mut x1);
        }
        if y1 < y0 {
            std::mem::swap(&mut y0, &mut y1);
        }
        IRect::new(
            x0.floor() as i32,
            y0.floor() as i32,
            (x1.ceil() - x0.floor()).max(0.0) as u32,
            (y1.ceil() - y0.floor()).max(0.0) as u32,
        )
    }

    fn layer_editable(&mut self) -> Option<usize> {
        if self.doc.layers.is_empty() {
            return None;
        }
        if !self.doc.active_layer().visible {
            self.status = "Active layer is hidden — unhide it to paint.".into();
            return None;
        }
        Some(self.doc.active)
    }

    // ---------------- shapes ----------------

    fn commit_shape(&mut self, draft: ShapeDraft, square: bool) {
        let Some(layer_idx) = self.layer_editable() else {
            return;
        };
        let kind = match draft.tool {
            Tool::Line => crate::brush::ShapeKind::Line,
            Tool::Rectangle => crate::brush::ShapeKind::Rectangle,
            Tool::Ellipse => crate::brush::ShapeKind::Ellipse,
            _ => return,
        };
        let cfg = self.brush.sanitized();
        let color = self.fg;
        let fill = self.shape_fill;
        let (w, h) = (self.doc.width, self.doc.height);
        let before_full = self.doc.layers[layer_idx].pixels.clone();
        let bounds = crate::brush::rasterize_shape(
            &mut self.doc.layers[layer_idx].pixels,
            w,
            h,
            kind,
            draft.start,
            draft.end,
            square,
            fill,
            &cfg,
            color,
        );
        self.doc.touch_layer(layer_idx);
        self.mark_composite_dirty();
        match bounds {
            Some(b) => {
                let label = match draft.tool {
                    Tool::Line => "Line",
                    Tool::Rectangle => "Rectangle",
                    _ => "Ellipse",
                };
                self.push_rect_history(layer_idx, b, &before_full, label.into());
            }
            None => {
                self.status = "Shape has no area — drag a larger shape.".into();
            }
        }
    }

    fn finish_rect_select(&mut self, a: (f32, f32), b: (f32, f32)) {
        let r = Self::normalize_drag(a, b, false);
        if r.w < 2 || r.h < 2 {
            self.selection = None;
            self.status = "Selection cleared.".into();
            return;
        }
        let Some(c) = r.clamp(self.doc.width, self.doc.height) else {
            self.selection = None;
            self.status = "Selection is outside the canvas.".into();
            return;
        };
        let sel = match self.select_shape {
            SelectionShape::Ellipse => Selection::ellipse(c),
            _ => Some(Selection::rect(c)),
        };
        match sel {
            Some(s) => {
                self.selection = Some(s);
                self.status = format!(
                    "Selected {}x{} {} — Del clears, Ctrl+C copies.",
                    c.w,
                    c.h,
                    self.select_shape.name()
                );
            }
            None => {
                self.selection = None;
                self.status = "Selection too small.".into();
            }
        }
    }

    fn finish_poly_select(&mut self, shape: SelectionShape, points: &[(f32, f32)]) {
        let pts: Vec<(f32, f32)> = if shape == SelectionShape::Smooth {
            Selection::smooth_curve(points)
        } else {
            points.to_vec()
        };
        match Selection::polygon(shape, &pts, self.doc.width, self.doc.height) {
            Some(s) => {
                let (w, h) = (s.bounds.w, s.bounds.h);
                self.selection = Some(s);
                self.status = format!(
                    "Selected {}x{} {} — Del clears, Ctrl+C copies.",
                    w,
                    h,
                    shape.name()
                );
            }
            None => {
                self.selection = None;
                self.status = "Selection too small — draw a larger loop.".into();
            }
        }
    }

    fn close_poly_points(&mut self) {
        if self.poly_points.len() >= 3 {
            let pts = std::mem::take(&mut self.poly_points);
            let shape = self.select_shape;
            self.finish_poly_select(shape, &pts);
        } else {
            self.poly_points.clear();
            self.status = "Polygon cancelled (need 3+ points).".into();
        }
    }

    fn apply_crop(&mut self) {
        let Some(r) = self.crop_rect else {
            self.status = "Drag a crop rect on the canvas first.".into();
            return;
        };
        match self.history.transact("Crop", &mut self.doc, |d| d.crop(&r)) {
            Ok(()) => {
                self.texture = None;
                self.mark_composite_dirty();
                self.crop_rect = None;
                self.crop_anchor = None;
                self.pan = Vec2::ZERO;
                self.fit_requested = true;
                self.selection = None;
                self.status = format!("Cropped to {}x{}.", self.doc.width, self.doc.height);
            }
            Err(e) => self.status = e.to_string(),
        }
    }

    // ---------------- selection & clipboard ----------------

    fn delete_selection(&mut self) {
        let Some(sel) = self.selection.clone() else {
            return;
        };
        let idx = self.doc.active;
        let before_full = self.doc.layers[idx].pixels.clone();
        match sel.mask {
            None => {
                let zeros = vec![0u8; sel.bounds.w as usize * sel.bounds.h as usize * 4];
                if self.doc.put_rect(idx, &sel.bounds, &zeros).is_err() {
                    return;
                }
            }
            Some(_) => {
                // Read-modify-write over the bounds with the mask applied.
                let (rc, mut data) = match self.doc.get_rect(idx, &sel.bounds) {
                    Ok(v) => v,
                    Err(_) => return,
                };
                let mask = sel.mask.as_ref().unwrap();
                for (i, px) in data.chunks_exact_mut(4).enumerate() {
                    if mask.get(i).copied().unwrap_or(0) > 0 {
                        px.copy_from_slice(&[0, 0, 0, 0]);
                    }
                }
                if self.doc.put_rect(idx, &rc, &data).is_err() {
                    return;
                }
            }
        }
        self.push_rect_history(idx, sel.bounds, &before_full, "Delete".into());
    }

    fn copy_selection(&mut self, cut: bool) {
        let Some(sel) = self.selection.clone() else {
            self.status = "Nothing selected.".into();
            return;
        };
        let data = sel.extract(&self.doc.layers[self.doc.active].pixels, self.doc.width);
        self.clipboard = Some(Clipboard {
            w: sel.bounds.w,
            h: sel.bounds.h,
            pixels: data,
        });
        if cut {
            self.delete_selection();
            self.status = format!("Cut {}x{}.", sel.bounds.w, sel.bounds.h);
        } else {
            self.status = format!("Copied {}x{}.", sel.bounds.w, sel.bounds.h);
        }
    }

    fn paste_clipboard(&mut self) {
        let Some(cb) = self.clipboard.clone() else {
            self.status = "Clipboard is empty.".into();
            return;
        };
        let before = self.doc.clone();
        let id = self.doc.add_layer(Some("Pasted".into()));
        let idx = self.doc.find_layer(id).unwrap_or(self.doc.active);
        // Center on canvas (or on current selection center).
        let (px, py) = match &self.selection {
            Some(r) => (
                r.bounds.x + r.bounds.w as i32 / 2 - cb.w as i32 / 2,
                r.bounds.y + r.bounds.h as i32 / 2 - cb.h as i32 / 2,
            ),
            None => (
                self.doc.width as i32 / 2 - cb.w as i32 / 2,
                self.doc.height as i32 / 2 - cb.h as i32 / 2,
            ),
        };
        blit_copy(
            &mut self.doc.layers[idx].pixels,
            self.doc.width,
            self.doc.height,
            &cb.pixels,
            cb.w,
            cb.h,
            px,
            py,
        );
        self.doc.touch_layer(idx);
        let after = self.doc.clone();
        self.history.push_structure("Paste", &before, &after);
        // Select the pasted region and switch to Move for placement.
        let pasted = IRect::new(px, py, cb.w, cb.h);
        self.selection = pasted
            .clamp(self.doc.width, self.doc.height)
            .map(Selection::rect);
        self.tool = Tool::Move;
        self.mark_composite_dirty();
        self.status = "Pasted — drag with Move to place, Esc to drop selection.".into();
    }

    // ---------------- brush tips ----------------

    fn import_brush_tip(&mut self) {
        let Some(path) = crate::platform::pick_brush_tip() else {
            return;
        };
        if std::fs::metadata(&path)
            .map(|m| m.len())
            .unwrap_or(u64::MAX)
            > 8 * 1024 * 1024
        {
            self.error = Some("Tip file is too large (8MB max).".into());
            return;
        }
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                self.error = Some(format!("Cannot read tip file: {e}"));
                return;
            }
        };
        let img = match image::load_from_memory(&bytes) {
            Ok(i) => i.to_rgba8(),
            Err(e) => {
                self.error = Some(format!("Cannot decode tip image: {e}"));
                return;
            }
        };
        let (w, h) = image::GenericImageView::dimensions(&img);
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "Tip".into());
        match BrushTip::from_rgba(name.clone(), w, h, &img.into_raw()) {
            Some(tip) => {
                // Persist the ORIGINAL bytes so reloads decode identically.
                let dir = crate::platform::tips_dir();
                let _ = std::fs::create_dir_all(&dir);
                let ext = path
                    .extension()
                    .map(|e| e.to_string_lossy().to_string())
                    .unwrap_or_else(|| "png".into());
                let mut dest = dir.join(format!("{name}.{ext}"));
                let mut n = 1;
                while dest.exists() {
                    n += 1;
                    dest = dir.join(format!("{name}-{n}.{ext}"));
                }
                if std::fs::write(&dest, &bytes).is_err() {
                    self.error = Some("Tip loaded but could not be saved.".into());
                }
                self.brush.tip = Some(tip.clone());
                if self.tips.len() < 64 {
                    self.tips.push(tip);
                }
                self.tip_tex = None;
                self.active_preset = None;
                self.status = format!(
                    "Tip '{name}' imported — stamps with the current brush size. PNG stamps from free tip sets work the same way."
                );
            }
            None => {
                self.error = Some(
                    "Image has no usable mask (fully blank). Try a stamp with transparency or dark art on light background.".into(),
                );
            }
        }
    }

    fn delete_tip(&mut self, name: &str) {
        self.tips.retain(|t| t.name != name);
        // Remove persisted source files with the same stem.
        let dir = crate::platform::tips_dir();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.filter_map(|e| e.ok()) {
                let p = e.path();
                if p.file_stem()
                    .map(|s| s.to_string_lossy() == name)
                    .unwrap_or(false)
                {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
        if self.brush.tip.as_ref().map(|t| t.name.as_str()) == Some(name) {
            self.brush.tip = None;
        }
        self.tip_tex = None;
        self.status = format!("Tip '{name}' deleted.");
    }

    fn import_brush_bundle(&mut self) {
        let Some(path) = crate::platform::pick_brush_bundle() else {
            return;
        };
        match crate::formats::load_brush_bundle(&path) {
            Ok(b) => {
                self.tool = match b.preset.tool {
                    BrushTool::Brush => Tool::Brush,
                    BrushTool::Pencil => Tool::Pencil,
                    BrushTool::Eraser => Tool::Eraser,
                };
                let name = b.preset.name.clone();
                self.brush = b.preset.config.clone();
                self.brush.color = self.fg;
                self.active_preset = Some(name);
                self.tip_tex = None;
                self.status = b.report;
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    fn export_brush_bundle(&mut self) {
        let Some(mut path) = crate::platform::pick_save_brush_bundle() else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension("cfbrush");
        }
        let tool = self.tool.brush_tool().unwrap_or(BrushTool::Brush);
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "Brush".into());
        match crate::formats::save_brush_bundle(&name, tool, &self.brush, &path) {
            Ok(()) => self.status = format!("Brush bundle saved: {}", path.display()),
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    // ---------------- move ----------------

    fn begin_move(&mut self, canvas: (f32, f32)) {
        let Some(idx) = self.layer_editable() else {
            return;
        };
        // Moving a selection only when the press starts inside it.
        let sel = match self.selection.clone() {
            Some(s) => {
                let (cx, cy) = (canvas.0 as i32, canvas.1 as i32);
                if s.covers(cx, cy) {
                    let data = s.extract(&self.doc.layers[idx].pixels, self.doc.width);
                    Some((s, data))
                } else {
                    None
                }
            }
            None => None,
        };
        let before_full = self.doc.layers[idx].pixels.clone();
        if let Some((origin, data)) = sel {
            // Cut the (possibly masked) selection now; drag shows it floating.
            clear_masked(&mut self.doc.layers[idx].pixels, self.doc.width, &origin);
            self.doc.touch_layer(idx);
            self.mark_display_rect(origin.bounds);
            self.move_op = Some(MoveOp {
                layer_idx: idx,
                before_full,
                sel_origin: Some(origin),
                sel_pixels: Some(data),
                start_canvas: canvas,
                dx: 0.0,
                dy: 0.0,
            });
        } else {
            self.move_op = Some(MoveOp {
                layer_idx: idx,
                before_full,
                sel_origin: None,
                sel_pixels: None,
                start_canvas: canvas,
                dx: 0.0,
                dy: 0.0,
            });
        }
    }

    fn update_move(&mut self, canvas: (f32, f32)) {
        let (idx, dx, dy, origin, sel) = match &self.move_op {
            Some(op) => (
                op.layer_idx,
                canvas.0 - op.start_canvas.0,
                canvas.1 - op.start_canvas.1,
                op.sel_origin.clone(),
                op.sel_pixels.clone(),
            ),
            None => return,
        };
        if let Some(op) = &mut self.move_op {
            op.dx = dx;
            op.dy = dy;
        }
        let dx = dx.round() as i32;
        let dy = dy.round() as i32;
        let w = self.doc.width;
        let h = self.doc.height;
        // Restore then re-apply at the new offset (single memcpy + blit).
        let before = self.move_op.as_ref().unwrap().before_full.clone();
        let layer = &mut self.doc.layers[idx];
        layer.pixels.copy_from_slice(&before);
        match (&origin, sel) {
            (Some(o), Some(px)) => {
                clear_masked(&mut self.doc.layers[idx].pixels, w, o);
                let mask = o.mask.as_deref();
                blit_masked(
                    &mut self.doc.layers[idx].pixels,
                    w,
                    h,
                    &px,
                    o.bounds.w,
                    o.bounds.h,
                    mask,
                    o.bounds.x + dx,
                    o.bounds.y + dy,
                );
            }
            _ => {
                let mut shifted = vec![0u8; before.len()];
                let stride = w as usize;
                for y in 0..h as i32 {
                    for x in 0..w as i32 {
                        let sx = x - dx;
                        let sy = y - dy;
                        if sx >= 0 && sy >= 0 && sx < w as i32 && sy < h as i32 {
                            let s = (sy as usize * stride + sx as usize) * 4;
                            let d = (y as usize * stride + x as usize) * 4;
                            shifted[d..d + 4].copy_from_slice(&before[s..s + 4]);
                        }
                    }
                }
                self.doc.layers[idx].pixels.copy_from_slice(&shifted);
            }
        }
        self.doc.touch_layer(idx);
        match &origin {
            Some(o) => {
                let moved = IRect::new(o.bounds.x + dx, o.bounds.y + dy, o.bounds.w, o.bounds.h);
                self.mark_display_rect(o.bounds.union(&moved));
            }
            None => self.mark_composite_dirty(),
        }
    }

    fn end_move(&mut self) {
        let op = match self.move_op.take() {
            Some(o) => o,
            None => return,
        };
        let dx = op.dx.round() as i32;
        let dy = op.dy.round() as i32;
        if dx == 0 && dy == 0 {
            // No-op: restore (already identical) without history.
            self.doc.layers[op.layer_idx]
                .pixels
                .copy_from_slice(&op.before_full);
            self.mark_composite_dirty();
            return;
        }
        match op.sel_origin {
            Some(o) => {
                let moved = o.shifted(dx, dy);
                let union = o.bounds.union(&moved.bounds);
                self.push_rect_history(op.layer_idx, union, &op.before_full, "Move".into());
                match moved.clamp_to_canvas(self.doc.width, self.doc.height) {
                    Some(s) => {
                        self.selection = Some(s);
                        self.status = format!(
                            "Moved to {},{} — undo: {}",
                            moved.bounds.x,
                            moved.bounds.y,
                            self.history.undo_label().unwrap_or("")
                        );
                    }
                    None => {
                        self.selection = None;
                        self.status = "Moved off-canvas — selection dropped.".into();
                    }
                }
            }
            None => {
                let full = IRect::new(0, 0, self.doc.width, self.doc.height);
                self.push_rect_history(op.layer_idx, full, &op.before_full, "Move layer".into());
            }
        }
    }

    fn cancel_move(&mut self) {
        if let Some(op) = self.move_op.take() {
            if op.layer_idx < self.doc.layers.len() {
                self.doc.layers[op.layer_idx]
                    .pixels
                    .copy_from_slice(&op.before_full);
                self.doc.touch_layer(op.layer_idx);
                self.mark_composite_dirty();
            }
        }
    }

    fn do_new_document(&mut self, ctx: &egui::Context) {
        let w = self.new_w.clamp(1, 16384);
        let h = self.new_h.clamp(1, 16384);
        let doc = if self.new_bg_white {
            Document::new_with_background(w, h, [255, 255, 255]).unwrap()
        } else {
            Document::new(w, h).unwrap()
        };
        self.doc = doc;
        self.history.clear();
        self.texture = None;
        self.display_dirty = true;
        self.current_path = None;
        self.zoom = 0.5;
        self.pan = Vec2::ZERO;
        self.fit_requested = true;
        self.show_new_doc = false;
        self.status = format!("New document {w}x{h}");
        self.refresh_display(ctx);
    }

    fn do_save(&mut self) -> Result<(), ForgeError> {
        let path = match &self.current_path {
            Some(p) => p.clone(),
            None => match crate::platform::pick_save_project() {
                Some(p) => {
                    let p = ensure_ext(p, "cfp");
                    self.current_path = Some(p.clone());
                    p
                }
                None => return Err(ForgeError::Cancelled),
            },
        };
        crate::formats::save_native(&self.doc, &path)?;
        self.doc.mark_saved();
        self.push_recent(path.to_string_lossy().to_string());
        self.status = format!("Saved {}", path.display());
        Ok(())
    }

    fn do_save_as(&mut self) -> Result<(), ForgeError> {
        match crate::platform::pick_save_project() {
            Some(p) => {
                let p = ensure_ext(p, "cfp");
                crate::formats::save_native(&self.doc, &p)?;
                self.current_path = Some(p.clone());
                self.doc.mark_saved();
                self.push_recent(p.to_string_lossy().to_string());
                self.status = format!("Saved {}", p.display());
                Ok(())
            }
            None => Err(ForgeError::Cancelled),
        }
    }

    fn do_open(&mut self, ctx: &egui::Context) -> Result<(), ForgeError> {
        let Some(p) = crate::platform::pick_open_image() else {
            return Err(ForgeError::Cancelled);
        };
        self.open_path(&p, ctx)?;
        Ok(())
    }

    fn open_path(&mut self, p: &std::path::Path, ctx: &egui::Context) -> Result<(), ForgeError> {
        let ext = p
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let doc = if ext == "cfp" {
            crate::formats::load_native(p)?
        } else {
            crate::formats::import_image(p)?
        };
        self.doc = doc;
        self.history.clear();
        self.texture = None;
        self.display_dirty = true;
        self.current_path = if ext == "cfp" {
            Some(p.to_path_buf())
        } else {
            None
        };
        self.pan = Vec2::ZERO;
        self.fit_requested = true;
        self.push_recent(p.to_string_lossy().to_string());
        self.status = format!("Opened {}", p.display());
        self.refresh_display(ctx);
        Ok(())
    }

    fn push_recent(&mut self, s: String) {
        self.recent.retain(|x| x != &s);
        self.recent.insert(0, s);
        self.recent.truncate(10);
        save_recent(&self.recent);
    }

    fn autosave_tick(&mut self) {
        if !self.doc.dirty {
            return;
        }
        if self.last_autosave.elapsed() < self.autosave_interval {
            return;
        }
        self.last_autosave = Instant::now();
        let path = crate::platform::recovery_file();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match crate::formats::save_native(&self.doc, &path) {
            Ok(()) => {
                self.status = format!("Autosaved recovery snapshot ({}).", path.display());
            }
            Err(e) => {
                log::warn!("autosave failed: {e}");
            }
        }
    }

    fn undo(&mut self) {
        match self.history.undo(&mut self.doc) {
            Ok(label) => {
                self.texture = None;
                self.display_dirty = true;
                self.status = format!("Undo: {label}");
            }
            Err(e) => self.status = e.to_string(),
        }
    }

    fn redo(&mut self) {
        match self.history.redo(&mut self.doc) {
            Ok(label) => {
                self.texture = None;
                self.display_dirty = true;
                self.status = format!("Redo: {label}");
            }
            Err(e) => self.status = e.to_string(),
        }
    }
}

/// Checker cell size in canvas pixels for the display composite.
const CHECKER_CELL: u32 = 16;

/// Checkerboard background tone for a canvas pixel.
fn checker_bg(x: u32, y: u32) -> u8 {
    let check = ((x / CHECKER_CELL + y / CHECKER_CELL) % 2 == 1) as u8;
    40 + check * 12
}

/// Exponential moving average for perf readouts.
fn ema(prev: f32, sample: f32) -> f32 {
    if prev <= 0.0 {
        sample
    } else {
        prev * 0.85 + sample * 0.15
    }
}

/// Bake checkerboard under straight-alpha `raw` pixels (rect-sized row-major,
/// positioned at `rect` in canvas space). Output is opaque display pixels.
fn bake_patch(raw: &[u8], rect: &IRect) -> Vec<u8> {
    let mut out = vec![255u8; raw.len()];
    for ry in 0..rect.h {
        for rx in 0..rect.w {
            let x = (rect.x + rx as i32) as u32;
            let y = (rect.y + ry as i32) as u32;
            let bg = checker_bg(x, y);
            let si = (ry as usize * rect.w as usize + rx as usize) * 4;
            let a = raw[si + 3] as f32 / 255.0;
            out[si] = (raw[si] as f32 * a + bg as f32 * (1.0 - a)).round() as u8;
            out[si + 1] = (raw[si + 1] as f32 * a + bg as f32 * (1.0 - a)).round() as u8;
            out[si + 2] = (raw[si + 2] as f32 * a + bg as f32 * (1.0 - a)).round() as u8;
            out[si + 3] = 255;
        }
    }
    out
}

/// Blend a straight-alpha composite over a dark checkerboard for display.
/// Output is opaque and exactly canvas-sized.
pub(crate) fn composite_over_checker(comp: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![255u8; w as usize * h as usize * 4];
    for y in 0..h {
        for x in 0..w {
            let i = (y as usize * w as usize + x as usize) * 4;
            let check = ((x / CHECKER_CELL + y / CHECKER_CELL) % 2 == 1) as u8;
            let bg = 40 + check * 12;
            let a = comp[i + 3] as f32 / 255.0;
            out[i] = (comp[i] as f32 * a + bg as f32 * (1.0 - a)).round() as u8;
            out[i + 1] = (comp[i + 1] as f32 * a + bg as f32 * (1.0 - a)).round() as u8;
            out[i + 2] = (comp[i + 2] as f32 * a + bg as f32 * (1.0 - a)).round() as u8;
            out[i + 3] = 255;
        }
    }
    out
}

/// Screen (physical UI points) → canvas pixels for a given image rect + zoom.
fn to_canvas(img: egui::Rect, zoom: f32, p: egui::Pos2) -> (f32, f32) {
    ((p.x - img.min.x) / zoom, (p.y - img.min.y) / zoom)
}

/// Clear a (possibly masked) selection in place.
fn clear_masked(pixels: &mut [u8], canvas_w: u32, sel: &Selection) {
    let b = &sel.bounds;
    match &sel.mask {
        None => {
            for ry in 0..b.h {
                for rx in 0..b.w {
                    let i = (((b.y + ry as i32) as usize) * canvas_w as usize
                        + (b.x + rx as i32) as usize)
                        * 4;
                    pixels[i..i + 4].copy_from_slice(&[0, 0, 0, 0]);
                }
            }
        }
        Some(m) => {
            for ry in 0..b.h {
                for rx in 0..b.w {
                    if m[(ry * b.w + rx) as usize] == 0 {
                        continue;
                    }
                    let i = (((b.y + ry as i32) as usize) * canvas_w as usize
                        + (b.x + rx as i32) as usize)
                        * 4;
                    pixels[i..i + 4].copy_from_slice(&[0, 0, 0, 0]);
                }
            }
        }
    }
}

/// Copy masked bounds-sized pixels to a canvas offset (only mask>0 texels).
/// `mask=None` copies everything (rect fast path).
fn blit_masked(
    dst: &mut [u8],
    dw: u32,
    dh: u32,
    src: &[u8],
    sw: u32,
    sh: u32,
    mask: Option<&[u8]>,
    dx: i32,
    dy: i32,
) {
    for sy in 0..sh as i32 {
        let y = dy + sy;
        if y < 0 || y >= dh as i32 {
            continue;
        }
        for sx in 0..sw as i32 {
            let x = dx + sx;
            if x < 0 || x >= dw as i32 {
                continue;
            }
            let mi = (sy as usize * sw as usize + sx as usize) as usize;
            if let Some(m) = mask {
                if m.get(mi).copied().unwrap_or(0) == 0 {
                    continue;
                }
            }
            let s = mi * 4;
            let d = (y as usize * dw as usize + x as usize) * 4;
            if s + 4 <= src.len() && d + 4 <= dst.len() {
                dst[d..d + 4].copy_from_slice(&src[s..s + 4]);
            }
        }
    }
}

/// Direct (opaque-copy) blit of an RGBA buffer onto a layer, clipped.
pub(crate) fn blit_copy(
    dst: &mut [u8],
    dw: u32,
    dh: u32,
    src: &[u8],
    sw: u32,
    sh: u32,
    dx: i32,
    dy: i32,
) {
    for sy in 0..sh as i32 {
        let y = dy + sy;
        if y < 0 || y >= dh as i32 {
            continue;
        }
        for sx in 0..sw as i32 {
            let x = dx + sx;
            if x < 0 || x >= dw as i32 {
                continue;
            }
            let s = (sy as usize * sw as usize + sx as usize) * 4;
            let d = (y as usize * dw as usize + x as usize) * 4;
            if s + 4 <= src.len() && d + 4 <= dst.len() {
                dst[d..d + 4].copy_from_slice(&src[s..s + 4]);
            }
        }
    }
}

/// Paint marching ants along a point loop (black + white dashed, animated).
/// `closed` connects the last point back to the first.
fn paint_marching_polyline(painter: &egui::Painter, pts: &[egui::Pos2], closed: bool, phase: f32) {
    if pts.len() < 2 {
        return;
    }
    for (color, off) in [(Color32::BLACK, 0.0), (Color32::WHITE, 7.0)] {
        dashed_polyline(painter, pts, closed, color, 7.0, 7.0, phase + off);
    }
}

fn dashed_polyline(
    painter: &egui::Painter,
    pts: &[egui::Pos2],
    closed: bool,
    color: Color32,
    dash: f32,
    gap: f32,
    phase: f32,
) {
    let period = dash + gap;
    let mut cursor = phase % period;
    if cursor < 0.0 {
        cursor += period;
    }
    // Dash pattern runs continuously across vertices: `cursor` is how far
    // into the current dash/gap cycle the edge starts.
    let n = pts.len();
    let segs = n - 1 + if closed { 1 } else { 0 };
    for i in 0..segs {
        let (a, b) = (pts[i % n], pts[(i + 1) % n]);
        let len = a.distance(b);
        if len <= 0.0 {
            continue;
        }
        let dir = (b - a) / len;
        let mut t = -cursor;
        while t < len {
            let s = t.max(0.0);
            let e = (t + dash).min(len);
            if e > s {
                painter.line_segment([a + dir * s, a + dir * e], egui::Stroke::new(1.5, color));
            }
            t += period;
        }
        cursor = (cursor + len) % period;
    }
}

/// 40px SVG tool button. Returns true when clicked.
fn icon_tool_button(ui: &mut egui::Ui, tool: Tool, selected: bool) -> bool {
    let size = Vec2::splat(40.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let resp = resp.on_hover_text(format!("{} — click to select", tool.name()));
    let painter = ui.painter_at(rect);
    if selected {
        painter.rect_filled(rect, 8.0, Color32::from_rgb(0, 140, 210));
    } else if resp.hovered() {
        painter.rect_filled(rect, 8.0, Color32::from_gray(52));
    }
    let tint = if selected || resp.hovered() {
        Color32::WHITE
    } else {
        Color32::from_gray(175)
    };
    let icon_rect = egui::Rect::from_center_size(rect.center(), Vec2::splat(22.0));
    egui::Image::new(tool.icon())
        .fit_to_exact_size(Vec2::splat(22.0))
        .tint(tint)
        .paint_at(ui, icon_rect);
    resp.clicked()
}

fn ensure_ext(mut p: PathBuf, ext: &str) -> PathBuf {
    if p.extension().is_none() {
        p.set_extension(ext);
    }
    p
}

fn load_recent() -> Vec<String> {
    let path = crate::platform::recent_file();
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_recent(recent: &[String]) {
    let path = crate::platform::recent_file();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(s) = serde_json::to_string_pretty(recent) {
        let _ = std::fs::write(path, s);
    }
}

/// Load persisted brush tips (original import bytes, max 64 files / 8MB each).
fn load_tips() -> Vec<BrushTip> {
    let dir = crate::platform::tips_dir();
    let mut tips = Vec::new();
    let entries = std::fs::read_dir(&dir).ok();
    if entries.is_none() {
        return tips;
    }
    let mut names: Vec<_> = entries
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    names.sort();
    for path in names.into_iter().take(64) {
        if std::fs::metadata(&path)
            .map(|m| m.len())
            .unwrap_or(u64::MAX)
            > 8 * 1024 * 1024
        {
            continue;
        }
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(_) => continue,
        };
        let img = match image::load_from_memory(&bytes) {
            Ok(i) => i.to_rgba8(),
            Err(_) => continue,
        };
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "Tip".into());
        let (w, h) = image::GenericImageView::dimensions(&img);
        if let Some(tip) = BrushTip::from_rgba(name, w, h, &img.into_raw()) {
            tips.push(tip);
        }
    }
    tips
}

/// Signature of everything the stroke preview shows (color excluded on
/// purpose — the preview always uses the current FG).
fn brush_preview_sig(cfg: &BrushConfig) -> u64 {
    let mut h: u64 = 0xcbf29ce4842225;
    let mut mix = |w: u64| {
        h ^= w;
        h = h.wrapping_mul(0x100000001b3);
    };
    mix(cfg.size.to_bits() as u64);
    mix(cfg.opacity.to_bits() as u64);
    mix(cfg.hardness.to_bits() as u64);
    mix(cfg.spacing.to_bits() as u64);
    mix(cfg.jitter.to_bits() as u64);
    mix(cfg.edge_boost.to_bits() as u64);
    mix(cfg.pressure_size as u64);
    mix(cfg.pressure_opacity as u64);
    if let Some(t) = &cfg.tip {
        mix(t.w as u64);
        mix(t.h as u64);
        for chunk in t.alpha.chunks(64) {
            let mut w = 0u64;
            for &b in chunk {
                w = w.wrapping_mul(31).wrapping_add(b as u64);
            }
            mix(w);
        }
    }
    h
}

/// Render a 132x40 stroke preview: gentle arch with a 0→1→0 pressure ramp
/// so pressure taper (size + opacity) reads at a glance. Painted over a
/// faint checker with the given FG color (`eraser` carves instead).
fn render_brush_preview(cfg: &BrushConfig, fg: [u8; 4], eraser: bool) -> ColorImage {
    const W: u32 = 132;
    const H: u32 = 40;
    let mut px = vec![0u8; W as usize * H as usize * 4];
    for y in 0..H {
        for x in 0..W {
            let bg = if ((x / 5 + y / 5) % 2) == 0 { 46 } else { 58 };
            let i = (y as usize * W as usize + x as usize) * 4;
            px[i..i + 4].copy_from_slice(&[bg, bg, bg, 255]);
        }
    }
    let mut bcfg = cfg.sanitized();
    bcfg.color = fg;
    let n = 44;
    let mut prev: Option<((f32, f32), f32)> = None;
    for i in 0..=n {
        let t = i as f32 / n as f32;
        let x = 9.0 + t * (W as f32 - 18.0);
        let y = H as f32 * 0.52 + (t * std::f32::consts::PI).sin() * 9.0;
        let p = (t * std::f32::consts::PI).sin().powf(0.75).clamp(0.0, 1.0);
        if let Some(((ax, ay), ap)) = prev {
            for d in &crate::brush::build_dabs(BrushTool::Brush, &bcfg, ax, ay, ap, x, y, p) {
                let mut dd = *d;
                dd.eraser = eraser;
                crate::brush::apply_dab(&mut px, W, H, &dd, cfg.tip.as_ref());
            }
        }
        prev = Some(((x, y), p));
    }
    ColorImage::from_rgba_unmultiplied([W as usize, H as usize], &px)
}

/// Hue ring texture: angle = hue, radius across the ring = saturation.
fn hue_wheel_image(size: u32) -> ColorImage {
    use crate::common::hsv_to_rgb;
    let mut px = vec![0u8; size as usize * size as usize * 4];
    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 + 0.5) / size as f32 * 2.0 - 1.0;
            let dy = (y as f32 + 0.5) / size as f32 * 2.0 - 1.0;
            let r = (dx * dx + dy * dy).sqrt();
            let i = (y as usize * size as usize + x as usize) * 4;
            if (0.60..=1.0).contains(&r) {
                let mut hue = dy.atan2(dx).to_degrees();
                if hue < 0.0 {
                    hue += 360.0;
                }
                let sat = ((r - 0.60) / 0.40).clamp(0.0, 1.0);
                let [nr, ng, nb] = hsv_to_rgb(hue, sat, 1.0);
                px[i..i + 4].copy_from_slice(&[nr, ng, nb, 255]);
            }
        }
    }
    ColorImage::from_rgba_unmultiplied([size as usize, size as usize], &px)
}

/// Saturation/value square for a fixed hue.
fn sv_square_image(size: u32, hue: f32) -> ColorImage {
    use crate::common::hsv_to_rgb;
    let mut px = vec![0u8; size as usize * size as usize * 4];
    for y in 0..size {
        for x in 0..size {
            let s = x as f32 / (size - 1).max(1) as f32;
            let v = 1.0 - y as f32 / (size - 1).max(1) as f32;
            let [nr, ng, nb] = hsv_to_rgb(hue, s, v);
            let i = (y as usize * size as usize + x as usize) * 4;
            px[i..i + 4].copy_from_slice(&[nr, ng, nb, 255]);
        }
    }
    ColorImage::from_rgba_unmultiplied([size as usize, size as usize], &px)
}

/// Triangle vertices (hue top, white bottom-left, black bottom-right).
fn tri_verts(size: u32) -> (f32, f32, f32, f32, f32, f32) {
    let s = size as f32;
    (s * 0.5, s * 0.06, s * 0.06, s * 0.94, s * 0.94, s * 0.94)
}

/// Barycentric weights (hue, white, black) for a point, or None outside.
fn tri_bary(x: f32, y: f32, size: u32) -> Option<(f32, f32, f32)> {
    let (tx, ty, lx, ly, rx, ry) = tri_verts(size);
    let denom = (ly - ry) * (tx - rx) + (rx - lx) * (ty - ry);
    if denom.abs() < 1e-6 {
        return None;
    }
    // Weight of top(hue), then white, then black. Solved against (T,L,R).
    let wh = ((ly - ry) * (x - rx) + (rx - lx) * (y - ry)) / denom;
    let ww = ((ry - ty) * (x - rx) + (tx - rx) * (y - ry)) / denom;
    let wk = 1.0 - wh - ww;
    if wh >= -0.02 && ww >= -0.02 && wk >= -0.02 {
        Some((wh.clamp(0.0, 1.0), ww.clamp(0.0, 1.0), wk.clamp(0.0, 1.0)))
    } else {
        None
    }
}

/// Saturation/value triangle for a fixed hue (exact barycentric mix).
fn sv_triangle_image(size: u32, hue: f32) -> ColorImage {
    use crate::common::hsv_to_rgb;
    let hc = hsv_to_rgb(hue, 1.0, 1.0);
    let mut px = vec![0u8; size as usize * size as usize * 4];
    for y in 0..size {
        for x in 0..size {
            let i = (y as usize * size as usize + x as usize) * 4;
            match tri_bary(x as f32 + 0.5, y as f32 + 0.5, size) {
                Some((wh, ww, _)) => {
                    px[i] = (wh * hc[0] as f32 + ww * 255.0).round().clamp(0.0, 255.0) as u8;
                    px[i + 1] = (wh * hc[1] as f32 + ww * 255.0).round().clamp(0.0, 255.0) as u8;
                    px[i + 2] = (wh * hc[2] as f32 + ww * 255.0).round().clamp(0.0, 255.0) as u8;
                    px[i + 3] = 255;
                }
                None => {
                    px[i..i + 4].copy_from_slice(&[0, 0, 0, 0]);
                }
            }
        }
    }
    ColorImage::from_rgba_unmultiplied([size as usize, size as usize], &px)
}

/// Render a layer thumbnail (nearest, baked over mid gray for transparency).
fn layer_thumbnail(layer: &crate::document::Layer, full_w: u32, full_h: u32) -> ColorImage {
    let tw = 48u32;
    let th = ((full_h as f32 * tw as f32 / full_w as f32).round() as u32).clamp(1, 48);
    let mut px = Vec::with_capacity(tw as usize * th as usize * 4);
    for y in 0..th {
        for x in 0..tw {
            let sx = ((x as f32 * full_w as f32 / tw as f32) as u32).min(full_w - 1);
            let sy = ((y as f32 * full_h as f32 / th as f32) as u32).min(full_h - 1);
            let s = layer.pixel(full_w, sx, sy);
            let a = s[3] as f32 / 255.0;
            let bg = 70.0;
            px.push((s[0] as f32 * a + bg * (1.0 - a)).round() as u8);
            px.push((s[1] as f32 * a + bg * (1.0 - a)).round() as u8);
            px.push((s[2] as f32 * a + bg * (1.0 - a)).round() as u8);
            px.push(255);
        }
    }
    ColorImage::from_rgba_unmultiplied([tw as usize, th as usize], &px)
}

// ---------------------------------------------------------------------------
// eframe::App (0.36 API: ui instead of update)
// ---------------------------------------------------------------------------

impl eframe::App for CanvasForgeApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let frame_t0 = Instant::now();
        self.frame_count += 1;
        // Install the Windows pen hook (idempotent; enables real pressure).
        crate::platform_win::install_for_frame(frame);

        // Intercept window close when dirty — unless the user already
        // confirmed the exit (otherwise "Exit without saving" would be
        // re-cancelled every frame and the app could never close).
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        if close_requested
            && !self.exit_confirmed
            && self.doc.dirty
            && self.confirm_pending.is_none()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm_pending = Some("confirm_exit".into());
        }

        self.handle_shortcuts(&ctx);
        self.autosave_tick();
        self.refresh_display(&ctx);

        egui::Panel::top("menu").show(ui, |ui| {
            self.menu_bar(&ctx, ui);
        });

        egui::Panel::top("toolbar").show(ui, |ui| {
            self.tool_options_bar(ui);
        });

        egui::Panel::bottom("status").show(ui, |ui| {
            self.status_bar(ui);
        });

        egui::Panel::left("tools")
            .resizable(true)
            .default_size(150.0)
            .min_size(64.0)
            .show(ui, |ui| {
                self.left_toolbar(ui);
            });

        egui::Panel::right("right")
            .resizable(true)
            .default_size(264.0)
            .show(ui, |ui| {
                self.right_panels(&ctx, ui);
            });

        egui::CentralPanel::default().show(ui, |ui| {
            self.canvas_area(&ctx, ui);
        });

        self.dialogs(&ctx);

        if let Some(err) = self.error.clone() {
            egui::Panel::top("err").show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.colored_label(Color32::from_rgb(255, 120, 120), "!");
                    ui.label(err);
                    if ui.button("Dismiss").clicked() {
                        self.error = None;
                    }
                });
            });
        }

        if self.active_stroke.is_some()
            || self.move_op.is_some()
            || self.shape_draft.is_some()
            || self.select_draft.is_some()
        {
            ctx.request_repaint();
        }
        self.perf_frame_ms = ema(
            self.perf_frame_ms,
            frame_t0.elapsed().as_secs_f32() * 1000.0,
        );
    }
}

// ---------------------------------------------------------------------------
// UI pieces
// ---------------------------------------------------------------------------

impl CanvasForgeApp {
    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let typing = ctx.egui_wants_keyboard_input();
        let ctrl_held = ctx.input(|i| i.modifiers.ctrl || i.modifiers.command);
        ctx.input_mut(|i| {
            if typing || ctrl_held {
                return;
            }
            if i.key_pressed(egui::Key::B) {
                self.tool = Tool::Brush;
            }
            if i.key_pressed(egui::Key::P) {
                self.tool = Tool::Pencil;
            }
            if i.key_pressed(egui::Key::E) {
                self.tool = Tool::Eraser;
            }
            if i.key_pressed(egui::Key::I) {
                self.tool = Tool::Eyedropper;
            }
            if i.key_pressed(egui::Key::H) {
                self.tool = Tool::Hand;
            }
            if i.key_pressed(egui::Key::G) {
                self.tool = Tool::Fill;
            }
            if i.key_pressed(egui::Key::L) {
                self.tool = Tool::Line;
            }
            if i.key_pressed(egui::Key::U) {
                self.tool = Tool::Rectangle;
            }
            if i.key_pressed(egui::Key::O) {
                self.tool = Tool::Ellipse;
            }
            if i.key_pressed(egui::Key::M) {
                self.tool = Tool::RectSelect;
            }
            if i.key_pressed(egui::Key::V) {
                self.tool = Tool::Move;
            }
            if i.key_pressed(egui::Key::C) {
                self.tool = Tool::Crop;
            }
            if i.key_pressed(egui::Key::Enter) {
                // Close an in-progress polygon / smooth selection.
                if self.tool == Tool::RectSelect
                    && matches!(
                        self.select_shape,
                        SelectionShape::Polygon | SelectionShape::Smooth
                    )
                    && !self.poly_points.is_empty()
                {
                    self.close_poly_points();
                }
            }
            if i.key_pressed(egui::Key::X) {
                std::mem::swap(&mut self.fg, &mut self.bg);
                if self.tool.brush_tool().is_some() {
                    self.brush.color = self.fg;
                }
            }
        });
        let (ctrl, key_z, key_y, key_s, key_o, key_n, key_a, key_plus, key_minus, key_0) = ctx
            .input(|i| {
                (
                    i.modifiers.ctrl,
                    i.key_pressed(egui::Key::Z),
                    i.key_pressed(egui::Key::Y),
                    i.key_pressed(egui::Key::S),
                    i.key_pressed(egui::Key::O),
                    i.key_pressed(egui::Key::N),
                    i.key_pressed(egui::Key::A),
                    i.key_pressed(egui::Key::Plus) || i.key_pressed(egui::Key::Equals),
                    i.key_pressed(egui::Key::Minus),
                    i.key_pressed(egui::Key::Num0),
                )
            });
        let typing_now = ctx.egui_wants_keyboard_input();
        if ctrl && key_z && !typing_now {
            if ctx.input(|i| i.modifiers.shift) {
                self.redo();
            } else {
                self.undo();
            }
        }
        if ctrl && key_y && !typing_now {
            self.redo();
        }
        if ctrl && key_s && !typing_now {
            let shift = ctx.input(|i| i.modifiers.shift);
            let r = if shift {
                self.do_save_as()
            } else {
                self.do_save()
            };
            if let Err(e) = r {
                if !matches!(e, ForgeError::Cancelled) {
                    self.error = Some(e.to_string());
                }
            } else {
                let _ = std::fs::remove_file(crate::platform::recovery_file());
            }
        }
        if ctrl && key_o && !typing_now {
            let ctx2 = ctx.clone();
            if let Err(e) = self.do_open(&ctx2) {
                if !matches!(e, ForgeError::Cancelled) {
                    self.error = Some(e.to_string());
                }
            }
        }
        if ctrl && key_n && !typing_now {
            self.show_new_doc = true;
        }
        if ctrl && key_a && !typing_now {
            self.selection = Some(Selection::rect(IRect::new(
                0,
                0,
                self.doc.width,
                self.doc.height,
            )));
            self.status = "Selected all.".into();
        }
        if ctrl && (key_plus || key_minus || key_0) {
            if key_0 {
                self.zoom = 1.0;
                self.pan = Vec2::ZERO;
            } else if key_plus {
                self.zoom = (self.zoom * 1.2).clamp(0.05, 16.0);
            } else {
                self.zoom = (self.zoom / 1.2).clamp(0.05, 16.0);
            }
        }
        let (lb, rb) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::OpenBracket),
                i.key_pressed(egui::Key::CloseBracket),
            )
        });
        if lb && !typing_now {
            self.brush.size = (self.brush.size - 4.0).clamp(0.5, 500.0);
            self.active_preset = None;
        }
        if rb && !typing_now {
            self.brush.size = (self.brush.size + 4.0).clamp(0.5, 500.0);
            self.active_preset = None;
        }
        // Selection & clipboard keys.
        let (esc, del, key_c, key_x, key_v) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Escape),
                i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace),
                i.key_pressed(egui::Key::C),
                i.key_pressed(egui::Key::X),
                i.key_pressed(egui::Key::V),
            )
        });
        if esc {
            self.cancel_move();
            self.shape_draft = None;
            self.select_draft = None;
            self.lasso_path.clear();
            self.poly_points.clear();
            self.crop_anchor = None;
            if self.selection.take().is_some() {
                self.status = "Selection cleared.".into();
            }
        }
        if del && !typing_now && self.move_op.is_none() {
            self.delete_selection();
        }
        if ctrl && key_c && !typing_now {
            self.copy_selection(false);
        }
        if ctrl && key_x && !typing_now {
            self.copy_selection(true);
        }
        if ctrl && key_v && !typing_now {
            self.paste_clipboard();
        }
    }

    fn menu_bar(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.button("New…  (Ctrl+N)").clicked() {
                    self.show_new_doc = true;
                }
                if ui.button("Open…  (Ctrl+O)").clicked() {
                    if let Err(e) = self.do_open(ctx) {
                        if !matches!(e, ForgeError::Cancelled) {
                            self.error = Some(e.to_string());
                        }
                    }
                }
                if ui.button("Save  (Ctrl+S)").clicked() {
                    match self.do_save() {
                        Ok(()) => {
                            let _ = std::fs::remove_file(crate::platform::recovery_file());
                        }
                        Err(e) => {
                            if !matches!(e, ForgeError::Cancelled) {
                                self.error = Some(e.to_string());
                            }
                        }
                    }
                }
                if ui.button("Save As…  (Ctrl+Shift+S)").clicked() {
                    if let Err(e) = self.do_save_as() {
                        if !matches!(e, ForgeError::Cancelled) {
                            self.error = Some(e.to_string());
                        }
                    }
                }
                ui.separator();
                if ui.button("Export PNG…").clicked() {
                    if let Some(p) = crate::platform::pick_export_png() {
                        let p = ensure_ext(p, "png");
                        match crate::formats::export_png(&self.doc, &p) {
                            Ok(()) => self.status = format!("Exported {}", p.display()),
                            Err(e) => self.error = Some(e.to_string()),
                        }
                    }
                }
                if ui.button("Export JPEG…").clicked() {
                    if let Some(p) = crate::platform::pick_export_jpeg() {
                        let p = ensure_ext(p, "jpg");
                        match crate::formats::export_jpeg(&self.doc, &p, 90) {
                            Ok(()) => self.status = format!("Exported {}", p.display()),
                            Err(e) => self.error = Some(e.to_string()),
                        }
                    }
                }
                ui.separator();
                if ui.button("Open Recovery Snapshot").clicked() {
                    let rec = crate::platform::recovery_file();
                    match crate::formats::load_native(&rec) {
                        Ok(d) => {
                            self.doc = d;
                            self.history.clear();
                            self.texture = None;
                            self.display_dirty = true;
                            self.status = "Recovered autosave snapshot.".into();
                        }
                        Err(e) => self.error = Some(format!("No usable recovery: {e}")),
                    }
                }
                ui.separator();
                ui.label("Recent:");
                if self.recent.is_empty() {
                    ui.label("(none yet)");
                } else {
                    let recent = self.recent.clone();
                    for r in recent {
                        if ui.button(r.clone()).clicked() {
                            let p = PathBuf::from(&r);
                            if let Err(e) = self.open_path(&p, ctx) {
                                self.error = Some(e.to_string());
                            }
                            break;
                        }
                    }
                }
                ui.separator();
                if ui.button("Exit").clicked() {
                    if self.doc.dirty {
                        self.confirm_pending = Some("confirm_exit".into());
                    } else {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
            });
            ui.menu_button("Edit", |ui| {
                let undo_lbl = self.history.undo_label().unwrap_or("").to_string();
                let redo_lbl = self.history.redo_label().unwrap_or("").to_string();
                ui.add_enabled_ui(self.history.can_undo(), |ui| {
                    let suffix = if undo_lbl.is_empty() {
                        String::new()
                    } else {
                        format!(" — {undo_lbl}")
                    };
                    if ui.button(format!("Undo  (Ctrl+Z){suffix}")).clicked() {
                        self.undo();
                    }
                });
                ui.add_enabled_ui(self.history.can_redo(), |ui| {
                    let suffix = if redo_lbl.is_empty() {
                        String::new()
                    } else {
                        format!(" — {redo_lbl}")
                    };
                    if ui
                        .button(format!("Redo  (Ctrl+Y / Ctrl+Shift+Z){suffix}"))
                        .clicked()
                    {
                        self.redo();
                    }
                });
                ui.separator();
                if ui.button("Clear Layer").clicked() {
                    let before = self.doc.clone();
                    self.doc.clear_active_layer();
                    let after = self.doc.clone();
                    self.history.push_structure("Clear layer", &before, &after);
                    self.mark_composite_dirty();
                }
                if ui.button("Fill Layer with FG").clicked() {
                    let before = self.doc.clone();
                    self.doc.fill_active_layer(self.fg);
                    let after = self.doc.clone();
                    self.history.push_structure("Fill layer", &before, &after);
                    self.mark_composite_dirty();
                }
                ui.separator();
                if ui.button("Select All  (Ctrl+A)").clicked() {
                    self.selection = Some(Selection::rect(IRect::new(
                        0,
                        0,
                        self.doc.width,
                        self.doc.height,
                    )));
                    self.status = "Selected all.".into();
                }
                if ui.button("Deselect  (Esc)").clicked() {
                    self.selection = None;
                }
                ui.add_enabled_ui(self.selection.is_some(), |ui| {
                    if ui.button("Copy  (Ctrl+C)").clicked() {
                        self.copy_selection(false);
                    }
                    if ui.button("Cut  (Ctrl+X)").clicked() {
                        self.copy_selection(true);
                    }
                    if ui.button("Delete selection  (Del)").clicked() {
                        self.delete_selection();
                    }
                });
                ui.add_enabled_ui(self.clipboard.is_some(), |ui| {
                    if ui.button("Paste  (Ctrl+V)").clicked() {
                        self.paste_clipboard();
                    }
                });
                ui.separator();
                if ui.button("Flip Horizontal").clicked() {
                    let before = self.doc.clone();
                    self.doc.flip_horizontal();
                    let after = self.doc.clone();
                    self.history
                        .push_structure("Flip horizontal", &before, &after);
                    self.mark_composite_dirty();
                }
                if ui.button("Flip Vertical").clicked() {
                    let before = self.doc.clone();
                    self.doc.flip_vertical();
                    let after = self.doc.clone();
                    self.history
                        .push_structure("Flip vertical", &before, &after);
                    self.mark_composite_dirty();
                }
            });
            ui.menu_button("Layer", |ui| {
                if ui.button("Add Layer").clicked() {
                    let before = self.doc.clone();
                    self.doc.add_layer(None);
                    let after = self.doc.clone();
                    self.history.push_structure("Add layer", &before, &after);
                    self.mark_composite_dirty();
                }
                if ui.button("Duplicate Layer").clicked() {
                    let idx = self.doc.active;
                    if let Err(e) = self
                        .history
                        .transact("Duplicate layer", &mut self.doc, |d| {
                            d.duplicate_layer(idx).map(|_| ())
                        })
                    {
                        self.error = Some(e.to_string());
                    }
                    self.mark_composite_dirty();
                }
                if ui.button("Merge Down").clicked() {
                    let idx = self.doc.active;
                    if let Err(e) = self
                        .history
                        .transact("Merge down", &mut self.doc, |d| d.merge_down(idx))
                    {
                        self.status = e.to_string();
                    }
                    self.texture = None;
                    self.mark_composite_dirty();
                }
                if ui.button("Flatten Image").clicked() {
                    let before = self.doc.clone();
                    self.doc.flatten();
                    let after = self.doc.clone();
                    self.history.push_structure("Flatten", &before, &after);
                    self.texture = None;
                    self.mark_composite_dirty();
                }
            });
            ui.menu_button("View", |ui| {
                if ui.button("Zoom In (Ctrl++)").clicked() {
                    self.zoom = (self.zoom * 1.2).clamp(0.05, 16.0);
                }
                if ui.button("Zoom Out (Ctrl+-)").clicked() {
                    self.zoom = (self.zoom / 1.2).clamp(0.05, 16.0);
                }
                if ui.button("Actual Size (Ctrl+0)").clicked() {
                    self.zoom = 1.0;
                    self.pan = Vec2::ZERO;
                }
                if ui.button("Fit to View").clicked() {
                    self.fit_requested = true;
                }
                ui.separator();
                ui.checkbox(&mut self.perf, "Performance overlay")
                    .on_hover_text("Show frame/composite/upload timings in the status bar");
            });
            ui.menu_button("Help", |ui| {
                if ui.button("Welcome").clicked() {
                    self.show_welcome = true;
                }
                if ui.button("Keyboard Shortcuts").clicked() {
                    self.show_shortcuts = true;
                }
                if ui.button("About CanvasForge").clicked() {
                    self.show_about = true;
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.doc.dirty {
                    ui.colored_label(Color32::from_rgb(255, 180, 80), "● unsaved");
                } else {
                    ui.label("saved");
                }
            });
        });
    }

    fn tool_options_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Tool:");
            egui::ComboBox::from_id_salt("tool_combo")
                .selected_text(self.tool.name())
                .show_ui(ui, |ui| {
                    for t in [
                        Tool::Brush,
                        Tool::Pencil,
                        Tool::Eraser,
                        Tool::Line,
                        Tool::Rectangle,
                        Tool::Ellipse,
                        Tool::Fill,
                        Tool::Eyedropper,
                        Tool::RectSelect,
                        Tool::Move,
                        Tool::Crop,
                        Tool::Hand,
                    ] {
                        ui.selectable_value(&mut self.tool, t, t.name());
                    }
                });
            if self.tool == Tool::RectSelect {
                ui.separator();
                ui.label("Mode:");
                let mut mode = self.select_shape;
                egui::ComboBox::from_id_salt("select_mode")
                    .selected_text(mode.name())
                    .show_ui(ui, |ui| {
                        for m in SelectionShape::all() {
                            ui.selectable_value(&mut mode, *m, m.name());
                        }
                    });
                if mode != self.select_shape {
                    self.select_shape = mode;
                    self.select_draft = None;
                    self.lasso_path.clear();
                    self.poly_points.clear();
                    self.status = format!("Select mode: {}.", mode.name());
                }
                if matches!(
                    self.select_shape,
                    SelectionShape::Polygon | SelectionShape::Smooth
                ) {
                    if ui.small_button("Close (Enter)").clicked() {
                        self.close_poly_points();
                    }
                    ui.weak("click points · Enter closes · Esc cancels");
                }
            }
            if self.tool == Tool::Crop {
                ui.separator();
                ui.label("Crop:");
                let mut do_apply = false;
                let mut do_clear = false;
                let mut init_rect: Option<IRect> = None;
                match &mut self.crop_rect {
                    Some(r) => {
                        let mut x = r.x;
                        let mut y = r.y;
                        let mut w = r.w as i32;
                        let mut h = r.h as i32;
                        ui.label("X");
                        ui.add(egui::DragValue::new(&mut x));
                        ui.label("Y");
                        ui.add(egui::DragValue::new(&mut y));
                        ui.label("W");
                        ui.add(egui::DragValue::new(&mut w).range(1..=16384));
                        ui.label("H");
                        ui.add(egui::DragValue::new(&mut h).range(1..=16384));
                        *r = IRect::new(x, y, w.max(1) as u32, h.max(1) as u32);
                        if ui.button("Apply crop").clicked() {
                            do_apply = true;
                        }
                        if ui.small_button("Clear").clicked() {
                            do_clear = true;
                        }
                    }
                    None => {
                        ui.weak("drag on canvas, or type a size:");
                        let mut w = self.doc.width as i32;
                        let mut h = self.doc.height as i32;
                        ui.label("W");
                        let w_resp = ui.add(egui::DragValue::new(&mut w).range(1..=16384));
                        ui.label("H");
                        let h_resp = ui.add(egui::DragValue::new(&mut h).range(1..=16384));
                        if w_resp.changed() || h_resp.changed() {
                            // Centered rect of the typed size.
                            let cw = w.clamp(1, 16384);
                            let ch = h.clamp(1, 16384);
                            init_rect = Some(IRect::new(
                                (self.doc.width as i32 - cw) / 2,
                                (self.doc.height as i32 - ch) / 2,
                                cw as u32,
                                ch as u32,
                            ));
                        }
                    }
                }
                if let Some(r) = init_rect {
                    self.crop_rect = Some(r);
                }
                if do_apply {
                    self.apply_crop();
                }
                if do_clear {
                    self.crop_rect = None;
                    self.crop_anchor = None;
                }
            }
            if self.tool.is_shape() {
                ui.checkbox(&mut self.shape_fill, "Fill")
                    .on_hover_text("Paint a solid shape instead of an outline");
                ui.weak("Shift: square / circle").on_hover_text(
                    "Hold Shift while dragging a rectangle or ellipse to constrain proportions",
                );
            }
            ui.separator();
            ui.label("Size");
            if ui
                .add(egui::Slider::new(&mut self.brush.size, 0.5..=200.0).logarithmic(true))
                .changed()
            {
                self.active_preset = None;
            }
            ui.label("Opacity");
            if ui
                .add(egui::Slider::new(&mut self.brush.opacity, 0.0..=1.0))
                .changed()
            {
                self.active_preset = None;
            }
            ui.label("Hard");
            if ui
                .add(egui::Slider::new(&mut self.brush.hardness, 0.0..=1.0))
                .changed()
            {
                self.active_preset = None;
            }
            ui.separator();
            ui.label(format!("Zoom {:.0}%", self.zoom * 100.0));
            if ui.small_button("-").clicked() {
                self.zoom = (self.zoom / 1.2).clamp(0.05, 16.0);
            }
            if ui.small_button("+").clicked() {
                self.zoom = (self.zoom * 1.2).clamp(0.05, 16.0);
            }
            if ui.small_button("Fit").clicked() {
                self.fit_requested = true;
            }
        });
    }

    fn left_toolbar(&mut self, ui: &mut egui::Ui) {
        // Tools grid (wraps to panel width).
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(2.0);
            for t in [
                Tool::Brush,
                Tool::Pencil,
                Tool::Eraser,
                Tool::Line,
                Tool::Rectangle,
                Tool::Ellipse,
                Tool::Fill,
                Tool::Eyedropper,
                Tool::RectSelect,
                Tool::Move,
                Tool::Crop,
                Tool::Hand,
            ] {
                if icon_tool_button(ui, t, self.tool == t) {
                    self.tool = t;
                    self.shape_draft = None;
                    self.select_draft = None;
                    self.cancel_move();
                }
            }
        });
        ui.separator();
        egui::ScrollArea::vertical()
            .id_salt("left_scroll")
            .show(ui, |ui| {
                self.brush_section(ui);
                ui.separator();
                self.stabilizer_section(ui);
            });
        ui.separator();
        // Photoshop-style FG/BG swatches, always visible at bottom-left.
        ui.horizontal(|ui| {
            let fg_before = self.fg;
            let bg_before = self.bg;
            ui.label("FG");
            ui.color_edit_button_srgba_unmultiplied(&mut self.fg);
            ui.label("BG");
            ui.color_edit_button_srgba_unmultiplied(&mut self.bg);
            if self.fg != fg_before {
                self.brush.color = self.fg;
                self.active_preset = None;
            }
            let _ = bg_before;
            if ui
                .small_button("X")
                .on_hover_text("Swap FG/BG (X)")
                .clicked()
            {
                std::mem::swap(&mut self.fg, &mut self.bg);
                self.brush.color = self.fg;
            }
        });
        ui.monospace(format!(
            "#{:02X}{:02X}{:02X}",
            self.fg[0], self.fg[1], self.fg[2]
        ));
    }

    /// Brush presets, size quick-pick, texture, tips. Lives under the tools.
    fn brush_section(&mut self, ui: &mut egui::Ui) {
        ui.heading("Brushes");
        ui.horizontal_wrapped(|ui| {
            ui.label("Size");
            for s in [2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0] {
                let sel = (self.brush.size - s).abs() < 0.5;
                if ui.selectable_label(sel, format!("{s:.0}")).clicked() {
                    self.brush.size = s;
                    self.active_preset = None;
                }
            }
        });
        let presets = self.presets.clone();
        let active = self.active_preset.clone();
        for p in &presets {
            let sel = active.as_deref() == Some(p.name.as_str());
            if ui
                .selectable_label(sel, format!("{} · {:.0}px", p.name, p.config.size))
                .clicked()
            {
                self.tool = match p.tool {
                    BrushTool::Brush => Tool::Brush,
                    BrushTool::Pencil => Tool::Pencil,
                    BrushTool::Eraser => Tool::Eraser,
                };
                self.brush = p.config.clone();
                if !matches!(p.tool, BrushTool::Eraser) {
                    self.brush.color = self.fg;
                }
                self.active_preset = Some(p.name.clone());
                self.status = format!("Preset '{}' — {:.0}px.", p.name, p.config.size);
            }
        }
        ui.horizontal(|ui| {
            ui.label("Texture");
            if ui
                .add(egui::Slider::new(&mut self.brush.jitter, 0.0..=1.0))
                .on_hover_text("Per-dab grain: randomizes position, size and opacity")
                .changed()
            {
                self.active_preset = None;
            }
        });
        ui.horizontal(|ui| {
            ui.label("Spacing");
            if ui
                .add(egui::Slider::new(&mut self.brush.spacing, 0.05..=1.0))
                .changed()
            {
                self.active_preset = None;
            }
        });
        if ui
            .checkbox(&mut self.brush.pressure_size, "Pressure → size")
            .changed()
        {
            self.active_preset = None;
        }
        if ui
            .checkbox(&mut self.brush.pressure_opacity, "Pressure → opacity")
            .changed()
        {
            self.active_preset = None;
        }
        if crate::pressure_available() {
            ui.label("Pressure: live pen data (size + opacity).");
        } else {
            ui.weak("Pressure: no pen detected — mouse reads 1.0.");
        }
        ui.separator();
        ui.heading("Tips");
        ui.weak("PNG stamps — free tip sets from the web work.");
        ui.horizontal(|ui| {
            if ui.small_button("Import PNG…").clicked() {
                self.import_brush_tip();
            }
            let has_tip = self.brush.tip.is_some();
            ui.add_enabled_ui(has_tip, |ui| {
                if ui.small_button("No tip").clicked() {
                    self.brush.tip = None;
                    self.tip_tex = None;
                    self.active_preset = None;
                    self.status = "Procedural dab restored.".into();
                }
            });
        });
        // Active tip preview.
        if let Some(tip) = self.brush.tip.clone() {
            let rebuild = self.tip_tex.as_ref().map(|(n, _)| n) != Some(&tip.name);
            if rebuild {
                let tw = 48u32;
                let th = ((tip.h as f32 * tw as f32 / tip.w as f32).round() as u32).clamp(1, 48);
                let mut px = Vec::with_capacity(tw as usize * th as usize * 4);
                for y in 0..th {
                    for x in 0..tw {
                        let sx = ((x as f32 * tip.w as f32 / tw as f32) as u32).min(tip.w - 1);
                        let sy = ((y as f32 * tip.h as f32 / th as f32) as u32).min(tip.h - 1);
                        let a = tip.alpha[(sy * tip.w + sx) as usize];
                        px.extend_from_slice(&[a, a, a, 255]);
                    }
                }
                let img = ColorImage::from_rgba_unmultiplied([tw as usize, th as usize], &px);
                let tex = ui.ctx().load_texture(
                    format!("tip-{}", tip.name),
                    img,
                    TextureOptions::NEAREST,
                );
                self.tip_tex = Some((tip.name.clone(), tex));
            }
            ui.horizontal(|ui| {
                if let Some((_, tex)) = &self.tip_tex {
                    ui.image((tex.id(), Vec2::new(48.0, 24.0)));
                }
                ui.label(format!("{} ({}x{})", tip.name, tip.w, tip.h));
            });
        }
        let tips = self.tips.clone();
        let current = self.brush.tip.as_ref().map(|t| t.name.clone());
        for t in &tips {
            ui.horizontal(|ui| {
                let sel = current.as_deref() == Some(t.name.as_str());
                if ui.selectable_label(sel, &t.name).clicked() {
                    self.brush.tip = Some(t.clone());
                    self.tip_tex = None;
                    self.active_preset = None;
                    self.status = format!("Tip '{}' active.", t.name);
                }
                if ui.small_button("del").on_hover_text("Delete tip").clicked() {
                    self.delete_tip(&t.name.clone());
                }
            });
        }
        ui.horizontal(|ui| {
            if ui
                .small_button("Bundle…")
                .on_hover_text("Import .cfbrush bundle or Krita .kpp preset")
                .clicked()
            {
                self.import_brush_bundle();
            }
            if ui
                .small_button("Export…")
                .on_hover_text("Save the current brush as a shareable .cfbrush bundle")
                .clicked()
            {
                self.export_brush_bundle();
            }
        });
        // Live stroke preview: arched stroke with a 0→1→0 pressure ramp so
        // the taper (pressure → size/opacity) is visible.
        ui.label("Stroke preview (pressure taper)");
        let eraser = matches!(self.tool, Tool::Eraser);
        let sig = brush_preview_sig(&self.brush).wrapping_add(eraser as u64);
        if self.preview_sig != sig || self.preview_tex.is_none() {
            let img = render_brush_preview(&self.brush, self.fg, eraser);
            let tex = ui
                .ctx()
                .load_texture("brush-preview", img, TextureOptions::NEAREST);
            self.preview_tex = Some(tex);
            self.preview_sig = sig;
        }
        if let Some(tex) = &self.preview_tex {
            ui.image((tex.id(), Vec2::new(132.0, 40.0)));
        }
    }

    fn set_fg_rgb(&mut self, r: u8, g: u8, b: u8) {
        self.fg[0] = r;
        self.fg[1] = g;
        self.fg[2] = b;
        self.brush.color = self.fg;
    }

    fn color_model_tabs(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            for m in [ColorMode::Wheel, ColorMode::Square, ColorMode::Triangle] {
                ui.selectable_value(&mut self.color_mode, m, m.name());
            }
        });
    }

    fn color_wheel_ui(&mut self, ui: &mut egui::Ui) {
        use crate::common::{hsv_to_rgb, rgb_to_hsv};
        const S: f32 = 148.0;
        if self.wheel_tex.is_none() {
            self.wheel_tex = Some(ui.ctx().load_texture(
                "color-wheel",
                hue_wheel_image(S as u32),
                TextureOptions::NEAREST,
            ));
        }
        let (h, _s, v) = rgb_to_hsv(self.fg[0], self.fg[1], self.fg[2]);
        let tex_id = self.wheel_tex.as_ref().unwrap().id();
        let resp =
            ui.add(egui::Image::new((tex_id, Vec2::splat(S))).sense(egui::Sense::click_and_drag()));
        let center = resp.rect.center();
        // Current-color dot in the middle.
        ui.painter().circle_filled(
            center,
            S * 0.28,
            Color32::from_rgb(self.fg[0], self.fg[1], self.fg[2]),
        );
        ui.painter()
            .circle_stroke(center, S * 0.28, egui::Stroke::new(1.5, Color32::WHITE));
        // Hue/sat marker.
        let (hh, ss, _) = rgb_to_hsv(self.fg[0], self.fg[1], self.fg[2]);
        let ang = hh.to_radians();
        let rr = (0.60 + ss * 0.40) * S * 0.5;
        let mp = center + Vec2::new(ang.cos() * rr, ang.sin() * rr);
        ui.painter()
            .circle_stroke(mp, 5.0, egui::Stroke::new(2.0, Color32::WHITE));
        ui.painter()
            .circle_stroke(mp, 6.5, egui::Stroke::new(1.0, Color32::BLACK));
        if resp.clicked() || resp.dragged() {
            if let Some(p) = resp.interact_pointer_pos() {
                let dx = p.x - center.x;
                let dy = p.y - center.y;
                let r = (dx * dx + dy * dy).sqrt() / (S * 0.5);
                if (0.55..=1.05).contains(&r) {
                    let mut hue = dy.atan2(dx).to_degrees();
                    if hue < 0.0 {
                        hue += 360.0;
                    }
                    let sat = ((r - 0.60) / 0.40).clamp(0.0, 1.0);
                    let [nr, ng, nb] = hsv_to_rgb(hue, sat, v);
                    self.set_fg_rgb(nr, ng, nb);
                }
            }
        }
        let _ = h;
        ui.horizontal(|ui| {
            ui.label("Value");
            let mut vv = v;
            if ui.add(egui::Slider::new(&mut vv, 0.0..=1.0)).changed() {
                let (hh2, ss2, _) = rgb_to_hsv(self.fg[0], self.fg[1], self.fg[2]);
                let [nr, ng, nb] = hsv_to_rgb(hh2, ss2, vv);
                self.set_fg_rgb(nr, ng, nb);
            }
        });
    }

    fn color_square_ui(&mut self, ui: &mut egui::Ui) {
        use crate::common::{hsv_to_rgb, rgb_to_hsv};
        const S: u32 = 148;
        let (h, s, v) = rgb_to_hsv(self.fg[0], self.fg[1], self.fg[2]);
        ui.horizontal(|ui| {
            ui.label("Hue");
            let mut hh = h;
            if ui.add(egui::Slider::new(&mut hh, 0.0..=360.0)).changed() {
                let [nr, ng, nb] = hsv_to_rgb(hh, s, v);
                self.set_fg_rgb(nr, ng, nb);
            }
        });
        let bucket = h.round() as u32;
        let rebuild = self
            .sv_tex
            .as_ref()
            .map(|(m, hh, _)| *m != 0 || *hh != bucket)
            .unwrap_or(true);
        if rebuild {
            self.sv_tex = Some((
                0,
                bucket,
                ui.ctx().load_texture(
                    "color-square",
                    sv_square_image(S, h),
                    TextureOptions::NEAREST,
                ),
            ));
        }
        let tex_id = self.sv_tex.as_ref().unwrap().2.id();
        let resp = ui.add(
            egui::Image::new((tex_id, Vec2::splat(S as f32))).sense(egui::Sense::click_and_drag()),
        );
        let marker = resp.rect.min + Vec2::new(s * S as f32, (1.0 - v) * S as f32);
        ui.painter()
            .circle_stroke(marker, 5.0, egui::Stroke::new(2.0, Color32::WHITE));
        ui.painter()
            .circle_stroke(marker, 6.5, egui::Stroke::new(1.0, Color32::BLACK));
        if resp.clicked() || resp.dragged() {
            if let Some(p) = resp.interact_pointer_pos() {
                let ns = ((p.x - resp.rect.min.x) / S as f32).clamp(0.0, 1.0);
                let nv = (1.0 - (p.y - resp.rect.min.y) / S as f32).clamp(0.0, 1.0);
                let [nr, ng, nb] = hsv_to_rgb(h, ns, nv);
                self.set_fg_rgb(nr, ng, nb);
            }
        }
    }

    fn color_triangle_ui(&mut self, ui: &mut egui::Ui) {
        use crate::common::{hsv_to_rgb, rgb_to_hsv};
        const S: u32 = 148;
        let (h, _, _) = rgb_to_hsv(self.fg[0], self.fg[1], self.fg[2]);
        ui.horizontal(|ui| {
            ui.label("Hue");
            let mut hh = h;
            if ui.add(egui::Slider::new(&mut hh, 0.0..=360.0)).changed() {
                let (_, s2, v2) = rgb_to_hsv(self.fg[0], self.fg[1], self.fg[2]);
                let [nr, ng, nb] = hsv_to_rgb(hh, s2, v2);
                self.set_fg_rgb(nr, ng, nb);
            }
        });
        let bucket = h.round() as u32;
        let rebuild = self
            .sv_tex
            .as_ref()
            .map(|(m, hh, _)| *m != 1 || *hh != bucket)
            .unwrap_or(true);
        if rebuild {
            self.sv_tex = Some((
                1,
                bucket,
                ui.ctx().load_texture(
                    "color-triangle",
                    sv_triangle_image(S, h),
                    TextureOptions::NEAREST,
                ),
            ));
        }
        let tex_id = self.sv_tex.as_ref().unwrap().2.id();
        let resp = ui.add(
            egui::Image::new((tex_id, Vec2::splat(S as f32))).sense(egui::Sense::click_and_drag()),
        );
        // Marker: invert barycentric (h = chroma, w = min channel).
        let (r, g, b) = (self.fg[0], self.fg[1], self.fg[2]);
        let mx = r.max(g).max(b) as f32 / 255.0;
        let mn = r.min(g).min(b) as f32 / 255.0;
        let (hh, ww) = (mx - mn, mn);
        let (tx, ty, lx, ly, rx, ry) = tri_verts(S);
        let mxp = resp.rect.min.x + (hh * tx + ww * lx + (1.0 - hh - ww) * rx);
        let myp = resp.rect.min.y + (hh * ty + ww * ly + (1.0 - hh - ww) * ry);
        let mp = egui::pos2(mxp, myp);
        ui.painter()
            .circle_stroke(mp, 5.0, egui::Stroke::new(2.0, Color32::WHITE));
        ui.painter()
            .circle_stroke(mp, 6.5, egui::Stroke::new(1.0, Color32::BLACK));
        if resp.clicked() || resp.dragged() {
            if let Some(p) = resp.interact_pointer_pos() {
                let lx = p.x - resp.rect.min.x;
                let ly = p.y - resp.rect.min.y;
                if let Some((wh, ww2, _)) = tri_bary(lx, ly, S) {
                    let hc = hsv_to_rgb(h, 1.0, 1.0);
                    let rr = (wh * hc[0] as f32 + ww2 * 255.0).round().clamp(0.0, 255.0) as u8;
                    let gg = (wh * hc[1] as f32 + ww2 * 255.0).round().clamp(0.0, 255.0) as u8;
                    let bb = (wh * hc[2] as f32 + ww2 * 255.0).round().clamp(0.0, 255.0) as u8;
                    self.set_fg_rgb(rr, gg, bb);
                }
            }
        }
    }

    /// Stabilizer: smoothing for shaky strokes, Off/Low/Med/High + slider.
    fn stabilizer_section(&mut self, ui: &mut egui::Ui) {
        ui.heading("Stabilizer");
        ui.horizontal(|ui| {
            for (name, v) in [("Off", 0.0), ("Low", 0.2), ("Med", 0.45), ("High", 0.7)] {
                let sel = (self.brush.stabilizer - v).abs() < 0.03;
                if ui.selectable_label(sel, name).clicked() {
                    self.brush.stabilizer = v;
                    self.active_preset = None;
                    self.status = format!("Stabilizer {name} ({v:.2}).");
                }
            }
        });
        if ui
            .add(egui::Slider::new(&mut self.brush.stabilizer, 0.0..=0.9))
            .on_hover_text("Exponential smoothing: higher = smoother but slightly delayed")
            .changed()
        {
            self.active_preset = None;
        }
    }

    fn right_panels(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new("Color")
            .default_open(false)
            .show(ui, |ui| {
                if ui
                    .color_edit_button_srgba_unmultiplied(&mut self.fg)
                    .changed()
                {
                    self.brush.color = self.fg;
                }
                self.color_model_tabs(ui);
                match self.color_mode {
                    ColorMode::Wheel => self.color_wheel_ui(ui),
                    ColorMode::Square => self.color_square_ui(ui),
                    ColorMode::Triangle => self.color_triangle_ui(ui),
                }
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("HEX");
                    let mut hex = crate::common::rgba_to_hex(self.fg);
                    if ui.text_edit_singleline(&mut hex).changed() {
                        if let Some([r, g, b]) = crate::common::hex_to_rgb(&hex) {
                            self.fg[0] = r;
                            self.fg[1] = g;
                            self.fg[2] = b;
                            self.brush.color = self.fg;
                        }
                    }
                });
                ui.horizontal(|ui| {
                    let mut r = self.fg[0];
                    let mut g = self.fg[1];
                    let mut b = self.fg[2];
                    ui.label("R");
                    ui.add(egui::DragValue::new(&mut r));
                    ui.label("G");
                    ui.add(egui::DragValue::new(&mut g));
                    ui.label("B");
                    ui.add(egui::DragValue::new(&mut b));
                    if (r, g, b) != (self.fg[0], self.fg[1], self.fg[2]) {
                        self.fg[0] = r;
                        self.fg[1] = g;
                        self.fg[2] = b;
                        self.brush.color = self.fg;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Alpha");
                    ui.add(egui::Slider::new(&mut self.fg[3], 0..=255));
                });
            });

        egui::CollapsingHeader::new("Layers")
            .default_open(true)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui.small_button("+ Add").clicked() {
                        let before = self.doc.clone();
                        self.doc.add_layer(None);
                        let after = self.doc.clone();
                        self.history.push_structure("Add layer", &before, &after);
                        self.mark_composite_dirty();
                    }
                    if ui.small_button("Del").clicked() {
                        let idx = self.doc.active;
                        match self.history.transact("Delete layer", &mut self.doc, |d| {
                            d.remove_layer(idx).map(|_| ())
                        }) {
                            Ok(()) => {}
                            Err(e) => self.status = e.to_string(),
                        }
                        self.mark_composite_dirty();
                    }
                    ui.weak("right-click a layer for more · drag to reorder");
                });
                ui.separator();
                // Drop thumbnails of deleted layers.
                let live: Vec<Uuid> = self.doc.layers.iter().map(|l| l.id).collect();
                self.thumbs.retain(|id, _| live.contains(id));
                let order: Vec<usize> = (0..self.doc.layers.len()).rev().collect();
                for idx in order {
                    let is_active = idx == self.doc.active;
                    // Snapshot row data first (short borrows).
                    let (id, gen, name, visible, opacity, blend) = {
                        let l = &self.doc.layers[idx];
                        (l.id, l.gen, l.name.clone(), l.visible, l.opacity, l.blend)
                    };
                    // Refresh cached thumbnail when the layer changed.
                    let rebuild = self.thumbs.get(&id).map(|e| e.gen != gen).unwrap_or(true);
                    if rebuild {
                        let img =
                            layer_thumbnail(&self.doc.layers[idx], self.doc.width, self.doc.height);
                        let size = Vec2::new(img.width() as f32, img.height() as f32);
                        let tex = ui.ctx().load_texture(
                            format!("thumb-{id}"),
                            img,
                            TextureOptions::NEAREST,
                        );
                        self.thumbs.insert(id, ThumbEntry { gen, tex, size });
                    }
                    let (tex_id, tex_size) = {
                        let e = &self.thumbs[&id];
                        (e.tex.id(), e.size)
                    };
                    let row = ui.dnd_drag_source(egui::Id::new(("layer-row", id)), id, |ui| {
                        let mut row_clicked = false;
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(6.0, 2.0);
                            if ui
                                .image((tex_id, tex_size))
                                .on_hover_text("Click to make active · drag to reorder")
                                .clicked()
                            {
                                row_clicked = true;
                            }
                            ui.vertical(|ui| {
                                if ui
                                    .selectable_label(is_active, name.clone())
                                    .on_hover_text("Click to make active · drag to reorder")
                                    .clicked()
                                {
                                    row_clicked = true;
                                }
                                ui.weak(format!(
                                    "{} · {}%",
                                    blend.name(),
                                    (opacity * 100.0).round() as u32
                                ));
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let mut vis = visible;
                                    if ui
                                        .checkbox(&mut vis, "")
                                        .on_hover_text("Toggle visibility")
                                        .changed()
                                    {
                                        let _ = self.history.transact(
                                            "Toggle visibility",
                                            &mut self.doc,
                                            |d| {
                                                let i = d.find_layer(id).unwrap();
                                                d.layers[i].visible = vis;
                                                d.mark_dirty();
                                                Ok(())
                                            },
                                        );
                                        self.mark_composite_dirty();
                                    }
                                },
                            );
                        });
                        row_clicked
                    });
                    if row.inner {
                        self.doc.active = idx;
                    }
                    // Drop a dragged layer onto this row to move it here.
                    if let Some(dragged) = row.response.dnd_release_payload::<Uuid>() {
                        let dragged = *dragged;
                        if dragged != id {
                            let from = self.doc.find_layer(dragged);
                            if let Some(from) = from {
                                match self.history.transact("Reorder layer", &mut self.doc, |d| {
                                    d.move_layer(from, idx)
                                }) {
                                    Ok(()) => {
                                        self.status = "Layer moved.".into();
                                    }
                                    Err(e) => self.status = e.to_string(),
                                }
                                self.mark_composite_dirty();
                            }
                        }
                    }
                    // Right-click menu: everything except add/remove lives here.
                    row.response.context_menu(|ui| {
                        if ui.button("Duplicate").clicked() {
                            let _ = self
                                .history
                                .transact("Duplicate layer", &mut self.doc, |d| {
                                    d.duplicate_layer(idx).map(|_| ())
                                });
                            self.mark_composite_dirty();
                        }
                        if ui.button("Merge down").clicked() {
                            match self
                                .history
                                .transact("Merge down", &mut self.doc, |d| d.merge_down(idx))
                            {
                                Ok(()) => {}
                                Err(e) => self.status = e.to_string(),
                            }
                            self.texture = None;
                            self.mark_composite_dirty();
                        }
                        ui.separator();
                        if ui.button("Raise").clicked() {
                            if idx + 1 < self.doc.layers.len() {
                                let _ = self.history.transact("Raise layer", &mut self.doc, |d| {
                                    d.move_layer(idx, idx + 1)
                                });
                                self.mark_composite_dirty();
                            }
                        }
                        if ui.button("Lower").clicked() {
                            if idx > 0 {
                                let _ = self.history.transact("Lower layer", &mut self.doc, |d| {
                                    d.move_layer(idx, idx - 1)
                                });
                                self.mark_composite_dirty();
                            }
                        }
                        ui.separator();
                        if ui.button("Rename…").clicked() {
                            self.rename_target = Some(idx);
                        }
                        if ui.button("Delete").clicked() {
                            match self.history.transact("Delete layer", &mut self.doc, |d| {
                                d.remove_layer(idx).map(|_| ())
                            }) {
                                Ok(()) => {}
                                Err(e) => self.status = e.to_string(),
                            }
                            self.mark_composite_dirty();
                        }
                    });
                    ui.horizontal(|ui| {
                        if is_active {
                            ui.weak("active");
                        }
                        if !visible {
                            ui.weak("hidden");
                        }
                    });
                    if Some(idx) == self.rename_target {
                        let mut name = self.doc.layers[idx].name.clone();
                        ui.horizontal(|ui| {
                            ui.text_edit_singleline(&mut name);
                            if ui.small_button("OK").clicked() {
                                let id = self.doc.layers[idx].id;
                                let _ = self.history.transact("Rename layer", &mut self.doc, |d| {
                                    let i = d.find_layer(id).unwrap();
                                    d.layers[i].name = name.clone();
                                    d.mark_dirty();
                                    Ok(())
                                });
                                self.rename_target = None;
                            }
                        });
                    }
                    if is_active {
                        ui.horizontal(|ui| {
                            ui.label("Opacity");
                            let mut op = self.doc.layers[idx].opacity;
                            if ui.add(egui::Slider::new(&mut op, 0.0..=1.0)).changed() {
                                let before = self.doc.clone();
                                self.doc.layers[idx].opacity = op;
                                self.doc.mark_dirty();
                                let after = self.doc.clone();
                                self.history
                                    .push_structure("Layer opacity", &before, &after);
                                self.mark_composite_dirty();
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label("Blend");
                            let mut blend = self.doc.layers[idx].blend;
                            egui::ComboBox::from_id_salt("blend")
                                .selected_text(blend.name())
                                .show_ui(ui, |ui| {
                                    for b in BlendMode::all() {
                                        ui.selectable_value(&mut blend, *b, b.name());
                                    }
                                });
                            if blend != self.doc.layers[idx].blend {
                                let _ = self.history.transact("Blend mode", &mut self.doc, |d| {
                                    d.layers[idx].blend = blend;
                                    d.mark_dirty();
                                    Ok(())
                                });
                                self.mark_composite_dirty();
                            }
                        });
                    }
                }
            });

        egui::CollapsingHeader::new("History")
            .default_open(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(self.history.can_undo(), |ui| {
                        if ui.button("Undo").clicked() {
                            self.undo();
                        }
                    });
                    ui.add_enabled_ui(self.history.can_redo(), |ui| {
                        if ui.button("Redo").clicked() {
                            self.redo();
                        }
                    });
                });
                ui.label(format!(
                    "{} undo · {} redo · {:.1} MB",
                    self.history.len(),
                    self.history.redo_len(),
                    self.history.memory_bytes() as f32 / 1_048_576.0
                ));
                if let Some(l) = self.history.undo_label() {
                    ui.label(format!("Next undo: {l}"));
                }
                let _ = ctx;
            });
    }

    fn canvas_area(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let available = ui.available_rect_before_wrap();
        if self.fit_requested {
            let aw = available.width().max(1.0);
            let ah = available.height().max(1.0);
            let zx = aw / self.doc.width as f32;
            let zy = ah / self.doc.height as f32;
            self.zoom = zx.min(zy).min(4.0).clamp(0.05, 4.0) * 0.98;
            self.pan = Vec2::ZERO;
            self.fit_requested = false;
        }
        let img_rect = self.image_rect(available);

        ui.painter()
            .rect_filled(available, 0.0, Color32::from_gray(24));

        // Transparency checkerboard is baked into the display texture
        // (composite_over_checker): always full-canvas, zero extra shapes.

        if let Some(tex) = &self.texture {
            ui.painter().image(
                tex.id(),
                img_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
            ui.painter().rect_stroke(
                img_rect,
                0.0,
                egui::Stroke::new(1.0, Color32::from_gray(90)),
                egui::StrokeKind::Middle,
            );
        } else {
            ui.painter().text(
                available.center(),
                egui::Align2::CENTER_CENTER,
                "Compositing…",
                egui::FontId::proportional(16.0),
                Color32::GRAY,
            );
        }

        let response = ui.interact(
            available,
            ui.id().with("canvas_surface"),
            egui::Sense::click_and_drag(),
        );
        let pointer_pos = ctx.input(|i| i.pointer.hover_pos());
        let over_image = pointer_pos.map(|p| img_rect.contains(p)).unwrap_or(false);

        // Scroll wheel zooms toward the cursor (no modifier needed).
        let scroll = ctx.input(|i| i.smooth_scroll_delta);
        if scroll.y != 0.0 && response.hovered() {
            let old = self.zoom;
            self.zoom = (self.zoom * (1.0 + scroll.y * 0.0015).clamp(0.8, 1.25)).clamp(0.05, 16.0);
            if let Some(p) = pointer_pos {
                let c = available.center() + self.pan;
                let to_cursor = p - c;
                self.pan += to_cursor * (1.0 - self.zoom / old);
            }
        }

        let middle_down = response.dragged_by(egui::PointerButton::Middle);
        let space_down = ctx.input(|i| i.key_down(egui::Key::Space));
        if middle_down
            || (space_down && response.dragged_by(egui::PointerButton::Primary))
            || (self.tool == Tool::Hand && response.dragged())
        {
            self.pan += response.drag_delta();
            self.panning = true;
        } else {
            self.panning = false;
        }

        self.cursor_canvas = pointer_pos
            .filter(|_| over_image)
            .map(|p| self.screen_to_canvas(img_rect, p));
        let pen = crate::platform_win::pen_sample();
        let pressure = pen.map(|s| s.pressure01).unwrap_or(1.0);
        // Real pen data when the Windows Pointer hook reports it; mouse and
        // unsupported tablets fall back to 1.0 (UI says so honestly).
        self.last_pressure = if over_image { Some(pressure) } else { None };
        self.pen_eraser = pen.map(|s| s.eraser).unwrap_or(false);
        self.pen_tilt = pen.and_then(|s| s.tilt);

        let pressed_edge = ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Primary));
        let released_edge = ctx.input(|i| i.pointer.button_released(egui::PointerButton::Primary));
        let primary_down = ctx.input(|i| i.pointer.primary_down());
        let shift = ctx.input(|i| i.modifiers.shift);
        let zoom = self.zoom;

        if !self.panning && !space_down && self.tool.brush_tool().is_some() {
            if pressed_edge && over_image {
                if let Some(cc) = self.cursor_canvas {
                    self.begin_stroke(cc, pressure);
                }
            } else if primary_down && self.active_stroke.is_some() {
                if let Some(cc) = self.cursor_canvas {
                    self.extend_stroke(cc, pressure);
                } else if let Some(p) = pointer_pos {
                    self.extend_stroke(to_canvas(img_rect, zoom, p), pressure);
                }
            }
            if released_edge && self.active_stroke.is_some() {
                let pen_erase = self
                    .active_stroke
                    .as_ref()
                    .map(|s| s.pen_erase)
                    .unwrap_or(false);
                let label = if pen_erase {
                    "Erase (pen)"
                } else {
                    match self.tool {
                        Tool::Eraser => "Erase",
                        Tool::Pencil => "Pencil stroke",
                        _ => "Brush stroke",
                    }
                };
                self.end_stroke(label);
            }
        } else if !self.panning && !space_down && self.tool.is_shape() {
            if pressed_edge && over_image {
                if self.layer_editable().is_some() {
                    if let Some(cc) = self.cursor_canvas {
                        self.shape_draft = Some(ShapeDraft {
                            tool: self.tool,
                            start: cc,
                            end: cc,
                        });
                    }
                }
            } else if primary_down {
                if let Some(d) = &mut self.shape_draft {
                    if let Some(p) = pointer_pos {
                        d.end = to_canvas(img_rect, zoom, p);
                    }
                }
            }
            if released_edge {
                if let Some(d) = self.shape_draft.take() {
                    self.commit_shape(d, shift);
                }
            }
        } else if !self.panning && !space_down && self.tool == Tool::RectSelect {
            match self.select_shape {
                SelectionShape::Rect | SelectionShape::Ellipse => {
                    if pressed_edge {
                        if let Some(p) = pointer_pos {
                            let cc = to_canvas(img_rect, zoom, p);
                            self.select_draft = Some((cc, cc));
                        }
                    } else if primary_down {
                        if let Some(d) = &mut self.select_draft {
                            if let Some(p) = pointer_pos {
                                d.1 = to_canvas(img_rect, zoom, p);
                            }
                        }
                    }
                    if released_edge {
                        if let Some((a, b)) = self.select_draft.take() {
                            self.finish_rect_select(a, b);
                        }
                    }
                }
                SelectionShape::Lasso => {
                    if pressed_edge {
                        if let Some(p) = pointer_pos {
                            self.lasso_path = vec![to_canvas(img_rect, zoom, p)];
                        }
                    } else if primary_down && !self.lasso_path.is_empty() {
                        if let Some(p) = pointer_pos {
                            let cc = to_canvas(img_rect, zoom, p);
                            let last = *self.lasso_path.last().unwrap();
                            let dx = cc.0 - last.0;
                            let dy = cc.1 - last.1;
                            if dx * dx + dy * dy >= 9.0 && self.lasso_path.len() < 4096 {
                                self.lasso_path.push(cc);
                            }
                        }
                    }
                    if released_edge && !self.lasso_path.is_empty() {
                        let path = std::mem::take(&mut self.lasso_path);
                        self.finish_poly_select(SelectionShape::Lasso, &path);
                    }
                }
                SelectionShape::Polygon | SelectionShape::Smooth => {
                    // Clicks append points; Enter / clicking near the start closes.
                    if pressed_edge {
                        if let Some(p) = pointer_pos {
                            let cc = to_canvas(img_rect, zoom, p);
                            let close = match (self.poly_points.first(), self.poly_points.len()) {
                                (Some(&first), n) if n >= 3 => {
                                    let dx = (cc.0 - first.0) * self.zoom;
                                    let dy = (cc.1 - first.1) * self.zoom;
                                    dx * dx + dy * dy < 100.0
                                }
                                _ => false,
                            };
                            if close {
                                let pts = std::mem::take(&mut self.poly_points);
                                self.finish_poly_select(self.select_shape, &pts);
                            } else {
                                self.poly_points.push(cc);
                            }
                        }
                    }
                }
            }
        } else if !self.panning && !space_down && self.tool == Tool::Crop {
            if pressed_edge {
                if let Some(p) = pointer_pos {
                    let cc = to_canvas(img_rect, zoom, p);
                    self.crop_anchor = Some(cc);
                    self.crop_rect = Some(IRect::new(cc.0 as i32, cc.1 as i32, 1, 1));
                }
            } else if primary_down {
                if let (Some(a), Some(p)) = (self.crop_anchor, pointer_pos) {
                    let r = Self::normalize_drag(a, to_canvas(img_rect, zoom, p), false);
                    self.crop_rect = r.clamp(self.doc.width, self.doc.height);
                }
            }
        } else if !self.panning && !space_down && self.tool == Tool::Move {
            if pressed_edge && over_image {
                if let Some(cc) = self.cursor_canvas {
                    self.begin_move(cc);
                }
            } else if primary_down && self.move_op.is_some() {
                if let Some(p) = pointer_pos {
                    self.update_move(to_canvas(img_rect, zoom, p));
                }
            }
            if released_edge && self.move_op.is_some() {
                self.end_move();
            }
        } else if self.tool == Tool::Eyedropper && released_edge && over_image {
            if let Some((x, y)) = self.cursor_canvas {
                if let Some(c) = self.doc.sample_composite(x as i32, y as i32) {
                    self.fg = c;
                    self.brush.color = self.fg;
                    self.status =
                        format!("Picked #{:02X}{:02X}{:02X} a={}", c[0], c[1], c[2], c[3]);
                    self.tool = Tool::Brush;
                }
            }
        } else if self.tool == Tool::Fill && released_edge && over_image {
            if let Some((x, y)) = self.cursor_canvas {
                let before = self.doc.clone();
                let idx = self.doc.active;
                let w = self.doc.width;
                let h = self.doc.height;
                let n = crate::brush::flood_fill(
                    &mut self.doc.layers[idx].pixels,
                    w,
                    h,
                    x as i32,
                    y as i32,
                    self.fg,
                    12,
                );
                if n > 0 {
                    self.doc.touch_layer(idx);
                    let after = self.doc.clone();
                    self.history
                        .push_structure(format!("Fill ({n}px)"), &before, &after);
                    self.mark_composite_dirty();
                    self.status = format!("Filled {n} px");
                } else {
                    self.status = "Fill: nothing to fill".into();
                }
            }
        }

        // Shape draft preview.
        if let Some(d) = &self.shape_draft {
            let to_screen =
                |c: (f32, f32)| img_rect.min + Vec2::new(c.0 * self.zoom, c.1 * self.zoom);
            let fg = Color32::from_rgba_unmultiplied(self.fg[0], self.fg[1], self.fg[2], 255);
            let ghost = Color32::from_rgba_unmultiplied(self.fg[0], self.fg[1], self.fg[2], 70);
            let w = (self.brush.size * self.zoom).clamp(1.0, 200.0);
            match d.tool {
                Tool::Line => {
                    ui.painter().line_segment(
                        [to_screen(d.start), to_screen(d.end)],
                        egui::Stroke::new(w, fg),
                    );
                }
                Tool::Rectangle => {
                    let r = Self::normalize_drag(d.start, d.end, shift);
                    let sr = egui::Rect::from_min_size(
                        to_screen((r.x as f32, r.y as f32)),
                        Vec2::new(r.w as f32 * self.zoom, r.h as f32 * self.zoom),
                    );
                    if self.shape_fill {
                        ui.painter().rect_filled(sr, 0.0, ghost);
                    }
                    ui.painter().rect_stroke(
                        sr,
                        0.0,
                        egui::Stroke::new(w.max(1.5), fg),
                        egui::StrokeKind::Middle,
                    );
                }
                Tool::Ellipse => {
                    let r = Self::normalize_drag(d.start, d.end, shift);
                    let sr = egui::Rect::from_min_size(
                        to_screen((r.x as f32, r.y as f32)),
                        Vec2::new(r.w as f32 * self.zoom, r.h as f32 * self.zoom),
                    );
                    if self.shape_fill {
                        ui.painter().add(egui::Shape::ellipse_filled(
                            sr.center(),
                            sr.size() * 0.5,
                            ghost,
                        ));
                    }
                    ui.painter().add(egui::Shape::ellipse_stroke(
                        sr.center(),
                        sr.size() * 0.5,
                        egui::Stroke::new(w.max(1.5), fg),
                    ));
                }
                _ => {}
            }
            ctx.request_repaint();
        }

        // Selection: live drafts + marching ants (outline-based so every
        // shape — rect, ellipse, lasso, polygon, smooth — marches correctly).
        let ants_phase = ctx.input(|i| (i.time * 18.0 % 14.0) as f32);
        let to_screen_pt =
            |c: (f32, f32)| img_rect.min + Vec2::new(c.0 * self.zoom, c.1 * self.zoom);
        let ants_outline = |painter: &egui::Painter, pts: &[(f32, f32)]| {
            let sp: Vec<egui::Pos2> = pts.iter().map(|&c| to_screen_pt(c)).collect();
            paint_marching_polyline(painter, &sp, true, ants_phase);
        };
        if let Some((a, b)) = &self.select_draft {
            let r = Self::normalize_drag(*a, *b, false);
            if r.w > 0 && r.h > 0 {
                if self.select_shape == SelectionShape::Ellipse {
                    if let Some(s) = Selection::ellipse(r) {
                        ants_outline(ui.painter(), &s.outline);
                    }
                } else {
                    let s = Selection::rect(r);
                    ants_outline(ui.painter(), &s.outline);
                }
            }
            ctx.request_repaint();
        }
        if !self.lasso_path.is_empty() {
            ants_outline(ui.painter(), &self.lasso_path.clone());
            ctx.request_repaint();
        }
        if !self.poly_points.is_empty() {
            // Open path + dots at anchors.
            let sp: Vec<egui::Pos2> = self.poly_points.iter().map(|&c| to_screen_pt(c)).collect();
            paint_marching_polyline(ui.painter(), &sp, false, ants_phase);
            for p in &sp {
                ui.painter().circle_filled(*p, 3.0, Color32::WHITE);
            }
            ctx.request_repaint();
        }
        if let Some(sel) = &self.selection {
            // Hide ants while a move drag is previewing (the pixels move).
            if self.move_op.is_none() {
                ants_outline(ui.painter(), &sel.outline);
                ctx.request_repaint_after(std::time::Duration::from_millis(120));
            }
        }
        // Crop rect overlay.
        if let Some(cr) = &self.crop_rect {
            let sr = egui::Rect::from_min_size(
                to_screen_pt((cr.x as f32, cr.y as f32)),
                Vec2::new(cr.w as f32 * self.zoom, cr.h as f32 * self.zoom),
            );
            ui.painter().rect_stroke(
                sr,
                0.0,
                egui::Stroke::new(2.0, Color32::from_rgb(0, 200, 255)),
                egui::StrokeKind::Middle,
            );
            paint_marching_polyline(
                ui.painter(),
                &[
                    sr.left_top(),
                    sr.right_top(),
                    sr.right_bottom(),
                    sr.left_bottom(),
                ],
                true,
                ants_phase,
            );
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }
        if let Some(p) = pointer_pos {
            if over_image && self.tool.brush_tool().is_some() && !self.panning {
                let d = self.brush.size * self.zoom;
                ui.painter().circle_stroke(
                    p,
                    (d * 0.5).clamp(2.0, 400.0),
                    egui::Stroke::new(1.5, Color32::WHITE),
                );
                ui.painter().circle_stroke(
                    p,
                    (d * 0.5).clamp(2.0, 400.0) + 1.0,
                    egui::Stroke::new(1.0, Color32::BLACK),
                );
            }
            if self.tool == Tool::Eyedropper && over_image {
                ui.painter()
                    .circle_stroke(p, 8.0, egui::Stroke::new(1.5, Color32::WHITE));
            }
        }

        ui.painter().text(
            available.left_bottom() + Vec2::new(8.0, -8.0),
            egui::Align2::LEFT_BOTTOM,
            format!(
                "{} x {} px @ {:.0}%",
                self.doc.width,
                self.doc.height,
                self.zoom * 100.0
            ),
            egui::FontId::proportional(12.0),
            Color32::from_gray(180),
        );

        if !self.doc_texture_ok() {
            self.mark_composite_dirty();
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(format!("{}x{}", self.doc.width, self.doc.height));
            ui.separator();
            ui.label(format!("{:.0}%", self.zoom * 100.0));
            ui.separator();
            match self.cursor_canvas {
                Some((x, y)) => {
                    ui.label(format!("x {x:.0}  y {y:.0}"));
                }
                None => {
                    ui.label("x —  y —");
                }
            }
            ui.separator();
            match self.last_pressure {
                Some(p) => {
                    let live = crate::pressure_available();
                    match self.pen_tilt {
                        Some((tx, ty)) if live => {
                            ui.label(format!("pressure {p:.2} pen tilt {tx:.0}/{ty:.0}"));
                        }
                        _ if live => {
                            ui.label(format!("pressure {p:.2} pen"));
                        }
                        _ => {
                            ui.label(format!("pressure {p:.2}"));
                        }
                    }
                }
                None => {
                    ui.label("pressure —");
                }
            }
            ui.separator();
            ui.label(format!(
                "Layer {} / {}",
                self.doc.active + 1,
                self.doc.layers.len()
            ));
            ui.separator();
            match &self.selection {
                Some(s) => {
                    ui.label(format!(
                        "sel {}x{} {} @ {},{}",
                        s.bounds.w,
                        s.bounds.h,
                        s.shape.name(),
                        s.bounds.x,
                        s.bounds.y
                    ));
                }
                None => {
                    ui.label("sel —");
                }
            }
            ui.separator();
            ui.label(self.status.clone());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(format!("{} undo", self.history.len()));
                if self.perf {
                    ui.separator();
                    ui.label(format!(
                        "{:.1}ms frame {:.1}ms comp {:.1}ms tex {}",
                        self.perf_frame_ms,
                        self.perf_comp_ms,
                        self.perf_tex_ms,
                        if cfg!(debug_assertions) {
                            "debug"
                        } else {
                            "release"
                        },
                    ))
                    .on_hover_text(
                        "Frame time + display composite/upload cost (moving averages). \
                         Comp ~= dirty-rect composite during strokes, full canvas otherwise.",
                    );
                }
            });
        });
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if self.show_welcome {
            egui::Window::new("Welcome to CanvasForge")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label("A focused raster painting studio for Windows.");
                    ui.separator();
                    ui.label("• Left-drag to paint · Middle-drag to pan · Wheel to zoom");
                    ui.label("• B brush · E eraser · L/U/O shapes · M select · V move · C crop");
                    ui.label("• I picker · H hand · [ ] brush size · Del clears selection");
                    ui.label("• Ctrl+Z undo · Ctrl+Shift+Z redo · Ctrl+S save");
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("Start painting").clicked() {
                            self.show_welcome = false;
                        }
                        if ui.button("New document…").clicked() {
                            self.show_welcome = false;
                            self.show_new_doc = true;
                        }
                        if ui.button("Open…").clicked() {
                            self.show_welcome = false;
                            if let Err(e) = self.do_open(ctx) {
                                if !matches!(e, ForgeError::Cancelled) {
                                    self.error = Some(e.to_string());
                                }
                            }
                        }
                    });
                    if !self.recent.is_empty() {
                        ui.separator();
                        ui.label("Recent:");
                        let recent = self.recent.clone();
                        for r in recent.iter().take(5) {
                            if ui.link(r).clicked() {
                                let p = PathBuf::from(r);
                                match self.open_path(&p, ctx) {
                                    Ok(()) => self.show_welcome = false,
                                    Err(e) => self.error = Some(e.to_string()),
                                }
                                break;
                            }
                        }
                    }
                });
        }

        if self.show_new_doc {
            egui::Window::new("New document")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Width");
                        ui.add(egui::DragValue::new(&mut self.new_w).range(1..=16384));
                        ui.label("Height");
                        ui.add(egui::DragValue::new(&mut self.new_h).range(1..=16384));
                    });
                    ui.checkbox(
                        &mut self.new_bg_white,
                        "White background (else transparent)",
                    );
                    ui.horizontal(|ui| {
                        for (w, h, name) in [
                            (1920, 1080, "HD"),
                            (2560, 1440, "QHD"),
                            (3840, 2160, "4K"),
                            (1080, 1080, "Square"),
                        ] {
                            if ui.small_button(name).clicked() {
                                self.new_w = w;
                                self.new_h = h;
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.button("Create").clicked() {
                            self.do_new_document(ctx);
                        }
                        if ui.button("Cancel").clicked() {
                            self.show_new_doc = false;
                        }
                    });
                });
        }

        if self.show_shortcuts {
            egui::Window::new("Keyboard shortcuts")
                .open(&mut self.show_shortcuts)
                .show(ctx, |ui| {
                    egui::Grid::new("shortcuts").show(ui, |ui| {
                        for (k, a) in [
                            ("B / P / E", "Brush / Pencil / Eraser"),
                            ("L / U / O", "Line / Rectangle / Ellipse (Shift: constrain)"),
                            ("G / I / H", "Fill / Picker / Hand"),
                            ("M / V / C", "Select / Move / Crop"),
                            ("Enter", "Close polygon / smooth selection"),
                            ("Del / Esc", "Delete selection / clear selection"),
                            ("Ctrl+C / X / V", "Copy / cut / paste selection"),
                            ("[  ]", "Brush size down / up"),
                            ("X", "Swap foreground / background"),
                            ("Ctrl+Z / Ctrl+Shift+Z", "Undo / redo"),
                            ("Ctrl+N / Ctrl+O", "New / open"),
                            ("Ctrl+S / Ctrl+Shift+S", "Save / save as"),
                            ("Ctrl++ / Ctrl+- / Ctrl+0", "Zoom in / out / 100%"),
                            ("Middle-drag / Space+drag", "Pan canvas"),
                            ("Mouse wheel", "Zoom toward cursor"),
                            ("Esc", "Close dialog"),
                        ] {
                            ui.monospace(k);
                            ui.label(a);
                            ui.end_row();
                        }
                    });
                });
        }

        if self.show_about {
            egui::Window::new("About CanvasForge")
                .open(&mut self.show_about)
                .show(ctx, |ui| {
                    ui.heading("CanvasForge 0.1.0");
                    ui.label("Professional-grade raster painting for Windows 10/11.");
                    ui.label(format!(
                        "Build: {} · egui/eframe 0.36 · sRGB working space (linear-light deferred).",
                        crate::platform::app_version()
                    ));
                    ui.label("Pressure uses real tablet data when the backend reports it; otherwise 1.0. Tilt not yet exposed.");
                    ui.separator();
                    ui.label("MIT OR Apache-2.0. See DEPENDENCIES.md for third-party licenses.");
                });
        }

        if let Some(pending) = self.confirm_pending.clone() {
            if pending == "confirm_exit" {
                egui::Window::new("Unsaved changes")
                    .collapsible(false)
                    .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                    .show(ctx, |ui| {
                        ui.label("You have unsaved changes. Save before exiting?");
                        ui.horizontal(|ui| {
                            if ui.button("Save & exit").clicked() {
                                match self.do_save() {
                                    Ok(()) => {
                                        let _ =
                                            std::fs::remove_file(crate::platform::recovery_file());
                                        self.exit_confirmed = true;
                                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                        self.confirm_pending = None;
                                    }
                                    Err(ForgeError::Cancelled) => {
                                        self.confirm_pending = None;
                                        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                                    }
                                    Err(e) => self.error = Some(e.to_string()),
                                }
                            }
                            if ui.button("Exit without saving").clicked() {
                                self.exit_confirmed = true;
                                self.confirm_pending = None;
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                            if ui.button("Cancel").clicked() {
                                self.confirm_pending = None;
                                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                            }
                        });
                    });
            }
        }
    }
}
