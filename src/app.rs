//! Doodl application: window, UI panels, canvas viewport, stroke loop.
//! Targets eframe/egui 0.36 (Panel + MenuBar + App::ui API).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::{Color32, ColorImage, TextureHandle, TextureOptions, Vec2};
use uuid::Uuid;

use crate::brush::{
    build_dabs, default_presets, mirror_dabs, BrushConfig, BrushPreset, BrushTip, BrushTool, Dab,
    MirrorMode,
};
use crate::common::{rgb_to_hsv, ForgeError, IRect};
use crate::document::{BelowCache, BlendMode, Document, Layer};
use crate::filters::FilterKind;
use crate::history::UndoStack;
use crate::liquify::{LiquifyMode, LiquifyWarp};
use crate::perspective;
use crate::smudge::Smudge;
use crate::selection::{
    composite_transformed, transformed_selection, xform_aabb, Selection, SelectionShape, Xform,
};

/// Which part of the crop rectangle a drag is grabbing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CropHandle {
    CornerNW,
    CornerNE,
    CornerSW,
    CornerSE,
    North,
    South,
    East,
    West,
    Move,
}

/// Hit-test the crop rectangle's handles in screen space. Edges/corners
/// win over the interior so a thin frame is still grabbable when zoomed out.
/// Returns `None` for presses outside the frame so they cannot shift it.
fn crop_hit_test(
    rect: &IRect,
    img_rect: egui::Rect,
    zoom: f32,
    p: egui::Pos2,
) -> Option<CropHandle> {
    let tol = 9.0 / zoom.max(0.05);
    let min = egui::pos2(
        img_rect.min.x + rect.x as f32 * zoom,
        img_rect.min.y + rect.y as f32 * zoom,
    );
    let max = egui::pos2(
        img_rect.min.x + (rect.x + rect.w as i32) as f32 * zoom,
        img_rect.min.y + (rect.y + rect.h as i32) as f32 * zoom,
    );
    let near_l = (p.x - min.x).abs() <= tol;
    let near_r = (p.x - max.x).abs() <= tol;
    let near_t = (p.y - min.y).abs() <= tol;
    let near_b = (p.y - max.y).abs() <= tol;
    match (near_l, near_r, near_t, near_b) {
        (true, _, true, _) => Some(CropHandle::CornerNW),
        (_, true, true, _) => Some(CropHandle::CornerNE),
        (true, _, _, true) => Some(CropHandle::CornerSW),
        (_, true, _, true) => Some(CropHandle::CornerSE),
        (true, _, _, _) => Some(CropHandle::West),
        (_, true, _, _) => Some(CropHandle::East),
        (_, _, true, _) => Some(CropHandle::North),
        (_, _, _, true) => Some(CropHandle::South),
        _ => {
            if p.x > min.x && p.x < max.x && p.y > min.y && p.y < max.y {
                Some(CropHandle::Move)
            } else {
                None
            }
        }
    }
}

/// Apply a crop-handle drag from `from` to `to` (canvas pixel coords),
/// keeping the rect at least 1x1. Document clamping happens in the caller.
fn crop_adjust(rect: IRect, handle: CropHandle, from: (f32, f32), to: (f32, f32)) -> IRect {
    let dx = (to.0 - from.0).round() as i32;
    let dy = (to.1 - from.1).round() as i32;
    let (mut nx0, mut ny0) = (rect.x, rect.y);
    let (mut nx1, mut ny1) = (rect.x + rect.w as i32, rect.y + rect.h as i32);
    match handle {
        CropHandle::Move => {
            nx0 += dx;
            ny0 += dy;
            nx1 += dx;
            ny1 += dy;
        }
        CropHandle::CornerNW => {
            nx0 += dx;
            ny0 += dy;
        }
        CropHandle::CornerNE => {
            nx1 += dx;
            ny0 += dy;
        }
        CropHandle::CornerSW => {
            nx0 += dx;
            ny1 += dy;
        }
        CropHandle::CornerSE => {
            nx1 += dx;
            ny1 += dy;
        }
        CropHandle::West => nx0 += dx,
        CropHandle::East => nx1 += dx,
        CropHandle::North => ny0 += dy,
        CropHandle::South => ny1 += dy,
    }
    // Never degenerate: push the moving edge past the fixed one.
    if nx1 <= nx0 {
        if matches!(
            handle,
            CropHandle::CornerNW | CropHandle::CornerSW | CropHandle::West | CropHandle::Move
        ) {
            nx0 = nx1 - 1;
        } else {
            nx1 = nx0 + 1;
        }
    }
    if ny1 <= ny0 {
        if matches!(
            handle,
            CropHandle::CornerNW | CropHandle::CornerNE | CropHandle::North | CropHandle::Move
        ) {
            ny0 = ny1 - 1;
        } else {
            ny1 = ny0 + 1;
        }
    }
    IRect::new(nx0, ny0, (nx1 - nx0) as u32, (ny1 - ny0) as u32)
}

/// Keep a crop rect inside the document: clamp its size to the document and
/// its position so it always fits. Never rejects (an off-canvas edit simply
/// stops at the edge instead of cancelling).
fn crop_clamp_to_doc(r: IRect, dw: u32, dh: u32) -> IRect {
    let w = (r.w as i32).min(dw as i32).max(1);
    let h = (r.h as i32).min(dh as i32).max(1);
    let x = r.x.clamp(0, (dw as i32 - w).max(0));
    let y = r.y.clamp(0, (dh as i32 - h).max(0));
    IRect::new(x, y, w as u32, h as u32)
}

/// Color picker model for the right-panel Color section.
/// The hue wheel is always shown as a ring around the picker
/// (no way to hide it), so there is no standalone "Wheel" mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColorMode {
    Square,
    Triangle,
}

/// Which region of the color wheel a pointer press landed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ColorZone {
    /// Hue annulus around the outside.
    Ring,
    /// Saturation/value square or triangle in the middle.
    Picker,
}

/// Which region of the wheel a press at `p` fell in, relative to the wheel's
/// `center` and its full width `outer`. The split sits in the empty gutter
/// between the two controls: the picker's corners reach ~0.62 of the radius,
/// the ring starts at 0.79 (see `hue_ring_image`), so 0.70 never misclassifies
/// an honest press — and because it is only ever asked about the PRESS point,
/// a drag that crosses into the other region keeps its zone.
pub(crate) fn color_zone_at(p: egui::Pos2, center: egui::Pos2, outer: f32) -> ColorZone {
    let dx = p.x - center.x;
    let dy = p.y - center.y;
    let r = (dx * dx + dy * dy).sqrt() / (outer * 0.5).max(1.0);
    if r >= 0.70 {
        ColorZone::Ring
    } else {
        ColorZone::Picker
    }
}

/// App theme: drives egui visuals and the canvas checker tones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum Theme {
    Dark,
    Light,
}

/// GPU rendering backend preference (applied on next launch).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum RendererChoice {
    Auto,
    OpenGl,
    Wgpu,
}

/// Transparency checker style for the canvas backdrop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CheckerStyle {
    /// Flat theme-coloured background.
    Off,
    Dark,
    Light,
}

/// Persisted app settings (Edit > Settings).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(crate) struct AppSettings {
    pub(crate) theme: Theme,
    pub(crate) checkerboard: bool,
    pub(crate) reduce_motion: bool,
    pub(crate) renderer: RendererChoice,
    /// Preferred GPU name ("" = automatic).
    pub(crate) preferred_gpu: String,
    /// Shows the pressure tuning controls in the brush panel.
    pub(crate) show_pressure_controls: bool,
    /// Shows what you are editing in Discord (Rich Presence).
    pub(crate) discord_rpc: bool,
    /// Keyboard shortcut overrides (Edit > Keyboard shortcuts).
    pub(crate) keymap: crate::keymap::Keymap,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: Theme::Dark,
            checkerboard: true,
            reduce_motion: false,
            renderer: RendererChoice::Auto,
            preferred_gpu: String::new(),
            show_pressure_controls: false,
            discord_rpc: true,
            keymap: crate::keymap::Keymap::default(),
        }
    }
}

/// One detected display adapter.
#[derive(Debug, Clone)]
struct GpuInfo {
    name: String,
    /// Reported dedicated video memory in bytes (driver-queried).
    vram: u64,
}

impl ColorMode {
    fn name(&self) -> &'static str {
        match self {
            Self::Square => "Square",
            Self::Triangle => "Triangle",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExportFormat {
    Png,
    Jpeg,
}

/// A save or export writing on a worker thread. The UI keeps running and
/// `poll_bg_job` applies the outcome once the thread reports back.
struct BgJob {
    rx: std::sync::mpsc::Receiver<Result<(), String>>,
    kind: BgJobKind,
}

enum BgJobKind {
    Save { path: PathBuf },
    Export { path: PathBuf },
}

/// One-click Edit → Filters entries. Parameters are fixed; a settings dialog
/// can come later.
const FILTER_PRESETS: [(&str, crate::filters::FilterKind); 8] = [
    ("Blur (2 px)", crate::filters::FilterKind::GaussianBlur { radius: 2.0 }),
    (
        "Sharpen",
        crate::filters::FilterKind::Sharpen { amount: 1.0, radius: 1.0 },
    ),
    (
        "Add noise",
        crate::filters::FilterKind::Noise { amount: 0.15, monochrome: false, seed: 1 },
    ),
    (
        "Saturation +25",
        crate::filters::FilterKind::HueSaturation { hue: 0.0, saturation: 25.0, lightness: 0.0 },
    ),
    (
        "Brightness +10",
        crate::filters::FilterKind::BrightnessContrast { brightness: 10.0, contrast: 0.0 },
    ),
    (
        "Contrast +20",
        crate::filters::FilterKind::BrightnessContrast { brightness: 0.0, contrast: 20.0 },
    ),
    ("Desaturate", crate::filters::FilterKind::Desaturate),
    ("Invert", crate::filters::FilterKind::Invert),
];

/// An open adjustment-layer editor. `before` is the filter the layer had when
/// the editor opened: Cancel restores it, and Done commits the difference as
/// one undo step.
#[derive(Debug, Clone, Copy)]
struct AdjustEdit {
    id: Uuid,
    before: FilterKind,
}

/// Sliders for one pointwise adjustment. Ranges match `filters::apply`.
fn adjust_controls(ui: &mut egui::Ui, kind: &mut FilterKind) {
    match kind {
        FilterKind::BrightnessContrast { brightness, contrast } => {
            ui.add(egui::Slider::new(brightness, -100.0..=100.0).text("Brightness"));
            ui.add(egui::Slider::new(contrast, -100.0..=100.0).text("Contrast"));
        }
        FilterKind::HueSaturation { hue, saturation, lightness } => {
            ui.add(egui::Slider::new(hue, -180.0..=180.0).text("Hue"));
            ui.add(egui::Slider::new(saturation, -100.0..=100.0).text("Saturation"));
            ui.add(egui::Slider::new(lightness, -100.0..=100.0).text("Lightness"));
        }
        FilterKind::Levels { black, white, gamma } => {
            ui.add(egui::Slider::new(black, 0..=254).text("Input black"));
            ui.add(egui::Slider::new(white, 1..=255).text("Input white"));
            // Keep the input range non-empty; the filter ignores inverted ranges.
            if *white <= *black {
                *white = black.saturating_add(1);
            }
            ui.add(egui::Slider::new(gamma, 0.1..=4.0).logarithmic(true).text("Gamma"));
        }
        FilterKind::Invert | FilterKind::Desaturate => {
            ui.label("No settings for this adjustment.");
        }
        _ => {
            ui.label("Not an adjustment filter.");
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
    Gradient,
    MagicWand,
    Smudge,
    Liquify,
    Text,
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
            Self::Gradient => "Gradient (D)",
            Self::MagicWand => "Magic wand (W)",
            Self::Smudge => "Smudge (F)",
            Self::Liquify => "Liquify (Q)",
            Self::Text => "Text (T)",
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
            Self::Gradient => "D",
            Self::MagicWand => "W",
            Self::Smudge => "F",
            Self::Liquify => "Q",
            Self::Text => "T",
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
            Self::Gradient => egui::include_image!("../assets/icons/gradient.svg"),
            Self::MagicWand => egui::include_image!("../assets/icons/wand.svg"),
            Self::Smudge => egui::include_image!("../assets/icons/smudge.svg"),
            Self::Liquify => egui::include_image!("../assets/icons/liquify.svg"),
            Self::Text => egui::include_image!("../assets/icons/text.svg"),
            Self::Eyedropper => egui::include_image!("../assets/icons/picker.svg"),
            Self::RectSelect => egui::include_image!("../assets/icons/select.svg"),
            Self::Move => egui::include_image!("../assets/icons/move.svg"),
            Self::Crop => egui::include_image!("../assets/icons/crop.svg"),
            Self::Hand => egui::include_image!("../assets/icons/hand.svg"),
        }
    }

    /// Tools that change layer pixels over a drag without using the brush engine.
    fn is_pixel_stroke(&self) -> bool {
        matches!(self, Self::Smudge | Self::Liquify)
    }

    fn is_shape(&self) -> bool {
        matches!(self, Self::Line | Self::Rectangle | Self::Ellipse | Self::Gradient)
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

fn liquify_mode_label(mode: LiquifyMode) -> &'static str {
    match mode {
        LiquifyMode::Push => "Push",
        LiquifyMode::TwirlCw => "Twirl clockwise",
        LiquifyMode::TwirlCcw => "Twirl counter-clockwise",
        LiquifyMode::Bloat => "Bloat",
        LiquifyMode::Pucker => "Pucker",
    }
}

/// Engine state for an open smudge or liquify stroke.
enum PixelEngine {
    Smudge { engine: Smudge, strength: f32 },
    Liquify { warp: LiquifyWarp, mode: LiquifyMode, strength: f32 },
}

/// Font used for text tool layout. The bundled UI font keeps the preview and the
/// placed pixels in the same face. Empty when the bundle is missing, which the
/// text tool reports as an error.
fn ui_font_bytes() -> &'static [u8] {
    static BYTES: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    BYTES.get_or_init(|| {
        egui::FontDefinitions::default()
            .font_data
            .remove("Ubuntu-Light")
            .map(|f| f.font.to_vec())
            .unwrap_or_default()
    })
}

/// Text being typed with the text tool. It stays editable until it is committed
/// onto the active layer.
struct TextDraft {
    /// Top-left canvas pixel of the text block.
    anchor: (i32, i32),
    text: String,
    size: f32,
    color: [u8; 3],
}

/// A smudge or liquify stroke in progress. Pixels change live on the layer;
/// `before_full` keeps the pre-stroke pixels for undo and for clipping.
struct PixelStroke {
    layer_idx: usize,
    before_full: Vec<u8>,
    /// Canvas-sized selection coverage, or None when nothing is selected.
    mask: Option<Vec<u8>>,
    alpha_lock: bool,
    /// Union of every rect touched so far, used for the undo diff.
    dirty: Option<IRect>,
    last: (f32, f32),
    radius: f32,
    engine: PixelEngine,
}

/// Pixel rect `(x0, y0, x1, y1)` covering a disc, clamped to the canvas.
fn disc_rect(x: f32, y: f32, r: f32, w: usize, h: usize) -> (usize, usize, usize, usize) {
    let x0 = ((x - r).floor().max(0.0) as usize).min(w);
    let y0 = ((y - r).floor().max(0.0) as usize).min(h);
    let x1 = (((x + r).ceil() + 1.0).max(0.0) as usize).min(w).max(x0);
    let y1 = (((y + r).ceil() + 1.0).max(0.0) as usize).min(h).max(y0);
    (x0, y0, x1, y1)
}

fn rect_to_irect(rc: (usize, usize, usize, usize)) -> IRect {
    IRect::new(rc.0 as i32, rc.1 as i32, (rc.2 - rc.0) as u32, (rc.3 - rc.1) as u32)
}

/// Restores pixels outside the selection inside `rc` from `before`.
fn restore_outside_mask(
    px: &mut [u8],
    before: &[u8],
    w: usize,
    rc: (usize, usize, usize, usize),
    mask: Option<&[u8]>,
) {
    let Some(mask) = mask else { return };
    for y in rc.1..rc.3 {
        for x in rc.0..rc.2 {
            let i = y * w + x;
            if mask.get(i).copied().unwrap_or(0) == 0 {
                let o = i * 4;
                px[o..o + 4].copy_from_slice(&before[o..o + 4]);
            }
        }
    }
}

struct ActiveStroke {
    layer_idx: usize,
    before_full: Vec<u8>,
    bounds: Option<IRect>,
    /// Max alpha laid so far per canvas pixel (see `brush::stamp_dab`).
    cover: Vec<u8>,
    last_canvas: (f32, f32),
    last_pressure: f32,
    smoothed: (f32, f32),
    /// Raw input trail for the windowed stabilizer (capped).
    trail: Vec<(f32, f32)>,
    /// True if any dab was laid with the pen's eraser end.
    pen_erase: bool,
    /// Arc length laid so far and the last dab centre, for the start ease.
    arc: f32,
    arc_pos: (f32, f32),
    /// Blend length for the start ease and end taper (see `stroke_ease_len`).
    ease_len: f32,
    /// The last dab laid, which the end taper continues from.
    last_dab: Option<Dab>,
    /// Mask-paint mode: the layer mask before the stroke (one byte per pixel).
    mask_before: Vec<u8>,
    /// Mask-paint mode: full-canvas RGBA scratch with R=G=B=mask value and
    /// A=255. Dabs are stamped here and their R channel is copied to the mask.
    mask_px: Option<Vec<u8>>,
}

/// Width of the canvas rulers in px (the strip reserved on the top and left).
const RULER_W: f32 = 26.0;
/// Licence texts compiled into the exe so a single-file build carries them.
const THIRD_PARTY_LICENSES: &str = include_str!("../THIRD_PARTY_LICENSES.md");
const DOODL_LICENSE_MIT: &str = include_str!("../LICENSE-MIT");
const DOODL_LICENSE_APACHE: &str = include_str!("../LICENSE-APACHE");

/// Tab names for the New document presets, in display order.
const NEW_DOC_GROUPS: [&str; 4] = ["Screens", "Social", "Print", "Art"];

/// (tab, name, width, height) in pixels. Print sizes are at 300 dpi.
const NEW_DOC_PRESETS: &[(&str, &str, u32, u32)] = &[
    ("Screens", "HD", 1920, 1080),
    ("Screens", "QHD", 2560, 1440),
    ("Screens", "4K UHD", 3840, 2160),
    ("Screens", "Laptop", 1440, 900),
    ("Screens", "Ultrawide", 3440, 1440),
    ("Screens", "Phone", 1080, 2400),
    ("Screens", "Tablet", 2048, 1536),
    ("Social", "Instagram post", 1080, 1080),
    ("Social", "Instagram story", 1080, 1920),
    ("Social", "YouTube thumb", 1280, 720),
    ("Social", "X header", 1500, 500),
    ("Social", "Facebook cover", 1640, 624),
    ("Social", "Twitch banner", 1200, 480),
    ("Social", "Pinterest pin", 1000, 1500),
    ("Print", "A4", 2480, 3508),
    ("Print", "A5", 1748, 2480),
    ("Print", "A3", 3508, 4961),
    ("Print", "US Letter", 2550, 3300),
    ("Print", "Postcard 4x6", 1200, 1800),
    ("Print", "Photo 5x7", 1500, 2100),
    ("Art", "Square", 2048, 2048),
    ("Art", "Concept 3:2", 3000, 2000),
    ("Art", "Storyboard 4:3", 1024, 768),
    ("Art", "Comic page", 2000, 3000),
    ("Art", "Manga B5", 1816, 2578),
];

/// Clickable preset tile: a to-scale rectangle of the canvas size, its name
/// and its pixel size. Returns true when clicked.
fn preset_tile(ui: &mut egui::Ui, name: &str, w: u32, h: u32, selected: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(132.0, 124.0), egui::Sense::click());
    let visuals = ui.visuals().clone();
    let bg = if selected {
        visuals.selection.bg_fill
    } else if resp.hovered() {
        visuals.widgets.hovered.bg_fill
    } else {
        visuals.faint_bg_color
    };
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 6.0, bg);

    // Fit the canvas aspect into a 116×80 well so relative sizes read at a glance.
    let well = egui::Rect::from_min_size(rect.min + egui::vec2(8.0, 8.0), egui::vec2(116.0, 80.0));
    let aspect = w as f32 / h as f32;
    let (bw, bh) = if aspect >= 116.0 / 80.0 {
        (116.0, 116.0 / aspect)
    } else {
        (80.0 * aspect, 80.0)
    };
    let mock = egui::Rect::from_center_size(well.center(), egui::vec2(bw, bh));
    painter.rect_filled(mock, 2.0, egui::Color32::WHITE);
    painter.rect_stroke(
        mock,
        2.0,
        egui::Stroke::new(1.0, visuals.text_color()),
        egui::StrokeKind::Inside,
    );

    let text_color = if selected {
        visuals.selection.stroke.color
    } else {
        visuals.text_color()
    };
    painter.text(
        egui::pos2(rect.center().x, rect.bottom() - 32.0),
        egui::Align2::CENTER_CENTER,
        name,
        egui::FontId::proportional(12.0),
        text_color,
    );
    painter.text(
        egui::pos2(rect.center().x, rect.bottom() - 16.0),
        egui::Align2::CENTER_CENTER,
        format!("{w} x {h} px"),
        egui::FontId::proportional(11.0),
        text_color,
    );
    resp.clicked()
}

/// Decodes the start-screen artwork, downscaled so it costs little memory.
fn welcome_art_image() -> Option<egui::ColorImage> {
    const ART: &[u8] = include_bytes!("../assets/icons/image 1.png");
    let img = image::load_from_memory(ART).ok()?.resize(512, 768, image::imageops::FilterType::Lanczos3);
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [w as usize, h as usize],
        rgba.as_raw(),
    ))
}

/// An imported reference picture drawn over the canvas. Display only: it is
/// not composited into layers, saved, or exported.
pub struct ReferenceImage {
    tex: TextureHandle,
    /// Top-left in canvas px.
    pos: (f32, f32),
    scale: f32,
    opacity: f32,
    visible: bool,
    /// While on, a canvas drag moves the reference instead of driving tools.
    move_mode: bool,
    /// Locked references ignore move drags and can't be nudged by the X/Y fields.
    locked: bool,
}

impl ReferenceImage {
    /// On-canvas size in canvas px, after scale.
    fn size(&self) -> (f32, f32) {
        let [w, h] = self.tex.size();
        (w as f32 * self.scale, h as f32 * self.scale)
    }
}

/// Canvas px between ruler labels: the smallest 1-2-5 step that keeps labels
/// at least 48 screen px apart.
fn ruler_step(zoom: f32) -> u32 {
    const STEPS: [u32; 12] = [1, 2, 5, 10, 20, 50, 100, 200, 500, 1000, 2000, 5000];
    STEPS
        .into_iter()
        .find(|&s| s as f32 * zoom >= 48.0)
        .unwrap_or(5000)
}

/// Authored rotation of the brush tip when it turns with the stroke. Mirror
/// copies only reflect a heading for such tips; others keep their angle.
fn turning_tip_rot(tip: Option<&BrushTip>) -> Option<f32> {
    tip.filter(|t| t.valid() && t.turns_with_stroke())
        .map(|t| t.rotation)
}

/// Stamps `dabs` into a layer, growing `bounds` by each dab's extent. Returns
/// the union of this call's extents for a partial display refresh.
#[allow(clippy::too_many_arguments)]
fn stamp_dabs(
    pixels: &mut [u8],
    w: u32,
    h: u32,
    dabs: &[Dab],
    tip: Option<&BrushTip>,
    clip: Option<&Selection>,
    cover: &mut [u8],
    bounds: &mut Option<IRect>,
) -> Option<IRect> {
    let mut local: Option<IRect> = None;
    for d in dabs {
        crate::brush::stamp_dab(pixels, w, h, d, tip, clip, Some(&mut *cover));
        let (ex, ey) = crate::brush::dab_extent(d, tip);
        let x0 = (d.x - ex).floor() as i32 - 1;
        let y0 = (d.y - ey).floor() as i32 - 1;
        let x1 = (d.x + ex).ceil() as i32 + 1;
        let y1 = (d.y + ey).ceil() as i32 + 1;
        let dr = IRect::new(x0, y0, (x1 - x0) as u32, (y1 - y0) as u32);
        *bounds = Some(match *bounds {
            Some(b) => b.union(&dr),
            None => dr,
        });
        local = Some(match local {
            Some(b) => b.union(&dr),
            None => dr,
        });
    }
    local
}

/// Stamps a stroke's dabs. Normally that is the layer's pixels. In mask-paint
/// mode the dabs go to the mask scratch (eraser flags cleared, since painting
/// white is what reveals) and the touched rect is copied back to the mask.
#[allow(clippy::too_many_arguments)]
fn stamp_stroke(
    st: &mut ActiveStroke,
    layer: &mut Layer,
    w: u32,
    h: u32,
    dabs: &[Dab],
    tip: Option<&BrushTip>,
    clip: Option<&Selection>,
) -> Option<IRect> {
    let Some(mpx) = st.mask_px.as_mut() else {
        let local = stamp_dabs(
            &mut layer.pixels,
            w,
            h,
            dabs,
            tip,
            clip,
            &mut st.cover,
            &mut st.bounds,
        );
        if layer.alpha_lock {
            if let Some(r) = local.and_then(|r| r.clamp(w, h)) {
                restore_alpha(&mut layer.pixels, &st.before_full, w, r);
            }
        }
        return local;
    };
    let painted: Vec<Dab> = dabs.iter().map(|d| Dab { eraser: false, ..*d }).collect();
    let local = stamp_dabs(
        mpx,
        w,
        h,
        &painted,
        tip,
        clip,
        &mut st.cover,
        &mut st.bounds,
    );
    if let (Some(r), Some(mask)) = (local.and_then(|r| r.clamp(w, h)), layer.mask.as_mut()) {
        for ry in 0..r.h as usize {
            let row = (r.y as usize + ry) * w as usize + r.x as usize;
            for i in row..row + r.w as usize {
                mask[i] = mpx[i * 4];
            }
        }
    }
    local
}

/// Alpha lock: keeps each pixel's alpha from `before` inside `r`. Fully
/// transparent pixels are restored whole, so paint cannot appear on them.
fn restore_alpha(pixels: &mut [u8], before: &[u8], w: u32, r: IRect) {
    if before.len() != pixels.len() {
        return;
    }
    let w = w as usize;
    for ry in 0..r.h as usize {
        let row = (r.y as usize + ry) * w + r.x as usize;
        for i in row..row + r.w as usize {
            let p = i * 4;
            if before[p + 3] == 0 {
                pixels[p..p + 4].copy_from_slice(&before[p..p + 4]);
            } else {
                pixels[p + 3] = before[p + 3];
            }
        }
    }
}

/// Copies the `r` rect out of a one-byte-per-pixel plane `w` pixels wide.
fn crop_plane(plane: &[u8], w: u32, r: IRect) -> Vec<u8> {
    let w = w as usize;
    let mut out = Vec::with_capacity(r.w as usize * r.h as usize);
    for ry in 0..r.h as usize {
        let row = (r.y as usize + ry) * w + r.x as usize;
        out.extend_from_slice(&plane[row..row + r.w as usize]);
    }
    out
}

/// Direction the hand was moving at lift, from the raw trail. `None` when the
/// pen has stopped, so no tail is invented for a stationary stroke.
fn stroke_heading(trail: &[(f32, f32)]) -> Option<(f32, f32)> {
    let end = *trail.last()?;
    trail.iter().rev().skip(1).find_map(|p| {
        let d = (end.0 - p.0, end.1 - p.1);
        (d.0 * d.0 + d.1 * d.1 >= 4.0).then_some(d)
    })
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

/// Free-transform session on the active selection, opened automatically while
/// a rectangle selection exists. The selection stays as `origin` until commit;
/// each frame the layer is rebuilt from `before_full` plus `src` placed through `xf`.
struct XformOp {
    layer_idx: usize,
    tool: Tool,
    before_full: Vec<u8>,
    origin: Selection,
    /// Masked selection pixels, bounds-sized.
    src: Vec<u8>,
    /// Half the source size, in canvas pixels.
    half: (f32, f32),
    start: Xform,
    xf: Xform,
    drag: Option<XformDrag>,
    /// Canvas rect whose pixels may differ from `before_full`. Outside it the
    /// layer is untouched, so each frame only restores and recomposites this area.
    drawn: IRect,
    /// Straight-alpha copy of `src` uploaded once; the drag previews it as a
    /// textured quad so the document is only rewritten on commit.
    tex: Option<TextureHandle>,
    /// False when the selection is too large for a texture; the document is
    /// then rewritten every frame instead.
    gpu: bool,
}

/// Largest selection side previewed on the GPU. Above this the layer is
/// recomposited per frame instead.
const XFORM_GPU_MAX_SIDE: u32 = 8192;

/// Free-distort (perspective) session on the active selection, or the whole
/// layer when nothing is selected. Corners are canvas pixels in TL, TR, BR, BL
/// order. The warp runs once per drag frame only when the selection is too large
/// for a texture; otherwise the drag previews a subdivided textured mesh and the
/// warp runs on commit.
struct PerspOp {
    layer_idx: usize,
    tool: Tool,
    before_full: Vec<u8>,
    origin: Selection,
    /// Masked selection pixels, bounds-sized.
    src: Vec<u8>,
    start: [(f32, f32); 4],
    corners: [(f32, f32); 4],
    drag: Option<PerspDrag>,
    /// Canvas rect whose pixels may differ from `before_full`.
    drawn: IRect,
    tex: Option<TextureHandle>,
    gpu: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum PerspDrag {
    Corner(usize),
    /// `last` is the cursor position the translation has been applied up to.
    Body { last: (f32, f32) },
}

/// Subdivisions per side of the perspective preview mesh.
const PERSP_GRID: usize = 24;

fn persp_bounds_corners(b: IRect) -> [(f32, f32); 4] {
    let (x0, y0) = (b.x as f32, b.y as f32);
    let (x1, y1) = (x0 + b.w as f32, y0 + b.h as f32);
    [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum XformGrab {
    Body,
    Rotate,
    /// Edge or corner; each axis is -1, 0 or 1.
    Handle(i8, i8),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum XformDrag {
    Move {
        grab: (f32, f32),
        start_pos: (f32, f32),
    },
    /// The opposite side stays pinned at `anchor`.
    Scale {
        ax: i8,
        ay: i8,
        anchor: (f32, f32),
        s0: (f32, f32),
    },
    Rotate {
        start_angle: f32,
        start_rot: f32,
    },
}

const XFORM_TOL_PX: f32 = 8.0;
const XFORM_ROT_GAP_PX: f32 = 24.0;
const XFORM_MIN_SCALE: f32 = 0.02;
const XFORM_SNAP_RAD: f32 = std::f32::consts::PI / 12.0;

/// Canvas position of the box point at axis fractions `ax`, `ay` (-1..=1).
fn xform_point(xf: &Xform, half: (f32, f32), ax: f32, ay: f32) -> (f32, f32) {
    xf.offset_to_canvas((ax * half.0 * xf.scale.0, ay * half.1 * xf.scale.1))
}

/// Carries the original selection outline through the box transform, so an
/// ellipse or lasso shows its real shape while it moves.
fn xform_outline(xf: &Xform, src_centre: (f32, f32), outline: &[(f32, f32)]) -> Vec<(f32, f32)> {
    outline
        .iter()
        .map(|&(x, y)| {
            xf.offset_to_canvas((
                (x - src_centre.0) * xf.scale.0,
                (y - src_centre.1) * xf.scale.1,
            ))
        })
        .collect()
}

/// The rotate knob sits `gap` canvas px above the top edge.
fn xform_knob(xf: &Xform, half: (f32, f32), gap: f32) -> (f32, f32) {
    xf.offset_to_canvas((0.0, -half.1 * xf.scale.1 - gap))
}

fn xform_grab_at(
    xf: &Xform,
    half: (f32, f32),
    p: (f32, f32),
    tol: f32,
    gap: f32,
) -> Option<XformGrab> {
    let dist = |a: (f32, f32)| ((a.0 - p.0).powi(2) + (a.1 - p.1).powi(2)).sqrt();
    if dist(xform_knob(xf, half, gap)) <= tol {
        return Some(XformGrab::Rotate);
    }
    let mut best: Option<(f32, XformGrab)> = None;
    for ay in -1i8..=1 {
        for ax in -1i8..=1 {
            if ax == 0 && ay == 0 {
                continue;
            }
            let d = dist(xform_point(xf, half, ax as f32, ay as f32));
            if d <= tol && best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, XformGrab::Handle(ax, ay)));
            }
        }
    }
    if let Some((_, g)) = best {
        return Some(g);
    }
    let o = xf.canvas_to_offset(p);
    if o.0.abs() <= half.0 * xf.scale.0 && o.1.abs() <= half.1 * xf.scale.1 {
        Some(XformGrab::Body)
    } else {
        None
    }
}

fn xform_start_drag(
    xf: &Xform,
    half: (f32, f32),
    grab: XformGrab,
    p: (f32, f32),
) -> XformDrag {
    match grab {
        XformGrab::Rotate => XformDrag::Rotate {
            start_angle: (p.1 - xf.pos.1).atan2(p.0 - xf.pos.0),
            start_rot: xf.rot,
        },
        XformGrab::Handle(ax, ay) => XformDrag::Scale {
            ax,
            ay,
            anchor: xform_point(xf, half, -(ax as f32), -(ay as f32)),
            s0: xf.scale,
        },
        XformGrab::Body => XformDrag::Move {
            grab: p,
            start_pos: xf.pos,
        },
    }
}

/// Transform after the cursor is at `p`. Scaling reads the cursor against the
/// pinned anchor, so the result depends only on where the pointer is.
fn xform_drag_to(
    xf: &Xform,
    drag: XformDrag,
    half: (f32, f32),
    p: (f32, f32),
    shift: bool,
) -> Xform {
    match drag {
        XformDrag::Move { grab, start_pos } => Xform {
            pos: (start_pos.0 + p.0 - grab.0, start_pos.1 + p.1 - grab.1),
            ..*xf
        },
        XformDrag::Rotate {
            start_angle,
            start_rot,
        } => {
            let ang = (p.1 - xf.pos.1).atan2(p.0 - xf.pos.0);
            let mut rot = start_rot + (ang - start_angle);
            if shift {
                rot = (rot / XFORM_SNAP_RAD).round() * XFORM_SNAP_RAD;
            }
            Xform { rot, ..*xf }
        }
        XformDrag::Scale { ax, ay, anchor, s0 } => {
            let (c, s) = (xf.rot.cos(), xf.rot.sin());
            let (vx, vy) = (p.0 - anchor.0, p.1 - anchor.1);
            let (lx, ly) = (vx * c + vy * s, -vx * s + vy * c);
            let mut sx = if ax == 0 {
                s0.0
            } else {
                ax as f32 * lx / (2.0 * half.0)
            };
            let mut sy = if ay == 0 {
                s0.1
            } else {
                ay as f32 * ly / (2.0 * half.1)
            };
            sx = sx.abs().max(XFORM_MIN_SCALE);
            sy = sy.abs().max(XFORM_MIN_SCALE);
            if shift && ax != 0 && ay != 0 {
                let (rx, ry) = (sx / s0.0, sy / s0.1);
                let k = if (rx - 1.0).abs() >= (ry - 1.0).abs() {
                    rx
                } else {
                    ry
                };
                sx = (s0.0 * k).max(XFORM_MIN_SCALE);
                sy = (s0.1 * k).max(XFORM_MIN_SCALE);
            }
            let (ox, oy) = (-(ax as f32) * half.0 * sx, -(ay as f32) * half.1 * sy);
            let pos = (anchor.0 - (ox * c - oy * s), anchor.1 - (ox * s + oy * c));
            Xform {
                pos,
                scale: (sx, sy),
                ..*xf
            }
        }
    }
}

/// Cached layer thumbnail for the Layers panel.
struct ThumbEntry {
    gen: u64,
    tex: TextureHandle,
    size: Vec2,
}

pub struct DoodlApp {
    doc: Document,
    history: UndoStack,
    tool: Tool,
    brush: BrushConfig,
    fg: [u8; 4],
    bg: [u8; 4],
    presets: Vec<BrushPreset>,
    /// Imported presets: preset name -> source pack (file stem), for
    /// folder grouping in the brush selector.
    preset_sources: HashMap<String, String>,
    /// Packs the user has collapsed in the brush selector.
    collapsed_packs: HashSet<String>,
    /// Per-preset stroke preview cache: preset name -> texture.
    preset_previews: HashMap<String, TextureHandle>,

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
    /// Paint-bucket colour tolerance in percent (0 = exact match only).
    fill_tolerance: f32,
    wand_contiguous: bool,
    /// Gradient tool's own colours (alpha allowed, so it can fade out).
    gradient_stops: Vec<(f32, [u8; 4])>,
    gradient_sel: usize,
    gradient_picker_open: bool,
    gradient_tiles: Vec<egui::TextureHandle>,
    gradient_radial: bool,
    /// Content height of the colour section, measured last frame.
    color_content_h: f32,
    /// Measured height of the brush controls block, so the brush list gets
    /// exactly the space the controls don't need.
    brush_controls_h: f32,
    text_draft: Option<TextDraft>,
    text_size: f32,
    /// Smudge strength, percent.
    smudge_strength: f32,
    liquify_mode: LiquifyMode,
    /// Liquify strength, percent.
    liquify_strength: f32,
    pixel_stroke: Option<PixelStroke>,
    /// Pointer position the hover outline last turned from, and that turn.
    hover_last: Option<(f32, f32)>,
    hover_angle: f32,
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
    /// Crop handle currently being dragged (canvas pixels).
    crop_handle: Option<CropHandle>,
    /// Crop drag anchor (canvas coords).
    crop_anchor: Option<(f32, f32)>,
    /// Crop rect as it was when the drag began. Each frame applies the total
    /// pointer offset to this snapshot, so the edit does not compound.
    crop_origin: Option<IRect>,
    clipboard: Option<Clipboard>,
    move_op: Option<MoveOp>,
    xform_op: Option<XformOp>,
    persp_op: Option<PerspOp>,
    active_preset: Option<String>,
    /// Imported brush tips (PNG stamps), persisted under the data dir.
    tips: Vec<BrushTip>,
    /// Layer thumbnail cache: layer id -> rendered thumb.
    thumbs: HashMap<Uuid, ThumbEntry>,
    /// Layer mask thumbnail cache: layer id -> rendered greyscale mask.
    mask_thumbs: HashMap<Uuid, ThumbEntry>,
    /// Active tip preview: (tip name, texture).
    tip_tex: Option<(String, TextureHandle)>,
    /// Stroke preview cache: (config signature, texture).
    preview_sig: u64,
    preview_tex: Option<TextureHandle>,
    /// Right-panel color picker model + cached picker textures.
    color_mode: ColorMode,
    /// Static hue ring shared by every picker model.
    ring_tex: Option<TextureHandle>,
    /// Pixel size the cached ring texture was generated for.
    ring_size: u32,
    /// Which part of the wheel a drag started in. Locked for the whole drag so
    /// a pointer that wanders near the ring can't hijack an inner-square drag.
    color_drag_zone: Option<ColorZone>,
    /// Authoritative H/S/V for the wheel (h in degrees, s/v in 0..=1).
    ///
    /// Deriving this from `fg` every frame loses the hue whenever the colour is
    /// grey/white/black (s or v = 0), and loses saturation at the white corner
    /// of the square — the marker would snap to the left edge and the hue ring
    /// would appear to do nothing. The wheel keeps its own state; external
    /// colour changes call `sync_picker_from_fg`.
    picker_hsv: (f32, f32, f32),
    /// Text in the history checkpoint-name box.
    history_name_draft: String,
    /// Document snapshot for a slider gesture in progress (blend/opacity in
    /// the layer context menu): captured on the first frame the slider is
    /// touched and turned into ONE undo entry when the button comes up.
    pending_undo_doc: Option<(&'static str, crate::document::Document)>,
    /// (model, hue bucket, picker size) -> cached picker texture.
    sv_tex: Option<(u8, u32, u32, TextureHandle)>,
    cursor_canvas: Option<(f32, f32)>,
    last_pressure: Option<f32>,
    panning: bool,
    /// True while the pen's inverted (eraser) end is in contact.
    pen_eraser: bool,
    /// Mirror painting mode. Strokes reflect across the axes below.
    mirror: MirrorMode,
    /// Canvas x of the vertical mirror axis; None = canvas centre.
    mirror_x: Option<f32>,
    /// Canvas y of the horizontal mirror axis; None = canvas centre.
    mirror_y: Option<f32>,
    /// Axis handle being dragged: true = vertical axis, false = horizontal.
    mirror_grab: Option<bool>,
    /// Paint-on-mask mode: brush/eraser strokes edit the active layer's mask
    /// instead of its pixels. Turned off automatically when it stops applying.
    mask_edit: bool,
    /// View aids. Not saved with the document.
    show_grid: bool,
    /// Grid cell size in canvas px.
    grid_size: u32,
    show_rulers: bool,
    /// Imported reference picture (display only, never saved or painted).
    reference: Option<ReferenceImage>,
    show_reference: bool,
    /// Canvas-px offset from the reference's top-left while move-dragging it.
    ref_grab: Option<(f32, f32)>,
    /// Latest pen tilt degrees, when the driver reports it.
    pen_tilt: Option<(f32, f32)>,
    /// True when the latest sample carries real pen pressure. Mouse input
    /// has none, so its strokes keep the configured size.
    pen_has_pressure: bool,
    /// Persisted app settings (theme, checkerboard, renderer, GPU).
    settings: AppSettings,
    /// Settings window open.
    show_settings: bool,
    /// Detected GPUs, probed lazily when Settings opens.
    gpu_list: Vec<GpuInfo>,
    gpu_list_loaded: bool,
    /// Previous frame's pointer-down-on-canvas state (z-order aware press
    /// edge for stroke start).
    prev_canvas_down: bool,
    /// Last frame a popup/menu was open; canvas input is blocked briefly
    /// after it closes so the dismiss-click can't leak into a stroke.
    popup_cooldown: Option<Instant>,

    current_path: Option<PathBuf>,
    /// Discord Rich Presence worker handle.
    discord: crate::discord::DiscordPresence,
    /// Start of this editing session, shown as "elapsed" in Discord.
    session_started_ms: i64,
    recent: Vec<String>,
    status: String,
    error: Option<String>,
    show_welcome: bool,
    show_brush_library: bool,
    show_shortcuts: bool,
    /// Action waiting for the next key press in the shortcuts window.
    rebinding: Option<crate::keymap::Action>,
    show_about: bool,
    show_export: bool,
    export_format: ExportFormat,
    export_scale_pct: u32,
    export_jpeg_quality: u8,
    show_licences: bool,
    /// 0 = third-party notices, 1 = Doodl MIT, 2 = Doodl Apache-2.0.
    licences_page: usize,
    show_new_doc: bool,
    /// Index into `NEW_DOC_GROUPS` for the active preset tab.
    new_doc_tab: usize,
    new_w: u32,
    new_h: u32,
    new_bg_white: bool,
    /// Start-screen artwork, decoded once on first show.
    welcome_art: Option<egui::TextureHandle>,
    confirm_pending: Option<String>,
    rename_target: Option<usize>,
    /// Adjustment layer open in the editor window, if any.
    adjust_edit: Option<AdjustEdit>,
    /// Layer being dragged to a new position in the layers list.
    layer_drag: Option<Uuid>,
    /// Set once the user confirms exit (with or without saving) so the
    /// close-request interceptor below stops re-cancelling the shutdown.
    exit_confirmed: bool,
    /// In-flight save or export on a worker thread, if any.
    bg_job: Option<BgJob>,
    /// Close the app once `bg_job` finishes (set when the user closes or
    /// picks "Save & exit" while a save is still writing).
    exit_after_job: bool,

    last_autosave: Instant,
    autosave_interval: Duration,
    frame_count: u64,
}

impl DoodlApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        crate::platform::ensure_dirs();
        egui_extras::install_image_loaders(&cc.egui_ctx);
        // Labels are selectable by default, so a click on a brush row would
        // highlight its text. Rows handle their own clicks instead.
        cc.egui_ctx.global_style_mut(|s| s.interaction.selectable_labels = false);

        let doc = Document::new(1920, 1080).expect("default dims valid");
        let composite = doc.composite();
        let display = composite_over_checker(&composite, doc.width, doc.height, CheckerStyle::Dark);
        let mut app = Self {
            doc,
            history: UndoStack::new(),
            tool: Tool::Brush,
            brush: BrushConfig::default(),
            fg: [20, 20, 20, 255],
            bg: [255, 255, 255, 255],
            presets: default_presets(),
            preset_sources: HashMap::new(),
            collapsed_packs: HashSet::new(),
            preset_previews: HashMap::new(),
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
            fill_tolerance: 5.0,
            wand_contiguous: true,
            gradient_stops: vec![(0.0, [255, 94, 98, 255]), (1.0, [92, 58, 255, 255])],
            gradient_sel: 0,
            gradient_picker_open: false,
            gradient_tiles: Vec::new(),
            gradient_radial: false,
            color_content_h: 0.0,
            brush_controls_h: 0.0,
            text_draft: None,
            text_size: 48.0,
            smudge_strength: 60.0,
            liquify_mode: LiquifyMode::Push,
            liquify_strength: 50.0,
            pixel_stroke: None,
            hover_last: None,
            hover_angle: 0.0,
            select_draft: None,
            select_shape: SelectionShape::Rect,
            lasso_path: Vec::new(),
            poly_points: Vec::new(),
            selection: None,
            crop_rect: None,
            crop_handle: None,
            crop_anchor: None,
            crop_origin: None,
            clipboard: None,
            move_op: None,
            xform_op: None,
            persp_op: None,
            active_preset: None,
            tips: load_tips(),
            thumbs: HashMap::new(),
            mask_thumbs: HashMap::new(),
            tip_tex: None,
            preview_sig: 0,
            preview_tex: None,
            color_mode: ColorMode::Square,
            ring_tex: None,
            ring_size: 0,
            color_drag_zone: None,
            picker_hsv: {
                let (h, s, v) = rgb_to_hsv(20, 20, 20);
                (h, s, v)
            },
            history_name_draft: String::new(),
            pending_undo_doc: None,
            sv_tex: None,
            cursor_canvas: None,
            last_pressure: None,
            panning: false,
            pen_eraser: false,
            mirror: MirrorMode::Off,
            mirror_x: None,
            mirror_y: None,
            mirror_grab: None,
            mask_edit: false,
            show_grid: false,
            grid_size: 32,
            show_rulers: false,
            reference: None,
            show_reference: false,
            ref_grab: None,
            pen_tilt: None,
            pen_has_pressure: false,
            settings: load_settings(),
            show_settings: false,
            gpu_list: Vec::new(),
            gpu_list_loaded: false,
            prev_canvas_down: false,
            popup_cooldown: None,
            current_path: None,
            discord: crate::discord::DiscordPresence::start(),
            session_started_ms: crate::discord::now_ms(),
            recent: load_recent(),
            status: "Ready. Draw with left mouse. Middle-drag to pan, wheel to zoom.".into(),
            error: None,
            show_welcome: true,
            show_brush_library: false,
            show_shortcuts: false,
            rebinding: None,
            show_about: false,
            show_export: false,
            export_format: ExportFormat::Png,
            export_scale_pct: 100,
            export_jpeg_quality: 90,
            show_licences: false,
            licences_page: 0,
            show_new_doc: false,
            new_doc_tab: 0,
            new_w: 1920,
            new_h: 1080,
            new_bg_white: false,
            welcome_art: None,
            confirm_pending: None,
            rename_target: None,
            adjust_edit: None,
            layer_drag: None,
            exit_confirmed: false,
            bg_job: None,
            exit_after_job: false,
            last_autosave: Instant::now(),
            autosave_interval: Duration::from_secs(60),
            frame_count: 0,
        };
        app.brush.color = app.fg;
        // Imported brush presets (with their source pack) survive restarts.
        let (imported, sources) = load_imported_presets();
        app.presets.extend(imported);
        app.preset_sources = sources;
        // Large packs start collapsed: expanding every pack by default put
        // hundreds of preview rows in the sidebar on launch, which made the
        // panel crawl and buried the stock brushes under them.
        app.collapsed_packs = app.preset_sources.values().cloned().collect();
        app.apply_theme(&cc.egui_ctx);
        let rec = crate::platform::recovery_file();
        if rec.exists() {
            app.status = "Recovery snapshot found — File > Open Recovery to restore.".into();
        }
        app
    }

    /// Run panel content inside a child Ui pinned to the panel's current size.
    ///
    /// Without this, a long label or a fixed-size preview sets the content's
    /// min_rect and the panel grows back to fit it — which is why the sidebars
    /// refused to shrink past their widest child no matter what `min_size` said.
    /// The child is clipped to the panel and the parent allocates nothing, so the
    /// width the user dragged always wins.
    fn clipped_panel_content(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
        let rect = ui.max_rect();
        // Reserve the full panel size in the parent *without* letting any child
        // enlarge it. Panels persist their rendered frame size, so if the parent
        // reported only the children's size the sidebar would shrink itself to
        // `min_size` and stay there.
        ui.set_min_size(rect.size());
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        child.set_clip_rect(ui.clip_rect());
        add(&mut child);
    }

    /// Grid lines and rulers over the canvas. `full` is the whole canvas
    /// area, `view` the area left for the image once rulers are reserved.
    /// Canvas position of the mirror axes (x, y); defaults to the canvas centre.
    fn mirror_axis(&self) -> (f32, f32) {
        let (w, h) = (self.doc.width as f32, self.doc.height as f32);
        (
            self.mirror_x.unwrap_or(w / 2.0).clamp(0.0, w),
            self.mirror_y.unwrap_or(h / 2.0).clamp(0.0, h),
        )
    }

    /// Screen position of the grip for one mirror axis: it sits just inside
    /// the canvas edge, so painting along the axis itself is never grabbed.
    fn mirror_grip(&self, img: egui::Rect, vertical: bool) -> egui::Pos2 {
        let (ax, ay) = self.mirror_axis();
        let (w, h) = (self.doc.width as f32, self.doc.height as f32);
        if vertical {
            egui::pos2(img.min.x + ax / w * img.width(), img.min.y + 12.0)
        } else {
            egui::pos2(img.min.x + 12.0, img.min.y + ay / h * img.height())
        }
    }

    /// Drags a mirror axis by its grip. Returns true while the grip owns the
    /// pointer, so no stroke starts under it.
    fn drive_mirror_drag(
        &mut self,
        img: egui::Rect,
        zoom: f32,
        can_start: bool,
        pressed: bool,
        released: bool,
        down: bool,
        pointer: Option<egui::Pos2>,
    ) -> bool {
        if let Some(vertical) = self.mirror_grab {
            if released || !down {
                self.mirror_grab = None;
            } else if let Some(p) = pointer {
                let (cx, cy) = to_canvas(img, zoom, p);
                let (w, h) = (self.doc.width as f32, self.doc.height as f32);
                if vertical {
                    self.mirror_x = Some(cx.clamp(0.0, w));
                } else {
                    self.mirror_y = Some(cy.clamp(0.0, h));
                }
            }
            return true;
        }
        if !(pressed && can_start) || self.mirror == MirrorMode::Off {
            return false;
        }
        let Some(p) = pointer else {
            return false;
        };
        const GRIP_TOL: f32 = 9.0;
        if matches!(self.mirror, MirrorMode::Vertical | MirrorMode::Both)
            && self.mirror_grip(img, true).distance(p) <= GRIP_TOL
        {
            self.mirror_grab = Some(true);
            return true;
        }
        if matches!(self.mirror, MirrorMode::Horizontal | MirrorMode::Both)
            && self.mirror_grip(img, false).distance(p) <= GRIP_TOL
        {
            self.mirror_grab = Some(false);
            return true;
        }
        false
    }

    fn paint_grid_and_rulers(
        &self,
        ui: &egui::Ui,
        full: egui::Rect,
        view: egui::Rect,
        img: egui::Rect,
        cursor: Option<egui::Pos2>,
    ) {
        let dark = self.settings.theme == Theme::Dark;
        let clip = img.intersect(view);
        if self.mirror != MirrorMode::Off && clip.is_positive() {
            let axis = egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 80, 80, 170));
            let painter = ui.painter_at(clip);
            let (ax, ay) = self.mirror_axis();
            let sx = img.min.x + ax / self.doc.width as f32 * img.width();
            let sy = img.min.y + ay / self.doc.height as f32 * img.height();
            if matches!(self.mirror, MirrorMode::Vertical | MirrorMode::Both) {
                painter.line_segment([egui::pos2(sx, clip.min.y), egui::pos2(sx, clip.max.y)], axis);
                let g = self.mirror_grip(img, true);
                painter.circle(g, 6.0, Color32::from_rgb(255, 80, 80), egui::Stroke::new(1.5, Color32::WHITE));
            }
            if matches!(self.mirror, MirrorMode::Horizontal | MirrorMode::Both) {
                painter.line_segment([egui::pos2(clip.min.x, sy), egui::pos2(clip.max.x, sy)], axis);
                let g = self.mirror_grip(img, false);
                painter.circle(g, 6.0, Color32::from_rgb(255, 80, 80), egui::Stroke::new(1.5, Color32::WHITE));
            }
        }
        if self.show_grid && clip.is_positive() {
            let mut step = self.grid_size.max(1) as f32;
            while step * self.zoom < 4.0 {
                step *= 2.0;
            }
            let cell = step * self.zoom;
            let stroke = egui::Stroke::new(
                1.0,
                if dark {
                    Color32::from_white_alpha(60)
                } else {
                    Color32::from_black_alpha(60)
                },
            );
            let painter = ui.painter_at(clip);
            let i0 = ((clip.min.x - img.min.x) / cell).floor().max(0.0) as u32;
            let i1 = (((clip.max.x - img.min.x) / cell).ceil() as u32)
                .min((self.doc.width as f32 / step).ceil() as u32);
            for i in i0..=i1 {
                let x = img.min.x + i as f32 * cell;
                painter.line_segment([egui::pos2(x, clip.min.y), egui::pos2(x, clip.max.y)], stroke);
            }
            let j0 = ((clip.min.y - img.min.y) / cell).floor().max(0.0) as u32;
            let j1 = (((clip.max.y - img.min.y) / cell).ceil() as u32)
                .min((self.doc.height as f32 / step).ceil() as u32);
            for j in j0..=j1 {
                let y = img.min.y + j as f32 * cell;
                painter.line_segment([egui::pos2(clip.min.x, y), egui::pos2(clip.max.x, y)], stroke);
            }
        }
        if !self.show_rulers {
            return;
        }
        let top = egui::Rect::from_min_max(
            egui::pos2(view.min.x, full.min.y),
            egui::pos2(full.max.x, view.min.y),
        );
        let left = egui::Rect::from_min_max(
            egui::pos2(full.min.x, view.min.y),
            egui::pos2(view.min.x, full.max.y),
        );
        let (bg, fg) = if dark {
            (Color32::from_gray(40), Color32::from_gray(180))
        } else {
            (Color32::from_gray(225), Color32::from_gray(60))
        };
        let marker = Color32::from_rgb(255, 80, 80);
        let font = egui::FontId::proportional(9.0);
        let step = ruler_step(self.zoom);
        let cell = step as f32 * self.zoom;
        let tp = ui.painter_at(top);
        tp.rect_filled(top, 0.0, bg);
        let i0 = ((top.min.x - img.min.x) / cell).floor().max(0.0) as u32;
        let i1 = ((top.max.x - img.min.x) / cell).ceil().max(0.0) as u32;
        for i in i0..=i1 {
            let canvas_px = i * step;
            if canvas_px > self.doc.width {
                break;
            }
            let x = img.min.x + i as f32 * cell;
            tp.line_segment([egui::pos2(x, top.max.y - 6.0), egui::pos2(x, top.max.y)], egui::Stroke::new(1.0, fg));
            tp.text(
                egui::pos2(x + 2.0, top.min.y + 1.0),
                egui::Align2::LEFT_TOP,
                canvas_px.to_string(),
                font.clone(),
                fg,
            );
        }
        if let Some(p) = cursor {
            tp.line_segment([egui::pos2(p.x, top.min.y), egui::pos2(p.x, top.max.y)], egui::Stroke::new(1.0, marker));
        }
        let lp = ui.painter_at(left);
        lp.rect_filled(left, 0.0, bg);
        let j0 = ((left.min.y - img.min.y) / cell).floor().max(0.0) as u32;
        let j1 = ((left.max.y - img.min.y) / cell).ceil().max(0.0) as u32;
        for j in j0..=j1 {
            let canvas_px = j * step;
            if canvas_px > self.doc.height {
                break;
            }
            let y = img.min.y + j as f32 * cell;
            lp.line_segment([egui::pos2(left.max.x - 6.0, y), egui::pos2(left.max.x, y)], egui::Stroke::new(1.0, fg));
            lp.text(
                egui::pos2(left.min.x + 1.0, y + 1.0),
                egui::Align2::LEFT_TOP,
                canvas_px.to_string(),
                font.clone(),
                fg,
            );
        }
        if let Some(p) = cursor {
            lp.line_segment([egui::pos2(left.min.x, p.y), egui::pos2(left.max.x, p.y)], egui::Stroke::new(1.0, marker));
        }
        // Corner where the two rulers meet.
        ui.painter_at(full)
            .rect_filled(egui::Rect::from_min_max(full.min, view.min), 0.0, bg);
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

    /// Apply the theme's egui visuals.
    fn apply_theme(&self, ctx: &egui::Context) {
        apply_style(ctx, self.settings.theme);
    }

    /// Current canvas checker style from settings.
    fn checker_style(&self) -> CheckerStyle {
        match (self.settings.checkerboard, self.settings.theme) {
            (false, _) => CheckerStyle::Off,
            (true, Theme::Dark) => CheckerStyle::Dark,
            (true, Theme::Light) => CheckerStyle::Light,
        }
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
            self.display = composite_over_checker(
                &comp,
                self.doc.width,
                self.doc.height,
                self.checker_style(),
            );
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
        // Never drop an open stroke: committing it keeps its pixels in undo.
        self.commit_active_stroke();
        if self.doc.layers.is_empty() {
            return;
        }
        if !self.doc.active_layer().visible {
            self.status = "Active layer is hidden — unhide it to paint.".into();
            return;
        }
        let idx = self.doc.active;
        let mask_mode = self.mask_edit
            && self.tool.brush_tool().is_some()
            && self.doc.layers[idx].mask.is_some();
        if !mask_mode && self.doc.layers[idx].adjust.is_some() {
            self.status = "Adjustment layers don't hold pixels — paint on a pixel layer, or on its mask.".into();
            return;
        }
        let (before_full, mask_before, mask_px) = if mask_mode {
            let mask = self.doc.layers[idx].mask.clone().unwrap_or_default();
            let px: Vec<u8> = mask.iter().flat_map(|&m| [m, m, m, 255]).collect();
            (Vec::new(), mask, Some(px))
        } else {
            (self.doc.layers[idx].pixels.clone(), Vec::new(), None)
        };
        let cover = vec![0u8; self.doc.width as usize * self.doc.height as usize];
        self.active_stroke = Some(ActiveStroke {
            layer_idx: idx,
            before_full,
            bounds: None,
            cover,
            last_canvas: canvas,
            last_pressure: pressure,
            smoothed: canvas,
            trail: vec![canvas],
            pen_erase: false,
            arc: 0.0,
            arc_pos: canvas,
            ease_len: 0.0,
            last_dab: None,
            mask_before,
            mask_px,
        });
        self.extend_stroke(canvas, pressure);
    }

    fn extend_stroke(&mut self, canvas: (f32, f32), pressure: f32) {
        // Read these before `st` takes a mutable borrow of the stroke state.
        let axis = self.mirror_axis();
        let (w, h) = (self.doc.width, self.doc.height);
        let st = match &mut self.active_stroke {
            Some(s) => s,
            None => return,
        };
        let tool = match self.tool.brush_tool() {
            Some(t) => t,
            None => return,
        };
        let erasing = tool.is_eraser() || self.pen_eraser;
        self.brush.color = if st.mask_px.is_some() {
            // Mask mode paints the colour's grey value; erasing paints white,
            // which reveals.
            if erasing {
                [255, 255, 255, 255]
            } else {
                let [r, g, b, _] = self.fg;
                let v = ((r as u32 * 77 + g as u32 * 150 + b as u32 * 29) >> 8) as u8;
                [v, v, v, 255]
            }
        } else if erasing {
            [0, 0, 0, 255]
        } else {
            self.fg
        };
        // Remember pen-eraser use so undo labels stay truthful.
        if self.pen_eraser {
            st.pen_erase = true;
        }
        let mut cfg = self.brush.sanitized();
        // Mouse input has no pressure, so it must not hit the pen size boost.
        if !self.pen_has_pressure {
            cfg.pressure_size = false;
        }
        // Windowed-trail stabilizer: uniform at any brush size.
        st.trail.push(canvas);
        if st.trail.len() > 32 {
            st.trail.drain(..st.trail.len() - 32);
        }
        let sm = crate::brush::stabilize_trail(&st.trail, cfg.stabilizer);
        st.smoothed = sm;
        let mut dabs = build_dabs(
            tool,
            &cfg,
            st.last_canvas.0,
            st.last_canvas.1,
            st.last_pressure,
            sm.0,
            sm.1,
            pressure,
        );
        // Start ease: dabs grow and fade in over the first few px of travel.
        st.ease_len = crate::brush::stroke_ease_len(cfg.size);
        for d in &mut dabs {
            st.arc += ((d.x - st.arc_pos.0).powi(2) + (d.y - st.arc_pos.1).powi(2)).sqrt();
            st.arc_pos = (d.x, d.y);
            let f = crate::brush::stroke_ease_factor(st.arc, st.ease_len);
            d.size = (d.size * f).max(0.5);
            d.opacity *= f;
            st.last_dab = Some(*d);
        }
        let mirrored = mirror_dabs(
            &dabs,
            self.mirror,
            axis,
            turning_tip_rot(self.brush.tip.as_ref()),
        );
        dabs.extend(mirrored);
        // Borrowed, not cloned: the tip and selection mask can be large and
        // this runs on every pointer event.
        let tip = self.brush.tip.as_ref();
        // A live selection clips the stroke to what is selected.
        let clip = self.selection.as_ref();
        let layer = &mut self.doc.layers[st.layer_idx];
        let local = stamp_stroke(st, layer, w, h, &dabs, tip, clip);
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

    /// Commit an open brush stroke to history so its pixels are undoable.
    fn commit_active_stroke(&mut self) {
        if self.active_stroke.is_some() {
            let label = self.brush_stroke_label();
            self.end_stroke(label);
        }
        self.commit_pixel_stroke();
        self.commit_text_draft();
    }

    /// Places a new text draft at a canvas point, committing any previous one.
    fn text_click(&mut self, x: f32, y: f32) {
        self.commit_text_draft();
        self.text_draft = Some(TextDraft {
            anchor: (x.floor() as i32, y.floor() as i32),
            text: String::new(),
            size: self.text_size,
            color: [self.fg[0], self.fg[1], self.fg[2]],
        });
    }

    /// Feeds typed characters, Backspace, Enter and Escape to the open text draft.
    fn pump_text_input(&mut self, ctx: &egui::Context) {
        if self.text_draft.is_none() {
            return;
        }
        let events = ctx.input(|i| i.events.clone());
        let mut finish = false;
        for ev in events {
            match ev {
                egui::Event::Text(s) => {
                    if let Some(d) = self.text_draft.as_mut() {
                        d.text.extend(s.chars().filter(|c| !c.is_control()));
                    }
                }
                egui::Event::Key {
                    key,
                    pressed: true,
                    ..
                } => match key {
                    egui::Key::Backspace => {
                        if let Some(d) = self.text_draft.as_mut() {
                            d.text.pop();
                        }
                    }
                    egui::Key::Enter => {
                        if let Some(d) = self.text_draft.as_mut() {
                            d.text.push('\n');
                        }
                    }
                    egui::Key::Escape => finish = true,
                    _ => {}
                },
                _ => {}
            }
        }
        if finish {
            self.commit_text_draft();
        }
    }

    /// Rasterizes the open text draft onto its own new layer above the active
    /// one, as one undo step. The layer is named after the text.
    fn commit_text_draft(&mut self) {
        let Some(draft) = self.text_draft.take() else {
            return;
        };
        if draft.text.trim().is_empty() {
            return;
        }
        let bitmap = match crate::text::rasterize(
            ui_font_bytes(),
            &draft.text,
            draft.size,
            draft.color,
            crate::text::TextAlign::Left,
        ) {
            Ok(b) => b,
            Err(e) => {
                self.status = format!("Text failed: {e}");
                return;
            }
        };
        if bitmap.w == 0 || bitmap.h == 0 {
            return;
        }
        self.commit_transform();
        let (ax, ay) = draft.anchor;
        let first_line = draft.text.lines().next().unwrap_or("").trim();
        let mut name: String = first_line.chars().take(24).collect();
        if first_line.chars().count() > 24 {
            name.push('…');
        }
        let before = self.doc.clone();
        let id = self.doc.add_layer(Some(format!("Text: {name}")));
        let idx = self.doc.find_layer(id).unwrap_or(self.doc.active);
        let (w, h) = (self.doc.width as usize, self.doc.height as usize);
        crate::text::composite_over(&mut self.doc.layers[idx].pixels, w, h, &bitmap, ax, ay);
        self.doc.touch_layer(idx);
        let after = self.doc.clone();
        self.history.push_structure("Text", &before, &after);
        self.mark_composite_dirty();
        self.status = format!("Text layer added — undo: {}", self.history.undo_label().unwrap_or(""));
    }

    /// Popup body for the gradient tool: a big preview bar with draggable colour
    /// stops underneath (click the track to add one), the selected stop's
    /// opacity/colour/location, and a grid of presets.
    fn gradient_editor(&mut self, ui: &mut egui::Ui) {
        use egui::color_picker::{color_picker_color32, Alpha};
        ui.set_width(300.0);
        ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
        if self.gradient_stops.len() < 2 {
            self.gradient_stops = vec![(0.0, self.fg), (1.0, self.bg)];
        }
        self.gradient_sel = self.gradient_sel.min(self.gradient_stops.len() - 1);

        let width = ui.available_width();
        let (row, _) = ui.allocate_exact_size(Vec2::new(width, 52.0), egui::Sense::hover());
        let bar = row.shrink2(Vec2::new(9.0, 0.0));
        gradient_strip(ui, bar, &self.gradient_stops, false, 6.0);

        // Stop track: click empty space to add a stop, drag markers to move them.
        let (track_row, _) = ui.allocate_exact_size(Vec2::new(width, 24.0), egui::Sense::hover());
        let track = egui::Rect::from_min_max(
            egui::pos2(bar.left() - 9.0, track_row.top()),
            egui::pos2(bar.right() + 9.0, track_row.bottom()),
        );
        let track_resp = ui.interact(track, ui.id().with("gstop_track"), egui::Sense::click());
        if track_resp.clicked() {
            if let Some(p) = track_resp.interact_pointer_pos() {
                let pos = ((p.x - bar.left()) / bar.width()).clamp(0.0, 1.0);
                let sorted = crate::filters::sorted_stops(&self.gradient_stops);
                let c = crate::filters::sample_stops(&sorted, pos).map(|v| v.round() as u8);
                self.gradient_stops.push((pos, c));
                self.gradient_sel = self.gradient_stops.len() - 1;
            }
        }
        let mut hits = Vec::new();
        for i in 0..self.gradient_stops.len() {
            let cx = bar.left() + self.gradient_stops[i].0 * bar.width();
            let r = egui::Rect::from_center_size(
                egui::pos2(cx, track.center().y),
                Vec2::new(16.0, 22.0),
            );
            let resp = ui.interact(r, ui.id().with(("gstop", i)), egui::Sense::click_and_drag());
            if resp.clicked() || resp.drag_started() {
                self.gradient_sel = i;
            }
            if resp.dragged() {
                if let Some(p) = resp.interact_pointer_pos() {
                    self.gradient_stops[i].0 = ((p.x - bar.left()) / bar.width()).clamp(0.0, 1.0);
                }
            }
            hits.push(resp.hovered() || resp.dragged());
        }
        // Interact in stored order so ids stay stable; paint the selected one last.
        let mut order: Vec<usize> = (0..self.gradient_stops.len()).collect();
        order.retain(|&i| i != self.gradient_sel);
        order.push(self.gradient_sel);
        for i in order {
            let (pos, c) = self.gradient_stops[i];
            let cx = bar.left() + pos * bar.width();
            let (top, bottom) = (track.top() + 1.0, track.bottom() - 1.0);
            let pts = vec![
                egui::pos2(cx, top),
                egui::pos2(cx + 7.0, top + 7.0),
                egui::pos2(cx + 7.0, bottom),
                egui::pos2(cx - 7.0, bottom),
                egui::pos2(cx - 7.0, top + 7.0),
            ];
            let selected = i == self.gradient_sel;
            let outline = if selected {
                egui::Stroke::new(2.0, Color32::WHITE)
            } else if hits[i] {
                egui::Stroke::new(1.5, Color32::from_gray(220))
            } else {
                egui::Stroke::new(1.0, Color32::from_gray(130))
            };
            ui.painter().add(egui::Shape::convex_polygon(
                pts,
                Color32::from_rgb(c[0], c[1], c[2]),
                outline,
            ));
        }

        let sel = self.gradient_sel;
        let can_delete = self.gradient_stops.len() > 2;
        ui.horizontal(|ui| {
            ui.label("Opacity");
            let mut pct = f32::from(self.gradient_stops[sel].1[3]) / 255.0 * 100.0;
            if ui
                .add(
                    egui::Slider::new(&mut pct, 0.0..=100.0)
                        .fixed_decimals(0)
                        .suffix("%"),
                )
                .changed()
            {
                self.gradient_stops[sel].1[3] = (pct / 100.0 * 255.0).round() as u8;
            }
        });
        let mut delete = false;
        ui.horizontal(|ui| {
            ui.label("Color");
            let c = self.gradient_stops[sel].1;
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(40.0, 22.0), egui::Sense::click());
            ui.painter().rect_filled(rect, 4.0, Color32::from_rgb(c[0], c[1], c[2]));
            ui.painter().rect_stroke(
                rect,
                4.0,
                egui::Stroke::new(1.0, if self.gradient_picker_open { ACCENT } else { Color32::from_gray(110) }),
                egui::StrokeKind::Inside,
            );
            if resp.on_hover_text("Edit this stop's colour").clicked() {
                self.gradient_picker_open = !self.gradient_picker_open;
            }
            ui.label("Location");
            let mut loc = self.gradient_stops[sel].0 * 100.0;
            if ui
                .add(egui::DragValue::new(&mut loc).range(0.0..=100.0).suffix("%").fixed_decimals(0))
                .changed()
            {
                self.gradient_stops[sel].0 = (loc / 100.0).clamp(0.0, 1.0);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_enabled_ui(can_delete, |ui| {
                    if icon_button(
                        ui,
                        egui::include_image!("../assets/icons/trash-2.svg"),
                        Color32::from_gray(200),
                        "Delete this colour stop",
                    )
                    .clicked()
                    {
                        delete = true;
                    }
                });
            });
        });
        if delete && can_delete {
            self.gradient_stops.remove(sel);
            self.gradient_sel = sel.saturating_sub(1).min(self.gradient_stops.len() - 1);
        }
        if self.gradient_picker_open {
            let sel = self.gradient_sel;
            let a = self.gradient_stops[sel].1[3];
            let c = self.gradient_stops[sel].1;
            let mut col = Color32::from_rgb(c[0], c[1], c[2]);
            if color_picker_color32(ui, &mut col, Alpha::Opaque) {
                self.gradient_stops[sel].1 = [col.r(), col.g(), col.b(), a];
            }
        }

        ui.horizontal_wrapped(|ui| {
            if icon_button(
                ui,
                egui::include_image!("../assets/icons/swap.svg"),
                Color32::from_gray(200),
                "Reverse the gradient",
            )
            .clicked()
            {
                for s in &mut self.gradient_stops {
                    s.0 = 1.0 - s.0;
                }
            }
            if ui
                .small_button("FG to BG")
                .on_hover_text("Use the current foreground and background colours")
                .clicked()
            {
                self.gradient_stops = vec![(0.0, self.fg), (1.0, self.bg)];
                self.gradient_sel = 0;
            }
            if ui
                .small_button("FG to transparent")
                .on_hover_text("Fade the foreground colour out")
                .clicked()
            {
                self.gradient_stops =
                    vec![(0.0, self.fg), (1.0, [self.fg[0], self.fg[1], self.fg[2], 0])];
                self.gradient_sel = 0;
            }
        });
        ui.separator();

        if self.gradient_tiles.is_empty() {
            for (_, colors) in GRADIENT_PRESETS {
                let img = gradient_tile_image(colors, 48);
                self.gradient_tiles.push(ui.ctx().load_texture(
                    "gradient-tile",
                    img,
                    TextureOptions::LINEAR,
                ));
            }
        }
        let tiles: Vec<egui::TextureId> = self.gradient_tiles.iter().map(|t| t.id()).collect();
        let mut chosen = None;
        egui::ScrollArea::vertical()
            .id_salt("gradient_presets_scroll")
            .max_height(190.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::splat(7.0);
                    for (i, (name, _)) in GRADIENT_PRESETS.iter().enumerate() {
                        let resp = ui.add(
                            egui::Image::new((tiles[i], Vec2::splat(48.0)))
                                .corner_radius(6.0)
                                .sense(egui::Sense::click()),
                        );
                        if resp.hovered() {
                            ui.painter().rect_stroke(
                                resp.rect,
                                6.0,
                                egui::Stroke::new(2.0, ACCENT),
                                egui::StrokeKind::Outside,
                            );
                        }
                        if resp.on_hover_text(*name).clicked() {
                            chosen = Some(i);
                        }
                    }
                });
            });
        if let Some(i) = chosen {
            let colors = GRADIENT_PRESETS[i].1;
            let last = (colors.len() - 1).max(1) as f32;
            self.gradient_stops = colors
                .iter()
                .enumerate()
                .map(|(k, c)| (k as f32 / last, [c[0], c[1], c[2], 255]))
                .collect();
            self.gradient_sel = 0;
        }
    }

    /// Shows the open text draft over the canvas. Approximate; the committed pixels
    /// are rasterized with the same font and size.
    fn paint_text_draft(&self, ui: &egui::Ui, img: egui::Rect) {
        let Some(d) = self.text_draft.as_ref() else {
            return;
        };
        let zoom = self.zoom;
        let pos = img.min + egui::vec2(d.anchor.0 as f32, d.anchor.1 as f32) * zoom;
        let color = Color32::from_rgb(d.color[0], d.color[1], d.color[2]);
        let shown = format!("{}|", d.text);
        ui.painter_at(img).text(
            pos,
            egui::Align2::LEFT_TOP,
            shown,
            egui::FontId::proportional(d.size * zoom),
            color,
        );
    }

    fn begin_pixel_stroke(&mut self, canvas: (f32, f32), pressure: f32) {
        self.commit_active_stroke();
        let Some(idx) = self.layer_editable() else { return };
        let (w, h) = (self.doc.width as usize, self.doc.height as usize);
        let before_full = self.doc.layers[idx].pixels.clone();
        let radius = (self.brush.size * 0.5).max(0.5);
        let engine = if self.tool == Tool::Smudge {
            let mut engine = Smudge::new();
            engine.start(&before_full, w, h, canvas.0, canvas.1, radius);
            PixelEngine::Smudge {
                engine,
                strength: self.smudge_strength / 100.0,
            }
        } else {
            PixelEngine::Liquify {
                warp: LiquifyWarp::new(w, h),
                mode: self.liquify_mode,
                strength: self.liquify_strength / 100.0,
            }
        };
        self.pixel_stroke = Some(PixelStroke {
            layer_idx: idx,
            before_full,
            mask: self.selection_mask(),
            alpha_lock: self.doc.layers[idx].alpha_lock,
            dirty: None,
            last: canvas,
            radius,
            engine,
        });
        self.stamp_pixel_stroke(canvas, pressure);
    }

    /// Lays stamps from the last point to `to`, spaced at a quarter radius so fast
    /// pointer moves leave no gaps.
    fn stamp_pixel_stroke(&mut self, to: (f32, f32), pressure: f32) {
        let (w, h) = (self.doc.width as usize, self.doc.height as usize);
        let Some(st) = self.pixel_stroke.as_mut() else { return };
        let Some(layer) = self.doc.layers.get_mut(st.layer_idx) else { return };
        let from = st.last;
        st.last = to;
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let spacing = (st.radius * 0.25).max(1.0);
        let steps = ((dx.hypot(dy) / spacing).ceil() as usize).clamp(1, 4096);
        let (sx, sy) = (dx / steps as f32, dy / steps as f32);
        let amount = pressure.clamp(0.0, 1.0);
        let radius = st.radius;
        let before = st.before_full.as_slice();
        let mask = st.mask.as_deref();
        let alpha_lock = st.alpha_lock;
        let px = layer.pixels.as_mut_slice();
        let mut touched: Option<IRect> = None;
        for i in 1..=steps {
            let x = from.0 + sx * i as f32;
            let y = from.1 + sy * i as f32;
            let rc = match &mut st.engine {
                PixelEngine::Smudge { engine, strength } => {
                    engine.dab(px, w, h, x, y, radius, *strength * amount)
                }
                PixelEngine::Liquify { warp, mode, strength } => {
                    warp.dab(*mode, x, y, radius, *strength * amount, (sx, sy));
                    let rc = disc_rect(x, y, radius, w, h);
                    warp.warp_region_into(before, px, rc);
                    Some(rc)
                }
            };
            if let Some(rc) = rc.filter(|rc| rc.2 > rc.0 && rc.3 > rc.1) {
                restore_outside_mask(px, before, w, rc, mask);
                let r = rect_to_irect(rc);
                if alpha_lock {
                    restore_alpha(px, before, w as u32, r);
                }
                touched = Some(match touched {
                    None => r,
                    Some(t) => t.union(&r),
                });
            }
        }
        let Some(t) = touched else { return };
        st.dirty = Some(match st.dirty {
            None => t,
            Some(d) => d.union(&t),
        });
        let idx = st.layer_idx;
        self.doc.touch_layer(idx);
        self.mark_display_rect(t);
    }

    fn commit_pixel_stroke(&mut self) {
        let Some(st) = self.pixel_stroke.take() else { return };
        let Some(dirty) = st.dirty else { return };
        let label = match st.engine {
            PixelEngine::Smudge { .. } => "Smudge stroke",
            PixelEngine::Liquify { .. } => "Liquify stroke",
        };
        self.push_rect_history(st.layer_idx, dirty, &st.before_full, label.to_string());
    }

    /// Undo label for the stroke in progress (pen-eraser strokes stay truthful).
    fn brush_stroke_label(&self) -> &'static str {
        if self.active_stroke.as_ref().map(|s| s.pen_erase).unwrap_or(false) {
            return "Erase (pen)";
        }
        match self.tool {
            Tool::Eraser => "Erase",
            Tool::Pencil => "Pencil stroke",
            _ => "Brush stroke",
        }
    }

    fn end_stroke(&mut self, label: &str) {
        let mut st = match self.active_stroke.take() {
            Some(s) => s,
            None => return,
        };
        // End taper: carry the stroke past lift, fading out along the heading.
        if let (Some(last), Some(dir)) = (st.last_dab, stroke_heading(&st.trail)) {
            let mut tail = crate::brush::stroke_tail_dabs(&last, dir, st.ease_len);
            if !tail.is_empty() {
                let (w, h) = (self.doc.width, self.doc.height);
                let mirrored = mirror_dabs(
                    &tail,
                    self.mirror,
                    self.mirror_axis(),
                    turning_tip_rot(self.brush.tip.as_ref()),
                );
                tail.extend(mirrored);
                let tip = self.brush.tip.as_ref();
                let clip = self.selection.as_ref();
                let layer = &mut self.doc.layers[st.layer_idx];
                stamp_stroke(&mut st, layer, w, h, &tail, tip, clip);
                self.mark_composite_dirty();
            }
        }
        if st.mask_px.is_some() {
            let mw = self.doc.width;
            if let Some(c) = st.bounds.and_then(|b| b.clamp(mw, self.doc.height)) {
                if !c.is_empty() {
                    let before = crop_plane(&st.mask_before, mw, c);
                    let after = self.doc.mask_rect(st.layer_idx, &c).unwrap_or_default();
                    let layer_id = self.doc.layers[st.layer_idx].id;
                    self.history.push_mask("Mask paint", layer_id, c, before, after);
                    self.status = format!(
                        "Mask paint — undo: {}",
                        self.history.undo_label().unwrap_or("")
                    );
                }
            }
            return;
        }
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
            self.mark_display_rect(clamped);
            self.status = format!(
                "{} — undo: {}",
                label,
                self.history.undo_label().unwrap_or("")
            );
        } else {
            self.status = format!("{label}: no visible change (outside canvas?).");
        }
    }

    /// Runs a whole-layer pixel operation on the active layer as one undo
    /// step. With a selection only pixels inside it change; alpha lock keeps
    /// every pixel's alpha.
    fn apply_pixel_filter(&mut self, label: &str, op: impl FnOnce(&mut [u8], usize, usize)) {
        self.commit_transform();
        let Some(idx) = self.layer_editable() else {
            return;
        };
        let (w, h) = (self.doc.width as usize, self.doc.height as usize);
        let before_full = self.doc.layers[idx].pixels.clone();
        let mut work = before_full.clone();
        op(&mut work, w, h);
        if let Some(mask) = self.selection_mask() {
            for (i, &m) in mask.iter().enumerate() {
                if m == 0 {
                    work[i * 4..i * 4 + 4].copy_from_slice(&before_full[i * 4..i * 4 + 4]);
                }
            }
        }
        if self.doc.layers[idx].alpha_lock {
            let full = IRect::new(0, 0, self.doc.width, self.doc.height);
            restore_alpha(&mut work, &before_full, self.doc.width, full);
        }
        if work == before_full {
            self.status = format!("{label}: nothing changed.");
            return;
        }
        self.doc.layers[idx].pixels = work;
        self.doc.touch_layer(idx);
        let full = IRect::new(0, 0, self.doc.width, self.doc.height);
        self.push_rect_history(idx, full, &before_full, label.to_string());
        self.mark_composite_dirty();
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
        if self.doc.active_layer().is_group {
            self.status = "Group selected — pick a layer inside it to paint.".into();
            return None;
        }
        if self.doc.active_layer().adjust.is_some() {
            self.status = "Adjustment layers don't hold pixels — pick a pixel layer.".into();
            return None;
        }
        Some(self.doc.active)
    }

    /// Runs one layer-structure edit as a single undo step and reports failures
    /// in the status bar.
    fn layer_edit(
        &mut self,
        label: &str,
        f: impl FnOnce(&mut Document) -> crate::common::ForgeResult<()>,
    ) {
        self.commit_transform();
        if let Err(e) = self.history.transact(label, &mut self.doc, f) {
            self.status = e.to_string();
        }
        self.mark_composite_dirty();
    }

    /// Opens the adjustment editor for layer `idx`. Any editor already open is
    /// cancelled first so its live preview is not left behind.
    fn open_adjust_edit(&mut self, idx: usize) {
        self.cancel_adjust_edit();
        if let Some(l) = self.doc.layers.get(idx) {
            if let Some(kind) = l.adjust {
                self.adjust_edit = Some(AdjustEdit { id: l.id, before: kind });
            }
        }
    }

    /// Drops the adjustment editor, restoring the layer's original filter.
    fn cancel_adjust_edit(&mut self) {
        let Some(edit) = self.adjust_edit.take() else { return };
        if let Some(idx) = self.doc.layers.iter().position(|l| l.id == edit.id) {
            let _ = self.doc.set_adjustment(idx, edit.before);
            self.mark_composite_dirty();
        }
    }

    /// Current selection as a canvas-sized mask (255 = inside), or None when
    /// nothing is selected.
    fn selection_mask(&self) -> Option<Vec<u8>> {
        let sel = self.selection.as_ref()?;
        let (cw, ch) = (self.doc.width as i32, self.doc.height as i32);
        let b = sel.bounds;
        let mut out = vec![0u8; (cw * ch) as usize];
        for y in 0..b.h as i32 {
            for x in 0..b.w as i32 {
                let (cx, cy) = (b.x + x, b.y + y);
                if cx < 0 || cy < 0 || cx >= cw || cy >= ch {
                    continue;
                }
                let local = y as usize * b.w as usize + x as usize;
                let v = sel.mask.as_ref().map_or(255, |m| m[local]);
                out[(cy * cw + cx) as usize] = v;
            }
        }
        Some(out)
    }

    // ---------------- shapes ----------------

    /// Selects the pixels similar to the clicked pixel on the active layer.
    /// Loops are stored in `Selection::outline` separated by NaN points.
    fn magic_wand_at(&mut self, x: i32, y: i32) {
        let (w, h) = (self.doc.width as usize, self.doc.height as usize);
        if x < 0 || y < 0 || x as usize >= w || y as usize >= h {
            return;
        }
        let tolerance = (self.fill_tolerance * 2.55).round().clamp(0.0, 255.0) as u8;
        let layer = &self.doc.layers[self.doc.active];
        let Some(sel) = crate::magic_wand::select(
            &layer.pixels,
            w,
            h,
            x as usize,
            y as usize,
            tolerance,
            self.wand_contiguous,
        ) else {
            self.status = "Magic wand: nothing selected".into();
            return;
        };
        let (x0, y0, x1, y1) = sel.bounds;
        let count = sel.mask.iter().filter(|&&m| m > 0).count();
        let mut outline = Vec::new();
        for ring in &sel.loops {
            if !outline.is_empty() {
                outline.push((f32::NAN, f32::NAN));
            }
            outline.extend_from_slice(ring);
        }
        self.selection = Some(Selection {
            shape: SelectionShape::Polygon,
            bounds: IRect::new(x0 as i32, y0 as i32, (x1 - x0) as u32, (y1 - y0) as u32),
            mask: Some(sel.mask),
            outline,
        });
        self.status = format!("Magic wand: {count} px selected");
    }

    /// Paints the Gradient tool's two colours along the drag (linear, or radial
    /// from the drag start), clipped to any selection.
    fn commit_gradient(&mut self, draft: ShapeDraft) {
        if draft.start == draft.end {
            self.status = "Gradient: drag to set its direction.".into();
            return;
        }
        let stops = self.gradient_stops.clone();
        let radial = self.gradient_radial;
        let (a, b) = (draft.start, draft.end);
        self.apply_pixel_filter("Gradient", move |px, w, h| {
            crate::filters::gradient_stops(px, w, h, None, a, b, radial, &stops)
        });
    }

    fn commit_shape(&mut self, draft: ShapeDraft, square: bool) {
        if draft.tool == Tool::Gradient {
            self.commit_gradient(draft);
            return;
        }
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
        self.commit_transform();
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
                self.crop_origin = None;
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
        self.commit_transform();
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
        self.commit_transform();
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
        self.commit_transform();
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

    fn import_brush_bundle(&mut self) {
        let Some(path) = crate::platform::pick_brush_bundle() else {
            return;
        };
        match crate::formats::import_brush_file(&path) {
            Ok(r) => {
                // First brush becomes the active brush; the whole pack
                // joins the preset list under its source folder.
                if let Some(first) = r.presets.first() {
                    self.tool = match first.tool {
                        BrushTool::Brush => Tool::Brush,
                        BrushTool::Pencil => Tool::Pencil,
                        BrushTool::Eraser => Tool::Eraser,
                    };
                    let name = first.name.clone();
                    self.brush = first.config.clone();
                    self.brush.color = self.fg;
                    self.active_preset = Some(name);
                    self.tip_tex = None;
                }
                let source = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "Imported".into());
                let mut added = 0usize;
                for preset in &r.presets {
                    let dupe = self
                        .preset_sources
                        .get(&preset.name)
                        .map(|s| s == &source)
                        .unwrap_or(false);
                    if !dupe {
                        self.preset_sources.insert(preset.name.clone(), source.clone());
                        self.presets.push(preset.clone());
                        added += 1;
                    }
                }
                for preset in &r.presets {
                    if let Some(tip) = &preset.config.tip {
                        if !self.tips.iter().any(|t| t.name == tip.name) {
                            self.tips.push(tip.clone());
                        }
                    }
                }
                save_imported_presets(self);
                self.status = if added > 0 {
                    format!("{} (+{added} brush(es) in folder '{source}')", r.report)
                } else {
                    r.report
                };
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    fn delete_imported_preset(&mut self, name: &str) {
        self.presets.retain(|p| p.name != name);
        self.preset_sources.remove(name);
        if self.active_preset.as_deref() == Some(name) {
            self.active_preset = None;
        }
        save_imported_presets(self);
        self.status = format!("Preset '{name}' removed.");
    }

    fn delete_imported_pack(&mut self, source: &str) {
        self.presets
            .retain(|p| self.preset_sources.get(&p.name).map(String::as_str) != Some(source));
        self.preset_sources.retain(|_, s| s != source);
        if let Some(active) = &self.active_preset {
            if !self.presets.iter().any(|p| &p.name == active) {
                self.active_preset = None;
            }
        }
        self.collapsed_packs.remove(source);
        save_imported_presets(self);
        self.status = format!("Pack '{source}' removed.");
    }

    fn export_brush_bundle(&mut self) {
        let Some(mut path) = crate::platform::pick_save_brush_bundle() else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension("dbrush");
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
            self.mark_composite_dirty();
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
        // Restore then re-apply at the new offset. A full display refresh is
        // used while dragging: the partial-rect path could leave stale
        // pixels behind and read as "clones".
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
        // Whole-layer refresh while dragging: correct beats fast here.
        self.mark_composite_dirty();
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

    /// Opens the transform box on the current selection. Called automatically
    /// by [`Self::auto_open_transform`], so it stays silent.
    fn begin_transform(&mut self) {
        let Some(sel) = self.selection.clone() else {
            return;
        };
        let idx = self.doc.active;
        if idx >= self.doc.layers.len() {
            return;
        }
        self.commit_active_stroke();
        let w = self.doc.width;
        let src = sel.extract(&self.doc.layers[idx].pixels, w);
        let before_full = self.doc.layers[idx].pixels.clone();
        let b = sel.bounds;
        let half = (b.w as f32 / 2.0, b.h as f32 / 2.0);
        let centre = (b.x as f32 + half.0, b.y as f32 + half.1);
        let start = Xform {
            src_centre: centre,
            pos: centre,
            scale: (1.0, 1.0),
            rot: 0.0,
        };
        // The origin leaves the document now and stays out until commit, so
        // dragging never has to rewrite the layer.
        clear_masked(&mut self.doc.layers[idx].pixels, w, &sel);
        self.doc.touch_layer(idx);
        self.mark_display_rect(b);
        self.xform_op = Some(XformOp {
            layer_idx: idx,
            tool: self.tool,
            before_full,
            origin: sel,
            src,
            half,
            start,
            xf: start,
            drag: None,
            drawn: b,
            tex: None,
            gpu: b.w <= XFORM_GPU_MAX_SIDE && b.h <= XFORM_GPU_MAX_SIDE,
        });
    }

    /// Opens the box whenever a rectangle selection exists and nothing else is
    /// mid-gesture. Skipped on the press frame so a new selection drag is not
    /// stolen by a box opened over the old one.
    fn auto_open_transform(&mut self, ctx: &egui::Context) {
        if self.xform_op.is_some()
            || self.persp_op.is_some()
            || self.tool != Tool::RectSelect
            || self.selection.is_none()
            || self.select_draft.is_some()
            || !self.lasso_path.is_empty()
            || !self.poly_points.is_empty()
            || self.shape_draft.is_some()
            || self.move_op.is_some()
            || ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Primary))
        {
            return;
        }
        if self.doc.layers.get(self.doc.active).is_some_and(|l| l.visible) {
            self.begin_transform();
        }
    }

    /// Writes the transform into the layer: restore the previously drawn rect
    /// from `before_full`, clear the origin, then resample at the new placement.
    fn write_transform(&mut self) {
        let (w, h) = (self.doc.width, self.doc.height);
        let Some(op) = self.xform_op.as_mut() else {
            return;
        };
        let idx = op.layer_idx;
        let prev = op.drawn;
        let next = op.origin.bounds.union(&xform_aabb(&op.xf, op.origin.bounds));
        let layer = &mut self.doc.layers[idx];
        restore_rect(&mut layer.pixels, &op.before_full, w, h, prev);
        clear_masked(&mut layer.pixels, w, &op.origin);
        composite_transformed(&mut layer.pixels, w, h, &op.src, op.origin.bounds, &op.xf);
        op.drawn = next;
        self.doc.touch_layer(idx);
        self.mark_display_rect(prev.union(&next));
    }


    /// Applies the open transform as one undo step and moves the selection to match.
    fn commit_transform(&mut self) {
        self.commit_perspective();
        let Some(op) = self.xform_op.as_ref() else {
            return;
        };
        if op.layer_idx >= self.doc.layers.len() {
            self.xform_op = None;
            return;
        }
        let moved = op.xf != op.start;
        if moved {
            self.write_transform();
        }
        let Some(op) = self.xform_op.take() else {
            return;
        };
        if !moved {
            self.restore_transform_layer(&op);
            return;
        }
        let union = op.origin.bounds.union(&xform_aabb(&op.xf, op.origin.bounds));
        self.push_rect_history(op.layer_idx, union, &op.before_full, "Transform".into());
        match transformed_selection(&op.origin, &op.xf, self.doc.width, self.doc.height) {
            Some(s) => {
                self.selection = Some(s);
                self.status = format!(
                    "Transformed — undo: {}",
                    self.history.undo_label().unwrap_or("")
                );
            }
            None => {
                self.selection = None;
                self.status = "Transformed off-canvas — selection dropped.".into();
            }
        }
    }

    fn cancel_transform(&mut self) {
        if let Some(op) = self.xform_op.take() {
            if op.layer_idx < self.doc.layers.len() {
                self.restore_transform_layer(&op);
            }
            self.status = "Transform cancelled.".into();
        }
    }

    fn restore_transform_layer(&mut self, op: &XformOp) {
        let (w, h) = (self.doc.width, self.doc.height);
        restore_rect(
            &mut self.doc.layers[op.layer_idx].pixels,
            &op.before_full,
            w,
            h,
            op.drawn,
        );
        self.doc.touch_layer(op.layer_idx);
        self.mark_display_rect(op.drawn);
    }

    /// Per-frame transform input. `press` is the canvas-space press point,
    /// `cur` the cursor, `zoom` converts the pixel tolerances to canvas units.
    /// Returns true when a press grabbed the box; a press outside commits the
    /// transform and returns false so the active tool still receives it.
    fn drive_transform(
        &mut self,
        press: Option<(f32, f32)>,
        cur: Option<(f32, f32)>,
        released: bool,
        primary_down: bool,
        shift: bool,
        zoom: f32,
    ) -> bool {
        let Some(op) = self.xform_op.as_ref() else {
            return false;
        };
        if op.layer_idx >= self.doc.layers.len() {
            self.xform_op = None;
            return false;
        }
        if op.tool != self.tool || op.layer_idx != self.doc.active {
            self.commit_transform();
            return false;
        }
        let mut grabbed = false;
        if let Some(p) = press {
            let tol = XFORM_TOL_PX / zoom;
            let gap = XFORM_ROT_GAP_PX / zoom;
            let grab = xform_grab_at(&op.xf, op.half, p, tol, gap);
            match grab {
                Some(g) => {
                    let drag = xform_start_drag(&op.xf, op.half, g, p);
                    if let Some(op) = self.xform_op.as_mut() {
                        op.drag = Some(drag);
                    }
                    grabbed = true;
                }
                None => {
                    self.commit_transform();
                    return false;
                }
            }
        }

        if released {
            if let Some(op) = self.xform_op.as_mut() {
                op.drag = None;
            }
        }
        let Some(op) = self.xform_op.as_mut() else {
            return false;
        };
        if let (true, Some(drag), Some(c)) = (primary_down, op.drag, cur) {
            let new = xform_drag_to(&op.xf, drag, op.half, c, shift);
            if new != op.xf {
                op.xf = new;
                if !op.gpu {
                    self.write_transform();
                }
            }
        }
        grabbed
    }

    /// Opens the free-distort box on the active selection, or on the whole layer
    /// when nothing is selected. Commits any open transform first.
    fn begin_perspective(&mut self) {
        self.commit_transform();
        self.commit_active_stroke();
        let idx = self.doc.active;
        if idx >= self.doc.layers.len() {
            return;
        }
        if !self.doc.layers[idx].visible {
            self.status = "Unhide the layer before distorting it.".into();
            return;
        }
        let w = self.doc.width;
        let origin = match self.selection.clone() {
            Some(s) => s,
            None => Selection::rect(IRect::new(0, 0, self.doc.width, self.doc.height)),
        };
        let b = origin.bounds;
        if b.is_empty() {
            return;
        }
        let src = origin.extract(&self.doc.layers[idx].pixels, w);
        let before_full = self.doc.layers[idx].pixels.clone();
        let start = persp_bounds_corners(b);
        clear_masked(&mut self.doc.layers[idx].pixels, w, &origin);
        self.doc.touch_layer(idx);
        self.mark_display_rect(b);
        self.persp_op = Some(PerspOp {
            layer_idx: idx,
            tool: self.tool,
            before_full,
            origin,
            src,
            start,
            corners: start,
            drag: None,
            drawn: b,
            tex: None,
            gpu: b.w <= XFORM_GPU_MAX_SIDE && b.h <= XFORM_GPU_MAX_SIDE,
        });
        self.status =
            "Drag a corner to distort, drag inside to move, Enter to apply, Esc to cancel."
                .into();
    }

    /// Rebuilds the layer from `before_full` with the distorted selection
    /// content composited in. Returns the touched rect and the coverage mask
    /// (bounds-sized of that rect). An empty mask means nothing landed on canvas.
    fn persp_write(&mut self) -> (IRect, Vec<u8>) {
        let (w, h) = (self.doc.width, self.doc.height);
        let Some(op) = self.persp_op.as_mut() else {
            return (IRect::new(0, 0, 0, 0), Vec::new());
        };
        let idx = op.layer_idx;
        let prev = op.drawn;
        let b = op.origin.bounds;
        let (bx, by) = (b.x, b.y);
        let layer = &mut self.doc.layers[idx];
        restore_rect(&mut layer.pixels, &op.before_full, w, h, prev);
        let warped = match perspective::src_to_quad(b.w, b.h, &op.corners) {
            Some(m) => {
                clear_masked(&mut layer.pixels, w, &op.origin);
                let origin = &op.origin;
                perspective::warp(
                    &mut layer.pixels,
                    w,
                    h,
                    &op.src,
                    b.w as i32,
                    b.h as i32,
                    &m,
                    |px, py| origin.covers(bx + px, by + py),
                )
            }
            None => None,
        };
        let (area, cov) = warped.unwrap_or((b, Vec::new()));
        let drawn = b.union(&area);
        op.drawn = drawn;
        self.doc.touch_layer(idx);
        self.mark_display_rect(prev.union(&drawn));
        (area, cov)
    }

    fn restore_persp_layer(&mut self, op: &PerspOp) {
        let (w, h) = (self.doc.width, self.doc.height);
        restore_rect(
            &mut self.doc.layers[op.layer_idx].pixels,
            &op.before_full,
            w,
            h,
            op.drawn,
        );
        self.doc.touch_layer(op.layer_idx);
        self.mark_display_rect(op.drawn);
    }

    /// Applies the open perspective as one undo step. The distorted area stays
    /// selected, with its mask and outline mapped through the same warp.
    fn commit_perspective(&mut self) {
        let Some(op) = self.persp_op.as_ref() else {
            return;
        };
        if op.layer_idx >= self.doc.layers.len() {
            self.persp_op = None;
            return;
        }
        if op.corners == op.start {
            if let Some(op) = self.persp_op.take() {
                self.restore_persp_layer(&op);
            }
            return;
        }
        let (area, cov) = self.persp_write();
        let Some(op) = self.persp_op.take() else {
            return;
        };
        let union = op.origin.bounds.union(&area);
        self.push_rect_history(op.layer_idx, union, &op.before_full, "Perspective".into());

        let b = op.origin.bounds;
        let mapped = perspective::src_to_quad(b.w, b.h, &op.corners);
        let local: Vec<(f32, f32)> = op
            .origin
            .outline
            .iter()
            .map(|&(x, y)| (x - b.x as f32, y - b.y as f32))
            .collect();
        let outline = match mapped {
            Some(m) => perspective::map_points(&m, &local),
            None => Vec::new(),
        };
        let landed = cov.iter().any(|&c| c > 0);
        if landed {
            let next = Selection {
                shape: op.origin.shape,
                bounds: area,
                mask: Some(cov),
                outline,
            };
            self.selection = next.clamp_to_canvas(self.doc.width, self.doc.height);
        } else {
            self.selection = None;
        }
        self.status = if self.selection.is_some() {
            format!(
                "Distorted — undo: {}",
                self.history.undo_label().unwrap_or("")
            )
        } else {
            "Distorted off-canvas — selection dropped.".into()
        };
    }

    fn cancel_perspective(&mut self) {
        if let Some(op) = self.persp_op.take() {
            if op.layer_idx < self.doc.layers.len() {
                self.restore_persp_layer(&op);
            }
            self.status = "Distort cancelled.".into();
        }
    }

    /// Per-frame distort input; same contract as [`Self::drive_transform`]. A
    /// corner drag that would make the quad non-convex is ignored until the
    /// cursor moves back into a valid position.
    fn drive_perspective(
        &mut self,
        press: Option<(f32, f32)>,
        cur: Option<(f32, f32)>,
        released: bool,
        primary_down: bool,
        zoom: f32,
    ) -> bool {
        let Some(op) = self.persp_op.as_ref() else {
            return false;
        };
        if op.layer_idx >= self.doc.layers.len() {
            self.persp_op = None;
            return false;
        }
        if op.tool != self.tool || op.layer_idx != self.doc.active {
            self.commit_perspective();
            return false;
        }
        let mut grabbed = false;
        if let Some(p) = press {
            let tol = XFORM_TOL_PX / zoom;
            let near = op
                .corners
                .iter()
                .enumerate()
                .map(|(i, c)| (i, ((c.0 - p.0).powi(2) + (c.1 - p.1).powi(2)).sqrt()))
                .filter(|&(_, d)| d <= tol)
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(i, _)| i);
            let grab = if let Some(i) = near {
                Some(PerspDrag::Corner(i))
            } else if perspective::quad_contains(&op.corners, p.0, p.1) {
                Some(PerspDrag::Body { last: p })
            } else {
                None
            };
            match grab {
                Some(d) => {
                    if let Some(op) = self.persp_op.as_mut() {
                        op.drag = Some(d);
                    }
                    grabbed = true;
                }
                None => {
                    self.commit_perspective();
                    return false;
                }
            }
        }

        if released {
            if let Some(op) = self.persp_op.as_mut() {
                op.drag = None;
            }
        }
        let Some(op) = self.persp_op.as_mut() else {
            return false;
        };
        if let (true, Some(drag), Some(c)) = (primary_down, op.drag, cur) {
            let mut next = op.corners;
            let mut new_drag = drag;
            match drag {
                PerspDrag::Corner(i) => next[i] = c,
                PerspDrag::Body { last } => {
                    let (dx, dy) = (c.0 - last.0, c.1 - last.1);
                    for q in next.iter_mut() {
                        q.0 += dx;
                        q.1 += dy;
                    }
                    new_drag = PerspDrag::Body { last: c };
                }
            }
            if next != op.corners && perspective::quad_is_valid(&next) {
                op.corners = next;
                op.drag = Some(new_drag);
                if !op.gpu {
                    self.persp_write();
                }
            }
        }
        grabbed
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
        self.xform_op = None;
        self.persp_op = None;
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

    fn run_export(&mut self) {
        if self.bg_job.is_some() {
            self.status = "Wait for the current save or export to finish.".into();
            return;
        }
        self.commit_transform();
        self.commit_active_stroke();
        let format = self.export_format;
        let picked = match format {
            ExportFormat::Png => crate::platform::pick_export_png().map(|p| ensure_ext(p, "png")),
            ExportFormat::Jpeg => crate::platform::pick_export_jpeg().map(|p| ensure_ext(p, "jpg")),
        };
        let Some(path) = picked else {
            return;
        };
        let scale = self.export_scale_pct as f32 / 100.0;
        let quality = self.export_jpeg_quality;
        let doc = self.doc.clone();
        let thread_path = path.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let res = match format {
                ExportFormat::Png => {
                    crate::formats::export_png_scaled(&doc, &thread_path, scale)
                }
                ExportFormat::Jpeg => {
                    crate::formats::export_jpeg_scaled(&doc, &thread_path, quality, scale)
                }
            };
            let _ = tx.send(res.map_err(|e| e.to_string()));
        });
        self.status = format!("Exporting {}…", path.display());
        self.bg_job = Some(BgJob {
            rx,
            kind: BgJobKind::Export { path },
        });
    }

    /// Writes the project on a worker thread. Clears the dirty flag up front
    /// so edits made during the write re-dirty the document; `poll_bg_job`
    /// restores it if the write fails.
    fn start_save(&mut self, save_as: bool) -> Result<(), ForgeError> {
        if self.bg_job.is_some() {
            self.status = "Wait for the current save or export to finish.".into();
            return Err(ForgeError::Cancelled);
        }
        self.commit_transform();
        self.commit_active_stroke();
        let path = match (&self.current_path, save_as) {
            (Some(p), false) => p.clone(),
            _ => match crate::platform::pick_save_project() {
                Some(p) => ensure_ext(p, "doodl"),
                None => return Err(ForgeError::Cancelled),
            },
        };
        let doc = self.doc.clone();
        let thread_path = path.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let res = crate::formats::save_native(&doc, &thread_path);
            let _ = tx.send(res.map_err(|e| e.to_string()));
        });
        self.doc.mark_saved();
        self.status = format!("Saving {}…", path.display());
        self.bg_job = Some(BgJob {
            rx,
            kind: BgJobKind::Save { path },
        });
        Ok(())
    }

    fn do_save(&mut self) -> Result<(), ForgeError> {
        self.start_save(false)
    }

    fn do_save_as(&mut self) -> Result<(), ForgeError> {
        self.start_save(true)
    }

    /// Applies the result of the worker job started by a save or export.
    fn poll_bg_job(&mut self, ctx: &egui::Context) {
        let Some(job) = self.bg_job.as_ref() else {
            return;
        };
        let outcome = match job.rx.try_recv() {
            Ok(res) => res,
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
                return;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err("background job stopped unexpectedly".to_string())
            }
        };
        let Some(job) = self.bg_job.take() else {
            return;
        };
        let succeeded = outcome.is_ok();
        match (job.kind, outcome) {
            (BgJobKind::Save { path, .. }, Ok(())) => {
                self.push_recent(path.to_string_lossy().to_string());
                self.status = format!("Saved {}", path.display());
                self.current_path = Some(path);
                let _ = std::fs::remove_file(crate::platform::recovery_file());
            }
            (BgJobKind::Save { .. }, Err(e)) => {
                self.doc.dirty = true;
                self.error = Some(format!("Save failed: {e}"));
            }
            (BgJobKind::Export { path }, Ok(())) => {
                self.status = format!("Exported {}", path.display());
            }
            (BgJobKind::Export { .. }, Err(e)) => {
                self.error = Some(format!("Export failed: {e}"));
            }
        }
        if self.exit_after_job {
            self.exit_after_job = false;
            if succeeded {
                if self.doc.dirty {
                    self.confirm_pending = Some("confirm_exit".into());
                } else {
                    self.exit_confirmed = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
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
        let is_project = matches!(ext.as_str(), "doodl" | "cfp");
        let doc = if is_project {
            crate::formats::load_native(p)?
        } else {
            crate::formats::import_image(p)?
        };
        self.doc = doc;
        self.xform_op = None;
        self.persp_op = None;
        self.history.clear();
        self.texture = None;
        self.display_dirty = true;
        self.current_path = if is_project {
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
        // While a transform or distort is open its origin is cleared in the
        // document, so the snapshot uses the layer as it was before the edit.
        let snapshot;
        let pending = match (&self.xform_op, &self.persp_op) {
            (Some(op), _) => Some((op.layer_idx, &op.before_full)),
            (None, Some(op)) => Some((op.layer_idx, &op.before_full)),
            _ => None,
        };
        let doc = match pending {
            Some((idx, before)) if idx < self.doc.layers.len() => {
                let mut d = self.doc.clone();
                d.layers[idx].pixels = before.clone();
                snapshot = d;
                &snapshot
            }
            _ => &self.doc,
        };
        match crate::formats::save_native(doc, &path) {
            Ok(()) => {
                self.status = format!("Autosaved recovery snapshot ({}).", path.display());
            }
            Err(e) => {
                log::warn!("autosave failed: {e}");
            }
        }
    }

    fn undo(&mut self) {
        self.commit_transform();
        self.commit_active_stroke();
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
        self.commit_transform();
        self.commit_active_stroke();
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
pub(crate) fn composite_over_checker(
    comp: &[u8],
    w: u32,
    h: u32,
    style: CheckerStyle,
) -> Vec<u8> {
    let mut out = vec![255u8; w as usize * h as usize * 4];
    let (lo, hi) = match style {
        CheckerStyle::Off => (24, 24),
        CheckerStyle::Dark => (40, 52),
        CheckerStyle::Light => (206, 232),
    };
    for y in 0..h {
        for x in 0..w {
            let i = (y as usize * w as usize + x as usize) * 4;
            let check = ((x / CHECKER_CELL + y / CHECKER_CELL) % 2 == 1) as u8;
            let bg = if check == 1 { hi } else { lo };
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

/// Copies the canvas rows of `rect` (clamped) from `src` into `dst`.
fn restore_rect(dst: &mut [u8], src: &[u8], canvas_w: u32, canvas_h: u32, rect: IRect) {
    let Some(c) = rect.clamp(canvas_w, canvas_h) else {
        return;
    };
    let stride = canvas_w as usize * 4;
    let row_bytes = c.w as usize * 4;
    for ry in 0..c.h as usize {
        let start = (c.y as usize + ry) * stride + c.x as usize * 4;
        dst[start..start + row_bytes].copy_from_slice(&src[start..start + row_bytes]);
    }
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

/// Retargetable feedback with immediate press-down and a gentle release.
fn motion_feedback(ui: &egui::Ui, resp: &egui::Response, channel: &str, target: bool) -> f32 {
    let duration = if channel == "press" && target { 0.0 } else { ui.style().animation_time };
    ui.ctx().animate_bool_with_time_and_easing(resp.id.with(channel), target, duration,
        egui::emath::easing::cubic_out)
}
/// SVG tool button (up to 40px; shrinks with the rail). Returns true when clicked.
fn icon_tool_button(ui: &mut egui::Ui, tool: Tool, selected: bool, size: f32) -> bool {
    let size = Vec2::splat(size.clamp(24.0, 40.0));
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let resp = resp.on_hover_text(tool.name());
    let hover = motion_feedback(ui, &resp, "hover", resp.hovered());
    let selection = motion_feedback(ui, &resp, "selection", selected);
    let press = motion_feedback(ui, &resp, "press", resp.is_pointer_button_down_on());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect.shrink(press), size.x * 0.2,
        ui.visuals().widgets.hovered.weak_bg_fill.gamma_multiply(hover));
    painter.rect_filled(rect.shrink(press), size.x * 0.2,
        ui.visuals().selection.bg_fill.gamma_multiply(selection));
    let tint = ui.visuals().text_color().lerp_to_gamma(ui.visuals().selection.stroke.color, selection);
    let icon_px = (size.x * 0.55).clamp(14.0, 22.0) * (1.0 - press * 0.08);
    let icon_rect = egui::Rect::from_center_size(rect.center(), Vec2::splat(icon_px));
    egui::Image::new(tool.icon())
        .fit_to_exact_size(Vec2::splat(icon_px))
        .tint(tint)
        .paint_at(ui, icon_rect);
    resp.clicked()
}

/// Preset gradients as (name, colours spread evenly from 0 to 1).
const GRADIENT_PRESETS: &[(&str, &[[u8; 3]])] = &[
    ("Gold", &[[28, 30, 40], [250, 200, 0]]),
    ("Black to white", &[[0, 0, 0], [255, 255, 255]]),
    ("Midnight", &[[110, 120, 150], [10, 30, 90], [0, 0, 10]]),
    ("Shadow", &[[40, 40, 44], [0, 0, 0]]),
    ("Silver", &[[255, 255, 255], [90, 90, 96]]),
    ("Spectrum", &[[220, 40, 120], [250, 200, 40], [60, 200, 120]]),
    ("Royal", &[[20, 20, 200], [210, 150, 50], [10, 10, 130]]),
    ("Blood", &[[10, 0, 0], [210, 10, 10]]),
    ("Rose", &[[255, 255, 255], [255, 70, 70]]),
    ("Lime", &[[210, 255, 210], [20, 255, 20]]),
    ("Periwinkle", &[[255, 255, 255], [40, 60, 255]]),
    ("Aqua", &[[20, 230, 210], [240, 150, 40]]),
    ("Meadow", &[[200, 230, 170], [120, 180, 240]]),
    ("Lava", &[[20, 0, 0], [190, 0, 0], [255, 200, 60]]),
    ("Peach", &[[255, 130, 90], [240, 170, 110]]),
    ("Neon", &[[255, 0, 200], [120, 0, 255], [0, 220, 255]]),
    ("Sunset", &[[255, 94, 98], [92, 58, 255]]),
    ("Ocean", &[[0, 198, 255], [0, 82, 212]]),
    ("Fire", &[[255, 224, 71], [214, 40, 40]]),
    ("Forest", &[[168, 224, 99], [20, 94, 74]]),
    ("Candy", &[[255, 154, 206], [120, 115, 245]]),
    ("Dusk", &[[20, 30, 80], [170, 70, 150], [255, 170, 90]]),
    (
        "Rainbow",
        &[[230, 40, 40], [250, 220, 40], [40, 200, 80], [40, 150, 250], [180, 60, 240]],
    ),
    ("Violet", &[[250, 60, 255], [60, 20, 200]]),
];

/// Square preview of a preset, running corner to corner.
fn gradient_tile_image(colors: &[[u8; 3]], size: usize) -> ColorImage {
    let stops: Vec<(f32, [u8; 4])> = colors
        .iter()
        .enumerate()
        .map(|(i, c)| (i as f32 / (colors.len() - 1).max(1) as f32, [c[0], c[1], c[2], 255]))
        .collect();
    let mut px = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let t = (x + y) as f32 / (2 * size - 2) as f32;
            let c = crate::filters::sample_stops(&stops, t);
            px.extend_from_slice(&[c[0] as u8, c[1] as u8, c[2] as u8, 255]);
        }
    }
    ColorImage::from_rgba_unmultiplied([size, size], &px)
}

/// Strip showing the gradient over a checkerboard, so transparent stops read
/// correctly. Clicking it opens the gradient editor.
fn gradient_preview_bar(ui: &mut egui::Ui, stops: &[(f32, [u8; 4])]) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(150.0, 22.0), egui::Sense::click());
    gradient_strip(ui, rect, stops, resp.hovered(), 3.0);
    resp
}

fn gradient_strip(
    ui: &egui::Ui,
    rect: egui::Rect,
    stops: &[(f32, [u8; 4])],
    hovered: bool,
    rounding: f32,
) {
    let painter = ui.painter_at(rect);
    let cell = 6.0;
    let cols = (rect.width() / cell).ceil() as i32;
    let rows = (rect.height() / cell).ceil() as i32;
    for cy in 0..rows {
        for cx in 0..cols {
            let shade = if (cx + cy) % 2 == 0 { 200 } else { 150 };
            let min = rect.min + Vec2::new(cx as f32 * cell, cy as f32 * cell);
            painter.rect_filled(
                egui::Rect::from_min_size(min, Vec2::splat(cell)),
                0.0,
                Color32::from_gray(shade),
            );
        }
    }
    let mut pts = crate::filters::sorted_stops(stops);
    if let (Some(&first), Some(&last)) = (pts.first(), pts.last()) {
        if first.0 > 0.0 {
            pts.insert(0, (0.0, first.1));
        }
        if last.0 < 1.0 {
            pts.push((1.0, last.1));
        }
        let mut mesh = egui::Mesh::default();
        for (p, c) in &pts {
            let x = rect.left() + p * rect.width();
            let col = Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3]);
            mesh.colored_vertex(egui::pos2(x, rect.top()), col);
            mesh.colored_vertex(egui::pos2(x, rect.bottom()), col);
        }
        for i in 0..pts.len() as u32 - 1 {
            let b = i * 2;
            mesh.add_triangle(b, b + 1, b + 2);
            mesh.add_triangle(b + 1, b + 3, b + 2);
        }
        painter.add(egui::Shape::mesh(mesh));
    }
    painter.rect_stroke(
        rect,
        rounding,
        egui::Stroke::new(1.0, if hovered { ACCENT } else { Color32::from_gray(90) }),
        egui::StrokeKind::Inside,
    );
}

const ACCENT: Color32 = Color32::from_rgb(0, 150, 220);

/// Doodl's look: one accent colour, rounded widgets, layered dark greys (or the
/// light equivalent). Applied at startup and whenever the theme changes.
fn apply_style(ctx: &egui::Context, theme: Theme) {
    let dark = theme == Theme::Dark;
    let mut v = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    v.selection.bg_fill = ACCENT;
    v.selection.stroke = egui::Stroke::new(1.0, Color32::WHITE);
    v.hyperlink_color = if dark {
        Color32::from_rgb(90, 190, 255)
    } else {
        Color32::from_rgb(0, 110, 180)
    };
    v.window_corner_radius = egui::CornerRadius::same(10);
    v.menu_corner_radius = egui::CornerRadius::same(8);
    let r = egui::CornerRadius::same(5);
    v.widgets.noninteractive.corner_radius = r;
    v.widgets.inactive.corner_radius = r;
    v.widgets.hovered.corner_radius = r;
    v.widgets.active.corner_radius = r;
    v.widgets.open.corner_radius = r;
    if dark {
        v.panel_fill = Color32::from_rgb(28, 29, 32);
        v.window_fill = Color32::from_rgb(34, 35, 39);
        v.extreme_bg_color = Color32::from_rgb(18, 19, 21);
        v.widgets.inactive.weak_bg_fill = Color32::from_rgb(50, 52, 58);
        v.widgets.inactive.bg_fill = Color32::from_rgb(50, 52, 58);
        v.widgets.hovered.weak_bg_fill = Color32::from_rgb(66, 69, 77);
        v.widgets.hovered.bg_fill = Color32::from_rgb(66, 69, 77);
        v.widgets.active.weak_bg_fill = Color32::from_rgb(0, 120, 180);
        v.widgets.active.bg_fill = Color32::from_rgb(0, 120, 180);
        v.window_stroke = egui::Stroke::new(1.0, Color32::from_rgb(64, 66, 72));
    }
    ctx.set_visuals(v);
    ctx.global_style_mut(|s| {
        s.spacing.button_padding = Vec2::new(8.0, 3.0);
        s.spacing.interact_size.y = 22.0;
    });
}

/// Layer visibility glyph: open eye when shown, struck-through eye when hidden.
fn eye_icon(visible: bool) -> egui::ImageSource<'static> {
    if visible {
        egui::include_image!("../assets/icons/eye.svg")
    } else {
        egui::include_image!("../assets/icons/eye-off.svg")
    }
}

/// Compact square icon button (hover highlight, tooltip). Returns the response.
fn icon_button(
    ui: &mut egui::Ui,
    src: egui::ImageSource<'static>,
    tint: Color32,
    tip: &str,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(22.0), egui::Sense::click());
    let resp = resp.on_hover_text(tip);
    let hover = motion_feedback(ui, &resp, "hover", resp.hovered());
    let press = motion_feedback(ui, &resp, "press", resp.is_pointer_button_down_on());
    ui.painter_at(rect).rect_filled(rect, 5.0,
        ui.visuals().widgets.hovered.weak_bg_fill.gamma_multiply(hover));
    let icon_rect = egui::Rect::from_center_size(rect.center(), Vec2::splat(15.0 * (1.0 - press * 0.08)));
    egui::Image::new(src)
        .fit_to_exact_size(Vec2::splat(15.0))
        .tint(if resp.hovered() {
            Color32::WHITE
        } else {
            tint
        })
        .paint_at(ui, icon_rect);
    resp
}

/// Icon button with an explicit hit size and a square plate, for control bars
/// where the small 22 px `icon_button` reads as decoration. The plate lightens
/// on hover and darkens while pressed, so it behaves like a real button.
fn icon_button_sized(
    ui: &mut egui::Ui,
    src: egui::ImageSource<'static>,
    tint: Color32,
    size: f32,
    tip: &str,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::click());
    let resp = resp.on_hover_text(tip);
    let hover = motion_feedback(ui, &resp, "hover", resp.hovered());
    let press = motion_feedback(ui, &resp, "press", resp.is_pointer_button_down_on());
    let fill = ui.visuals().widgets.inactive.bg_fill
        .lerp_to_gamma(ui.visuals().widgets.hovered.bg_fill, hover)
        .lerp_to_gamma(ui.visuals().widgets.active.bg_fill, press);
    ui.painter_at(rect).rect_filled(rect.shrink(1.0 + press), 5.0, fill);
    let icon = (size * 0.55).max(14.0) * (1.0 - press * 0.08);
    egui::Image::new(src)
        .fit_to_exact_size(Vec2::splat(icon))
        .tint(if resp.hovered() {
            Color32::WHITE
        } else {
            tint
        })
        .paint_at(ui, egui::Rect::from_center_size(rect.center(), Vec2::splat(icon)));
    resp
}

/// Left-aligned, ellipsized row label that paints its own selection/hover
/// background. `Button` centers its text inside a fixed-size slot, which made
/// short brush and pack names look adrift; this keeps them flush left.
fn row_label(ui: &mut egui::Ui, width: f32, text: &str, active: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 22.0), egui::Sense::click());
    let hover = motion_feedback(ui, &resp, "hover", resp.hovered());
    let selection = motion_feedback(ui, &resp, "selection", active);
    ui.painter().rect_filled(rect, 2.0,
        ui.visuals().widgets.hovered.weak_bg_fill.gamma_multiply(hover));
    ui.painter().rect_filled(rect, 2.0,
        ui.visuals().selection.bg_fill.gamma_multiply(selection));
    let color = if active {
        ui.visuals().selection.stroke.color
    } else {
        ui.visuals().text_color()
    };
    let mut text_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(Vec2::new(5.0, 1.0)))
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    text_ui.add(
        egui::Label::new(egui::RichText::new(text).color(color))
            .truncate()
            .selectable(false)
            .sense(egui::Sense::hover()),
    );
    resp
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

pub(crate) fn load_settings() -> AppSettings {
    let path = crate::platform::settings_file();
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_settings(s: &AppSettings) {
    let path = crate::platform::settings_file();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(s) = serde_json::to_string_pretty(s) {
        let _ = std::fs::write(path, s);
    }
}

/// List display adapters via CIM (works on every Windows incl. laptops
/// with hybrid graphics). Probed lazily; empty list = not available.
fn detect_gpus() -> Vec<GpuInfo> {
    let out = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Get-CimInstance Win32_VideoController | ForEach-Object { \"$($_.Name)||$($_.AdapterRAM)\" }",
        ])
        .output();
    let Ok(out) = out else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut gpus: Vec<GpuInfo> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (name, vram) = match line.split_once("||") {
            Some((n, v)) => (n.trim().to_string(), v.trim().parse::<u64>().unwrap_or(0)),
            None => (line.to_string(), 0),
        };
        if !name.is_empty() && !gpus.iter().any(|g| g.name == name) {
            gpus.push(GpuInfo { name, vram });
        }
    }
    gpus
}

/// Persisted imported brush presets: name + tool + config + the pack/// (file stem) they came from, so the selector can group them in folders.
#[derive(serde::Serialize, serde::Deserialize)]
struct ImportedPreset {
    name: String,
    tool: BrushTool,
    config: BrushConfig,
    source: String,
}

fn load_imported_presets() -> (Vec<BrushPreset>, HashMap<String, String>) {
    let path = crate::platform::presets_file();
    let mut presets = Vec::new();
    let mut sources = HashMap::new();
    let Ok(text) = std::fs::read_to_string(path) else {
        return (presets, sources);
    };
    let Ok(list) = serde_json::from_str::<Vec<ImportedPreset>>(&text) else {
        return (presets, sources);
    };
    for ip in list {
        sources.insert(ip.name.clone(), ip.source);
        presets.push(BrushPreset {
            name: ip.name,
            tool: ip.tool,
            config: ip.config,
        });
    }
    (presets, sources)
}

fn save_imported_presets(app: &DoodlApp) {
    let path = crate::platform::presets_file();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let list: Vec<ImportedPreset> = app
        .presets
        .iter()
        .filter_map(|p| {
            app.preset_sources.get(&p.name).map(|source| ImportedPreset {
                name: p.name.clone(),
                tool: p.tool,
                config: p.config.clone(),
                source: source.clone(),
            })
        })
        .collect();
    if let Ok(s) = serde_json::to_string_pretty(&list) {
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
    mix(cfg.hue_jitter.to_bits() as u64);
    mix(cfg.sat_jitter.to_bits() as u64);
    mix(cfg.val_jitter.to_bits() as u64);
    mix(cfg.edge_boost.to_bits() as u64);
    mix(cfg.pressure_size as u64);
    mix(cfg.pressure_opacity as u64);
    mix(cfg.min_size.to_bits() as u64);
    mix(cfg.min_opacity.to_bits() as u64);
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

/// One-line summary of what shapes a preset's stroke (used by the library rows).
fn brush_summary(p: &BrushPreset) -> String {
    let mut bits = vec![
        format!("{:.0} px", p.config.size),
        format!("{:.0}% opacity", p.config.opacity * 100.0),
    ];
    if p.config.pressure_size {
        bits.push(format!("taper to {:.0}%", p.config.min_size * 100.0));
    }
    if p.config.pressure_opacity {
        bits.push(format!("fade to {:.0}%", p.config.min_opacity * 100.0));
    }
    if let Some(t) = &p.config.tip {
        bits.push(format!("tip {}", t.name));
    }
    bits.push(format!("{}", p.tool.name()));
    bits.join(" · ")
}

/// 132x40 stroke preview for the brush panel.
fn render_brush_preview(cfg: &BrushConfig, fg: [u8; 4], eraser: bool) -> ColorImage {
    render_brush_preview_sized(cfg, fg, eraser, 132, 40)
}

/// Stroke preview at an arbitrary size: a gentle arch with a 0→1→0 pressure
/// ramp, so taper (size) and fading (opacity) read at a glance. Painted over
/// a faint checker with the given FG color (`eraser` carves instead). The dab
/// size is clamped so very large brushes still read as a stroke, not a box.
fn render_brush_preview_sized(
    cfg: &BrushConfig,
    fg: [u8; 4],
    eraser: bool,
    w: u32,
    h: u32,
) -> ColorImage {
    let mut px = vec![0u8; w as usize * h as usize * 4];
    for y in 0..h {
        for x in 0..w {
            let bg = if ((x / 5 + y / 5) % 2) == 0 { 46 } else { 58 };
            let i = (y as usize * w as usize + x as usize) * 4;
            px[i..i + 4].copy_from_slice(&[bg, bg, bg, 255]);
        }
    }
    let mut bcfg = cfg.sanitized();
    bcfg.size = bcfg.size.clamp(1.0, h as f32 * 0.65);
    bcfg.color = fg;
    let n = 44;
    // Margin and arch amplitude scale with the height so the stroke stays
    // inside the box whatever the preview size.
    let margin = h as f32 * 0.22;
    let amp = h as f32 * 0.22;
    let mut prev: Option<((f32, f32), f32)> = None;
    for i in 0..=n {
        let t = i as f32 / n as f32;
        let x = margin + t * (w as f32 - 2.0 * margin);
        let y = h as f32 * 0.52 + (t * std::f32::consts::PI).sin() * amp;
        let p = (t * std::f32::consts::PI).sin().powf(0.75).clamp(0.0, 1.0);
        if let Some(((ax, ay), ap)) = prev {
            for d in &crate::brush::build_dabs(BrushTool::Brush, &bcfg, ax, ay, ap, x, y, p) {
                let mut dd = *d;
                dd.eraser = eraser;
                crate::brush::apply_dab(&mut px, w, h, &dd, cfg.tip.as_ref(), None);
            }
        }
        prev = Some(((x, y), p));
    }
    ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &px)
}

/// Hue ring texture: angle = hue, radius across the ring = saturation.
/// Hue wheel rendered as a ring: full-saturation hue on an annulus,
/// transparent middle so the picker shows through.
/// The annulus runs from 0.79 to the texture edge so the wheel spans the full
/// width of the sidebar at any size; the rim is feathered by about one texel
/// so a resized sidebar does not show a hard, jagged edge.
fn hue_ring_image(size: u32) -> ColorImage {
    use crate::common::hsv_to_rgb;
    let mut px = vec![0u8; size as usize * size as usize * 4];
    // One texel of radius, in normalised units, for the soft edges.
    let feather = 1.0 / (size as f32 * 0.5).max(1.0);
    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 + 0.5) / size as f32 * 2.0 - 1.0;
            let dy = (y as f32 + 0.5) / size as f32 * 2.0 - 1.0;
            let r = (dx * dx + dy * dy).sqrt();
            let inside = ((r - 0.79) / feather).clamp(0.0, 1.0);
            let outside = ((1.0 - r) / feather).clamp(0.0, 1.0);
            let alpha = (inside * outside * 255.0).round() as u8;
            if alpha == 0 {
                continue;
            }
            let mut hue = dy.atan2(dx).to_degrees();
            if hue < 0.0 {
                hue += 360.0;
            }
            let [nr, ng, nb] = hsv_to_rgb(hue, 1.0, 1.0);
            let i = (y as usize * size as usize + x as usize) * 4;
            px[i..i + 4].copy_from_slice(&[nr, ng, nb, alpha]);
        }
    }
    ColorImage::from_rgba_unmultiplied([size as usize, size as usize], &px)
}

/// Plot of the pen response curve: x = raw pressure, y = the pressure the
/// brush receives. The faint diagonal is the 1:1 reference, so a curve that
/// departs from linear is readable at a glance.
fn pressure_curve_preview(ui: &mut egui::Ui, sensitivity: f32) {
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), 44.0),
        egui::Sense::hover(),
    );
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, ui.visuals().extreme_bg_color);
    painter.line_segment(
        [rect.left_bottom(), rect.right_top()],
        egui::Stroke::new(
            1.0,
            ui.visuals().widgets.noninteractive.bg_stroke.color,
        ),
    );
    let curve = ui.visuals().selection.bg_fill;
    let mut prev: Option<egui::Pos2> = None;
    for i in 0..=48 {
        let x = i as f32 / 48.0;
        let y = crate::brush::apply_pressure_curve(x, sensitivity);
        let p = egui::pos2(
            rect.left() + x * rect.width(),
            rect.bottom() - y * rect.height(),
        );
        if let Some(q) = prev {
            painter.line_segment([q, p], egui::Stroke::new(1.5, curve));
        }
        prev = Some(p);
    }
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
/// Layer thumbnail: the layer's pixels with their alpha kept, so the row can
/// draw the transparency checker underneath (Photoshop-style).
fn layer_thumbnail(layer: &crate::document::Layer, full_w: u32, full_h: u32) -> ColorImage {
    let tw = 48u32;
    let th = ((full_h as f32 * tw as f32 / full_w as f32).round() as u32).clamp(1, 48);
    let mut px = Vec::with_capacity(tw as usize * th as usize * 4);
    for y in 0..th {
        for x in 0..tw {
            let sx = ((x as f32 * full_w as f32 / tw as f32) as u32).min(full_w - 1);
            let sy = ((y as f32 * full_h as f32 / th as f32) as u32).min(full_h - 1);
            let s = layer.pixel(full_w, sx, sy);
            px.extend_from_slice(&[s[0], s[1], s[2], s[3]]);
        }
    }
    ColorImage::from_rgba_unmultiplied([tw as usize, th as usize], &px)
}

/// Greyscale preview of a layer mask (white = visible, black = hidden),
/// sampled the same way as [`layer_thumbnail`].
fn mask_thumbnail(mask: &[u8], full_w: u32, full_h: u32) -> ColorImage {
    let tw = 48u32;
    let th = ((full_h as f32 * tw as f32 / full_w as f32).round() as u32).clamp(1, 48);
    let mut px = Vec::with_capacity(tw as usize * th as usize * 4);
    for y in 0..th {
        for x in 0..tw {
            let sx = ((x as f32 * full_w as f32 / tw as f32) as u32).min(full_w - 1);
            let sy = ((y as f32 * full_h as f32 / th as f32) as u32).min(full_h - 1);
            let v = mask[(sy * full_w + sx) as usize];
            px.extend_from_slice(&[v, v, v, 255]);
        }
    }
    ColorImage::from_rgba_unmultiplied([tw as usize, th as usize], &px)
}

/// Paint the classic transparency checkerboard (two greys, `cell` px squares).
/// Paints the outline of a tip stamp centred on `center`, scaled as the engine
/// stamps it (longest side = `screen_size`) and turned by the authored tip
/// rotation. The outline traces the alpha mask edge on a grid of at most 64
/// cells per side. Returns false when the stamp is too small to outline.
fn paint_tip_outline(
    painter: &egui::Painter,
    tip: &crate::brush::BrushTip,
    screen_size: f32,
    center: egui::Pos2,
    stroke_angle: f32,
) -> bool {
    let (w, h) = (tip.w as f32, tip.h as f32);
    let long = w.max(h);
    let s = screen_size / long;
    if s * long < 3.0 {
        return false;
    }
    let (gw, gh) = if tip.w >= tip.h {
        (64, ((64.0 * h / w).round() as u32).max(1))
    } else {
        (((64.0 * w / h).round() as u32).max(1), 64)
    };
    let inside = |i: i32, j: i32| -> bool {
        if i < 0 || j < 0 || i >= gw as i32 || j >= gh as i32 {
            return false;
        }
        let tx = ((i as f32 + 0.5) / gw as f32 * w).min(w - 1.0) as usize;
        let ty = ((j as f32 + 0.5) / gh as f32 * h).min(h - 1.0) as usize;
        tip.alpha[ty * tip.w as usize + tx] >= 128
    };
    let (sin, cos) = (tip.rotation + stroke_angle).sin_cos();
    // Tip-pixel offset from the stamp centre -> screen point.
    let to_screen = |u: f32, v: f32| {
        center + egui::vec2(cos * u - sin * v, sin * u + cos * v) * s
    };
    let ax = |i: f32| (i / gw as f32 - 0.5) * w;
    let ay = |j: f32| (j / gh as f32 - 0.5) * h;
    let mut edges: Vec<[egui::Pos2; 2]> = Vec::new();
    for j in 0..gh as i32 {
        for i in 0..gw as i32 {
            if !inside(i, j) {
                continue;
            }
            let (x0, x1) = (ax(i as f32), ax(i as f32 + 1.0));
            let (y0, y1) = (ay(j as f32), ay(j as f32 + 1.0));
            if !inside(i - 1, j) {
                edges.push([to_screen(x0, y0), to_screen(x0, y1)]);
            }
            if !inside(i + 1, j) {
                edges.push([to_screen(x1, y0), to_screen(x1, y1)]);
            }
            if !inside(i, j - 1) {
                edges.push([to_screen(x0, y0), to_screen(x1, y0)]);
            }
            if !inside(i, j + 1) {
                edges.push([to_screen(x0, y1), to_screen(x1, y1)]);
            }
        }
    }
    for e in &edges {
        painter.line_segment(*e, egui::Stroke::new(2.5, Color32::BLACK));
    }
    for e in &edges {
        painter.line_segment(*e, egui::Stroke::new(1.2, Color32::WHITE));
    }
    true
}

/// Insertion gap (0..=n, in layer-index space) under the pointer's `y`: the
/// layers at or above the gap are the rows whose centre sits above the
/// pointer. `rows` holds one rect per layer, indexed by layer.
fn layer_drop_gap(rows: &[egui::Rect], y: f32) -> usize {
    rows.len() - rows.iter().filter(|r| r.center().y <= y).count()
}

fn paint_checker(ui: &egui::Ui, rect: egui::Rect, cell: f32) {
    let dark = Color32::from_gray(150);
    let light = Color32::from_gray(190);
    ui.painter().rect_filled(rect, 0.0, dark);
    let cols = (rect.width() / cell).ceil() as i32;
    let rows = (rect.height() / cell).ceil() as i32;
    for j in 0..rows {
        for i in 0..cols {
            if (i + j) % 2 == 0 {
                continue;
            }
            let x0 = rect.min.x + i as f32 * cell;
            let y0 = rect.min.y + j as f32 * cell;
            let cell_rect = egui::Rect::from_min_max(
                egui::pos2(x0, y0),
                egui::pos2((x0 + cell).min(rect.max.x), (y0 + cell).min(rect.max.y)),
            );
            ui.painter().rect_filled(cell_rect, 0.0, light);
        }
    }
}

/// Largest size with `src`'s aspect ratio that still fits inside `avail`.
pub(crate) fn fit_size(avail: Vec2, src: Vec2) -> Vec2 {
    if src.x <= 0.0 || src.y <= 0.0 {
        return avail;
    }
    let s = (avail.x / src.x).min(avail.y / src.y);
    Vec2::new(src.x * s, src.y * s)
}

// ---------------------------------------------------------------------------
// eframe::App (0.36 API: ui instead of update)
// ---------------------------------------------------------------------------

impl eframe::App for DoodlApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let frame_t0 = Instant::now();
        let reduce_motion = self.settings.reduce_motion || crate::platform_win::system_reduced_motion();
        ctx.global_style_mut(|s| s.animation_time = if reduce_motion { 0.0 } else { 0.16 });
        self.frame_count += 1;
        // Install the Windows pen hook (idempotent; enables real pressure).
        crate::platform_win::install_for_frame(frame);
        self.sync_discord_presence();

        // Intercept window close when dirty — unless the user already
        // confirmed the exit (otherwise "Exit without saving" would be
        // re-cancelled every frame and the app could never close).
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        if close_requested && !self.exit_confirmed {
            if self.bg_job.is_some() {
                // Let the write finish so the file isn't cut off mid-save.
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.exit_after_job = true;
            } else if self.doc.dirty && self.confirm_pending.is_none() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.confirm_pending = Some("confirm_exit".into());
            }
        }
        self.poll_bg_job(&ctx);

        self.handle_shortcuts(&ctx);
        // Paint-on-mask only applies while a brush tool is active on a layer
        // that has a mask; otherwise strokes would hit pixels unexpectedly.
        if self.mask_edit
            && (self.tool.brush_tool().is_none()
                || self.doc.layers.get(self.doc.active).map_or(true, |l| l.mask.is_none()))
        {
            self.mask_edit = false;
        }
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
            .default_size(300.0)
            // Slim margins so the rail still works as an icon strip.
            .frame(
                egui::Frame::side_top_panel(ui.style())
                    .inner_margin(egui::Margin::symmetric(4, 2)),
            )
            .show(ui, |ui| {
                Self::clipped_panel_content(ui, |ui| self.left_toolbar(ui));
            });

        egui::Panel::right("right")
            .resizable(true)
            .default_size(264.0)
            .min_size(88.0)
            .show(ui, |ui| {
                Self::clipped_panel_content(ui, |ui| self.right_panels(ui));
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
            || self.pixel_stroke.is_some()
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

impl DoodlApp {
    /// Runs one bound action. Tool actions switch the tool; the rest mirror the menu commands.
    fn run_shortcut(&mut self, ctx: &egui::Context, action: crate::keymap::Action) {
        use crate::keymap::Action as A;
        let tool = match action {
            A::Brush => Some(Tool::Brush),
            A::Pencil => Some(Tool::Pencil),
            A::Eraser => Some(Tool::Eraser),
            A::Eyedropper => Some(Tool::Eyedropper),
            A::Hand => Some(Tool::Hand),
            A::Fill => Some(Tool::Fill),
            A::Line => Some(Tool::Line),
            A::Gradient => Some(Tool::Gradient),
            A::MagicWand => Some(Tool::MagicWand),
            A::Smudge => Some(Tool::Smudge),
            A::Liquify => Some(Tool::Liquify),
            A::Text => Some(Tool::Text),
            A::Rectangle => Some(Tool::Rectangle),
            A::Ellipse => Some(Tool::Ellipse),
            A::RectSelect => Some(Tool::RectSelect),
            A::Move => Some(Tool::Move),
            A::Crop => Some(Tool::Crop),
            _ => None,
        };
        if let Some(t) = tool {
            self.tool = t;
            return;
        }
        match action {
            A::SwapColors => {
                std::mem::swap(&mut self.fg, &mut self.bg);
                if self.tool.brush_tool().is_some() {
                    self.brush.color = self.fg;
                }
                self.sync_picker_from_fg();
            }
            A::BrushSmaller => {
                self.brush.size = (self.brush.size - 4.0).clamp(0.5, 500.0);
                self.active_preset = None;
            }
            A::BrushLarger => {
                self.brush.size = (self.brush.size + 4.0).clamp(0.5, 500.0);
                self.active_preset = None;
            }
            A::Undo => self.undo(),
            A::Redo => self.redo(),
            A::Save | A::SaveAs => {
                let r = if action == A::SaveAs {
                    self.do_save_as()
                } else {
                    self.do_save()
                };
                if let Err(e) = r {
                    if !matches!(e, ForgeError::Cancelled) {
                        self.error = Some(e.to_string());
                    }
                }
            }
            A::Open => {
                if let Err(e) = self.do_open(ctx) {
                    if !matches!(e, ForgeError::Cancelled) {
                        self.error = Some(e.to_string());
                    }
                }
            }
            A::New => self.show_new_doc = true,
            A::SelectAll => {
                self.commit_transform();
                self.selection = Some(Selection::rect(IRect::new(
                    0,
                    0,
                    self.doc.width,
                    self.doc.height,
                )));
                self.status = "Selected all.".into();
            }
            A::ZoomIn => self.zoom = (self.zoom * 1.2).clamp(0.05, 16.0),
            A::ZoomOut => self.zoom = (self.zoom / 1.2).clamp(0.05, 16.0),
            A::ZoomReset => {
                self.zoom = 1.0;
                self.pan = Vec2::ZERO;
            }
            A::Copy => self.copy_selection(false),
            A::Cut => self.copy_selection(true),
            A::Paste => self.paste_clipboard(),
            _ => {}
        }
    }

    /// While a shortcut is being rebound, the next key press becomes its binding.
    /// Returns true when the capture consumed this frame's input.
    fn capture_rebinding(&mut self, ctx: &egui::Context) -> bool {
        let Some(action) = self.rebinding else {
            return false;
        };
        let press = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => Some((*key, *modifiers)),
                _ => None,
            })
        });
        let Some((key, modifiers)) = press else {
            return true;
        };
        self.rebinding = None;
        if key == egui::Key::Escape {
            self.status = "Rebind cancelled.".into();
        } else if key == egui::Key::Delete {
            self.settings.keymap.set(action, None);
            self.status = format!("{} is now unbound.", action.label());
        } else if crate::keymap::is_reserved(key) {
            self.status = format!("{} is reserved and cannot be bound.", key.name());
        } else {
            let binding = crate::keymap::Binding::from_press(key, modifiers);
            self.status = format!("{} bound to {}.", action.label(), binding.label());
            self.settings.keymap.set(action, Some(binding));
        }
        save_settings(&self.settings);
        true
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        // Only a live text edit should swallow keys — clicking a regular
        // widget (button/slider/combo) also sets egui's memory focus, and
        // using that would silently disable every shortcut afterwards.
        self.pump_text_input(ctx);
        if self.capture_rebinding(ctx) {
            return;
        }
        let typing = ctx.text_edit_focused() || self.text_draft.is_some();
        let typing_now = ctx.text_edit_focused();
        let keymap = self.settings.keymap.clone();
        let fired: Vec<crate::keymap::Action> = ctx.input(|i| {
            use crate::keymap::Action;
            let mut out: Vec<Action> = Action::ALL
                .iter()
                .copied()
                .filter(|a| keymap.binding(*a).is_some_and(|b| b.pressed(i)))
                .collect();
            // Built-in aliases: Ctrl+Y redoes and Ctrl+Plus zooms in.
            if i.modifiers.command && i.key_pressed(egui::Key::Y) && !out.contains(&Action::Redo) {
                out.push(Action::Redo);
            }
            if i.modifiers.command
                && i.key_pressed(egui::Key::Plus)
                && !out.contains(&Action::ZoomIn)
            {
                out.push(Action::ZoomIn);
            }
            out
        });
        for action in fired {
            let ctrl_bound = keymap.binding(action).is_some_and(|b| b.ctrl);
            if (ctrl_bound && typing_now) || (!ctrl_bound && typing) {
                continue;
            }
            self.run_shortcut(ctx, action);
        }
        // Selection keys. Escape, Delete and Enter are fixed and cannot be rebound.
        let (esc, del, enter) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Escape),
                i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace),
                i.key_pressed(egui::Key::Enter),
            )
        });
        // While a text draft is open these keys edit the text, not the selection.
        let text_open = self.text_draft.is_some();
        let (esc, del, enter) = (esc && !text_open, del && !text_open, enter && !text_open);
        // Esc first undoes an in-progress move/scale/rotate; a second Esc
        // (box back at identity) drops the selection.
        let xform_moved = self
            .xform_op
            .as_ref()
            .is_some_and(|op| op.xf != op.start);
        if esc && self.persp_op.is_some() {
            self.cancel_perspective();
        } else if esc && xform_moved {
            self.cancel_transform();
        } else if esc {
            self.cancel_transform();
            self.cancel_move();
            self.shape_draft = None;
            self.select_draft = None;
            self.lasso_path.clear();
            self.poly_points.clear();
            self.crop_anchor = None;
            self.crop_origin = None;
            if self.selection.take().is_some() {
                self.status = "Selection cleared.".into();
            }
        }
        // delete_selection commits an open transform first, so Delete removes the transformed result.
        if del && !typing_now && self.move_op.is_none() {
            self.delete_selection();
        }
        if enter && !typing_now {
            if self.tool == Tool::RectSelect
                && matches!(
                    self.select_shape,
                    SelectionShape::Polygon | SelectionShape::Smooth
                )
                && !self.poly_points.is_empty()
            {
                self.close_poly_points();
            } else if self.xform_op.is_some() || self.persp_op.is_some() {
                self.commit_transform();
            } else if self.tool == Tool::Crop && self.crop_rect.is_some() {
                self.apply_crop();
            }
        }
    }

    fn menu_bar(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        use egui::containers::menu::{MenuButton, MenuConfig};
        // Menus stay open while you click toggles, sliders and presets inside
        // them; they close on a click outside. File and Help hold one-shot
        // commands (dialogs, quit), so they keep the close-on-click default.
        let stay_open = MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        egui::MenuBar::new().config(stay_open).ui(ui, |ui| {
            MenuButton::new("File").config(MenuConfig::new()).ui(ui, |ui| {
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
                    if let Err(e) = self.do_save() {
                        if !matches!(e, ForgeError::Cancelled) {
                            self.error = Some(e.to_string());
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
                if ui.button("Export…").clicked() {
                    self.show_export = true;
                }
                ui.separator();
                if ui.button("Import reference image…").clicked() {
                    match self.import_reference(ctx) {
                        Ok(()) => {}
                        Err(ForgeError::Cancelled) => {}
                        Err(e) => self.error = Some(e.to_string()),
                    }
                }
                ui.separator();
                if ui.button("Open Recovery Snapshot").clicked() {
                    let rec = crate::platform::recovery_file();
                    match crate::formats::load_native(&rec) {
                        Ok(d) => {
                            self.doc = d;
                            self.xform_op = None;
                            self.persp_op = None;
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
                    self.commit_transform();
                    let before = self.doc.clone();
                    self.doc.clear_active_layer();
                    let after = self.doc.clone();
                    self.history.push_structure("Clear layer", &before, &after);
                    self.mark_composite_dirty();
                }
                if ui.button("Fill Layer with FG").clicked() {
                    self.commit_transform();
                    let before = self.doc.clone();
                    self.doc.fill_active_layer(self.fg);
                    let after = self.doc.clone();
                    self.history.push_structure("Fill layer", &before, &after);
                    self.mark_composite_dirty();
                }
                ui.separator();
                if ui.button("Select All  (Ctrl+A)").clicked() {
                    self.commit_transform();
                    self.selection = Some(Selection::rect(IRect::new(
                        0,
                        0,
                        self.doc.width,
                        self.doc.height,
                    )));
                    self.status = "Selected all.".into();
                }
                if ui.button("Deselect  (Esc)").clicked() {
                    self.commit_transform();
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
                if ui.button("Perspective").clicked() {
                    self.begin_perspective();
                }
                ui.menu_button("Filters", |ui| {
                    for (label, kind) in FILTER_PRESETS {
                        if ui.button(label).clicked() {
                            self.apply_pixel_filter(label, move |px, w, h| {
                                crate::filters::apply(kind, px, w, h)
                            });
                        }
                    }
                });
                if ui.button("Flip Horizontal").clicked() {
                    self.commit_transform();
                    let before = self.doc.clone();
                    self.doc.flip_horizontal();
                    let after = self.doc.clone();
                    self.history
                        .push_structure("Flip horizontal", &before, &after);
                    self.mark_composite_dirty();
                }
                if ui.button("Flip Vertical").clicked() {
                    self.commit_transform();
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
                    self.commit_transform();
                    let before = self.doc.clone();
                    self.doc.add_layer(None);
                    let after = self.doc.clone();
                    self.history.push_structure("Add layer", &before, &after);
                    self.mark_composite_dirty();
                }
                if ui.button("Duplicate Layer").clicked() {
                    self.commit_transform();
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
                    self.commit_transform();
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
                    self.commit_transform();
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
                ui.checkbox(&mut self.show_grid, "Show grid");
                ui.checkbox(&mut self.show_rulers, "Show rulers");
                if self.reference.is_some() {
                    ui.checkbox(&mut self.show_reference, "Reference image panel");
                }
                ui.horizontal(|ui| {
                    ui.label("Grid size");
                    ui.add(egui::DragValue::new(&mut self.grid_size).range(2..=512).suffix(" px"));
                });
                ui.separator();
                ui.menu_button("Mirror painting", |ui| {
                    for m in [
                        MirrorMode::Off,
                        MirrorMode::Vertical,
                        MirrorMode::Horizontal,
                        MirrorMode::Both,
                    ] {
                        ui.radio_value(&mut self.mirror, m, m.label());
                    }
                    ui.separator();
                    let (mut ax, mut ay) = self.mirror_axis();
                    let (w, h) = (self.doc.width as f32, self.doc.height as f32);
                    ui.horizontal(|ui| {
                        ui.label("Axis X");
                        if ui
                            .add(egui::DragValue::new(&mut ax).range(0.0..=w).suffix(" px"))
                            .changed()
                        {
                            self.mirror_x = Some(ax);
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("Axis Y");
                        if ui
                            .add(egui::DragValue::new(&mut ay).range(0.0..=h).suffix(" px"))
                            .changed()
                        {
                            self.mirror_y = Some(ay);
                        }
                    });
                    if ui.button("Centre axes").clicked() {
                        self.mirror_x = None;
                        self.mirror_y = None;
                    }
                })
                .response
                .on_hover_text("Reflect brush, pencil and eraser strokes across the mirror axes");
                ui.separator();
                if ui.button("Settings…").clicked() {
                    self.show_settings = true;
                    ui.close();
                }
                ui.separator();
                ui.checkbox(&mut self.perf, "Performance overlay")
                    .on_hover_text("Show frame/composite/upload timings in the status bar");
            });
            MenuButton::new("Help").config(MenuConfig::new()).ui(ui, |ui| {
                if ui.button("Welcome").clicked() {
                    self.show_welcome = true;
                }
                if ui.button("Keyboard Shortcuts").clicked() {
                    self.show_shortcuts = true;
                }
                if ui.button("About Doodl").clicked() {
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
                        Tool::Gradient,
                        Tool::MagicWand,
                        Tool::Smudge,
                        Tool::Liquify,
                        Tool::Text,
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
                        ui.weak("drag the handles to resize, drag inside to move:");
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
                    self.crop_origin = None;
                }
            }
            if self.tool.is_shape() && self.tool != Tool::Gradient {
                ui.checkbox(&mut self.shape_fill, "Fill")
                    .on_hover_text("Paint a solid shape instead of an outline");
                ui.weak("Shift: square / circle").on_hover_text(
                    "Hold Shift while dragging a rectangle or ellipse to constrain proportions",
                );
            }
            if self.tool == Tool::Fill || self.tool == Tool::MagicWand {
                ui.separator();
                ui.label("Tolerance");
                ui.add(egui::Slider::new(&mut self.fill_tolerance, 0.0..=100.0).suffix("%"))
                    .on_hover_text(
                        "How close a colour must be to the clicked pixel to fill. 0% fills only identical pixels.",
                    );
            }
            if self.tool == Tool::MagicWand {
                ui.checkbox(&mut self.wand_contiguous, "Contiguous")
                    .on_hover_text("Select only pixels connected to the clicked pixel");
            }
            if self.tool == Tool::Gradient {
                ui.separator();
                let bar = gradient_preview_bar(ui, &self.gradient_stops);
                let bar = bar.on_hover_text("Click to edit the gradient colours");
                egui::Popup::from_toggle_button_response(&bar)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| self.gradient_editor(ui));
                ui.selectable_value(&mut self.gradient_radial, false, "Linear");
                ui.selectable_value(&mut self.gradient_radial, true, "Radial");
                ui.weak("Drag on the canvas").on_hover_text(
                    "Drag from where the first colour starts to where the second ends. \
                     Clipped to the selection.",
                );
            }
            if self.tool == Tool::Smudge {
                ui.separator();
                ui.label("Strength");
                ui.add(egui::Slider::new(&mut self.smudge_strength, 0.0..=100.0).suffix("%"))
                    .on_hover_text("How strongly each stamp drags paint along the stroke");
            }
            if self.tool == Tool::Liquify {
                ui.separator();
                ui.label("Mode");
                egui::ComboBox::from_id_salt("liquify_mode")
                    .selected_text(liquify_mode_label(self.liquify_mode))
                    .show_ui(ui, |ui| {
                        for m in [
                            LiquifyMode::Push,
                            LiquifyMode::TwirlCw,
                            LiquifyMode::TwirlCcw,
                            LiquifyMode::Bloat,
                            LiquifyMode::Pucker,
                        ] {
                            ui.selectable_value(&mut self.liquify_mode, m, liquify_mode_label(m));
                        }
                    });
                ui.label("Strength");
                ui.add(egui::Slider::new(&mut self.liquify_strength, 0.0..=100.0).suffix("%"));
            }
            if self.tool == Tool::Text {
                ui.separator();
                ui.label("Size");
                ui.add(egui::Slider::new(&mut self.text_size, 6.0..=400.0).suffix(" px"))
                    .on_hover_text(
                        "Font size in canvas pixels. Click the canvas, type, then click elsewhere or press Esc to place the text.",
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
            if icon_button(
                ui,
                egui::include_image!("../assets/icons/zoom-out.svg"),
                Color32::from_gray(200),
                "Zoom out",
            )
            .clicked()
            {
                self.zoom = (self.zoom / 1.2).clamp(0.05, 16.0);
            }
            if icon_button(
                ui,
                egui::include_image!("../assets/icons/zoom-in.svg"),
                Color32::from_gray(200),
                "Zoom in",
            )
            .clicked()
            {
                self.zoom = (self.zoom * 1.2).clamp(0.05, 16.0);
            }
            if ui.small_button("Fit").clicked() {
                self.fit_requested = true;
            }
        });
    }

    fn left_toolbar(&mut self, ui: &mut egui::Ui) {
        // Under ~96 px the panel becomes an icon rail: preset rows, sliders and
        // labels would only be clipped clutter at that width.
        let rail = ui.available_width() < 96.0;
        let btn = ui.available_width().clamp(24.0, 40.0);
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
                Tool::Gradient,
                Tool::MagicWand,
                Tool::Smudge,
                Tool::Liquify,
                Tool::Text,
                Tool::Eyedropper,
                Tool::RectSelect,
                Tool::Move,
                Tool::Crop,
                Tool::Hand,
            ] {
                if icon_tool_button(ui, t, self.tool == t, btn) {
                    self.tool = t;
                    self.shape_draft = None;
                    self.select_draft = None;
                    self.cancel_move();
                    // Crop state belongs to the Crop tool only.
                    if t != Tool::Crop {
                        self.crop_rect = None;
                        self.crop_handle = None;
                        self.crop_anchor = None;
                        self.crop_origin = None;
                    }
                }
            }
        });
        ui.separator();
        if !rail {
            // Two independent scroll areas: the brush list on top, the brush
            // controls below. The FG/BG row at the very bottom stays visible.
            let total = (ui.available_height() - 58.0).max(120.0);
            // Controls take their natural height; the list gets the rest but
            // never less than ~3 rows. Only a very short window makes the
            // controls scroll.
            let want_controls = if self.brush_controls_h > 0.0 {
                self.brush_controls_h + 4.0
            } else {
                total * 0.5
            };
            let list_h = (total - want_controls - 10.0).max(110.0).min(total - 60.0);
            let scroll_src = egui::scroll_area::ScrollSource {
                drag: egui::scroll_area::DragScroll::Never,
                ..Default::default()
            };
            egui::ScrollArea::vertical()
                .id_salt("brush_list_scroll")
                .max_height(list_h)
                .auto_shrink([false, false])
                .scroll_source(scroll_src)
                .show(ui, |ui| {
                    self.brush_section(ui);
                });
            ui.separator();
            let out = egui::ScrollArea::vertical()
                .id_salt("brush_controls_scroll")
                .max_height((total - list_h - 10.0).max(60.0))
                .auto_shrink([false, true])
                .scroll_source(scroll_src)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    self.brush_controls(ui);
                    ui.separator();
                    self.stabilizer_section(ui);
                });
            let measured = out.content_size.y;
            if (measured - self.brush_controls_h).abs() > 0.5 {
                self.brush_controls_h = measured;
                ui.ctx().request_repaint();
            }
        }
        ui.separator();
        // FG/BG swatches, always visible at the bottom-left.
        if rail {
            // Stack the swatches instead of overflowing with labels.
            ui.vertical_centered(|ui| {
                let (fg_before, bg_before) = (self.fg, self.bg);
                ui.color_edit_button_srgba_unmultiplied(&mut self.fg);
                ui.color_edit_button_srgba_unmultiplied(&mut self.bg);
                if icon_button(
                    ui,
                    egui::include_image!("../assets/icons/swap.svg"),
                    Color32::from_gray(200),
                    "Swap foreground and background (X)",
                )
                .clicked()
                {
                    std::mem::swap(&mut self.fg, &mut self.bg);
                }
                if self.fg != fg_before || self.bg != bg_before {
                    self.brush.color = self.fg;
                    self.active_preset = None;
                    self.sync_picker_from_fg();
                }
            });
            return;
        }
        let (fg_before, bg_before) = (self.fg, self.bg);
        ui.horizontal(|ui| {
            ui.label("FG");
            ui.color_edit_button_srgba_unmultiplied(&mut self.fg);
            ui.label("BG");
            ui.color_edit_button_srgba_unmultiplied(&mut self.bg);
            if icon_button(
                ui,
                egui::include_image!("../assets/icons/swap.svg"),
                Color32::from_gray(200),
                "Swap foreground and background (X)",
            )
            .clicked()
            {
                std::mem::swap(&mut self.fg, &mut self.bg);
            }
        });
        if self.fg != fg_before || self.bg != bg_before {
            self.brush.color = self.fg;
            self.active_preset = None;
            self.sync_picker_from_fg();
        }
        ui.monospace(format!(
            "#{:02X}{:02X}{:02X}",
            self.fg[0], self.fg[1], self.fg[2]
        ));
    }

    /// Pressure tuning. Only shown when Settings > "Show pressure controls"
    /// is on; the brush keeps its defaults (size on, opacity off, 0.85 response,
    /// 10% smallest size) either way.
    fn pressure_controls(&mut self, ui: &mut egui::Ui) {
        if ui
            .checkbox(&mut self.brush.pressure_size, "Pressure -> size")
            .changed()
        {
            self.active_preset = None;
        }
        if ui
            .checkbox(&mut self.brush.pressure_opacity, "Pressure -> opacity")
            .changed()
        {
            self.active_preset = None;
        }
        // Floors: what pressure 0 maps to. 0% tapers to a point and fades out;
        // raising them keeps a visible core at the lightest touch.
        ui.horizontal(|ui| {
            ui.label("Min size");
            if ui
                .add(
                    egui::Slider::new(&mut self.brush.min_size, 0.0..=1.0)
                        .custom_formatter(|n, _| format!("{:.0}%", n * 100.0)),
                )
                .on_hover_text("Size at zero pressure — 0% tapers the stroke to a point")
                .changed()
            {
                self.active_preset = None;
            }
        });
        ui.horizontal(|ui| {
            ui.label("Min opacity");
            if ui
                .add(
                    egui::Slider::new(&mut self.brush.min_opacity, 0.0..=1.0)
                        .custom_formatter(|n, _| format!("{:.0}%", n * 100.0)),
                )
                .on_hover_text("Opacity at zero pressure — 0% lets the stroke fade out")
                .changed()
            {
                self.active_preset = None;
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Response");
            if ui
                .add(
                    egui::Slider::new(&mut self.brush.pressure_sensitivity, 0.2..=3.0)
                        .fixed_decimals(2),
                )
                .on_hover_text(
                    "Above 1.00 needs a firmer press for full size (more contrast). \
                     Below 1.00 responds to a lighter touch. Applied to size and opacity.",
                )
                .changed()
            {
                self.active_preset = None;
            }
        });
        pressure_curve_preview(ui, self.brush.pressure_sensitivity);
        if !crate::platform_win::pen_hook_installed() {
            ui.weak("Pressure: pen hook not installed — mouse reads 1.0.");
        } else if crate::platform_win::pen_packet_count() == 0 {
            ui.weak("Pressure: no pen packets — check the tablet driver's Wintab service.");
        } else if !crate::platform_win::pen_has_pressure() {
            ui.weak("Pressure: pen detected but the driver reports no pressure.");
        } else {
            ui.label("Pressure: live pen data (size + opacity).");
        }
    }

    /// Brush presets and imported packs. Lives in its own scroll area, apart
    /// from the brush controls below it.
    fn brush_section(&mut self, ui: &mut egui::Ui) {
        ui.heading("Brushes");
        // Iterate by index and only clone the one preset the user clicks.
        // Deep-cloning the whole list every frame (a tip can be tens of KB)
        // was what made this panel crawl at a few frames per second.
        let builtin: Vec<usize> = (0..self.presets.len())
            .filter(|&i| !self.preset_sources.contains_key(&self.presets[i].name))
            .collect();
        let mut sources: Vec<String> = self.preset_sources.values().cloned().collect();
        sources.sort();
        sources.dedup();
        for idx in builtin {
            if self.preset_row(ui, idx) {
                return;
            }
        }
        for source in &sources {
            ui.separator();
            let collapsed = self.collapsed_packs.contains(source);
            let mut delete_pack = false;
            // Pack header: a hand-drawn chevron (the bundled fonts have no
            // ▸/▾ glyphs, so text arrows came out as tofu boxes), a truncated
            // name button, and a "…" menu.
            ui.horizontal(|ui| {
                let (chev, chev_resp) = ui.allocate_exact_size(
                    Vec2::new(14.0, 18.0),
                    egui::Sense::click(),
                );
                let c = chev.center();
                let stroke = egui::Stroke::new(1.6, Color32::from_gray(205));
                let p = ui.painter();
                if collapsed {
                    p.line_segment([c + Vec2::new(-2.5, -3.5), c + Vec2::new(2.0, 0.0)], stroke);
                    p.line_segment([c + Vec2::new(2.0, 0.0), c + Vec2::new(-2.5, 3.5)], stroke);
                } else {
                    p.line_segment([c + Vec2::new(-3.5, -2.0), c + Vec2::new(0.0, 2.0)], stroke);
                    p.line_segment([c + Vec2::new(0.0, 2.0), c + Vec2::new(3.5, -2.0)], stroke);
                }
                let mut toggle = chev_resp.clicked();
                // Right-to-left so the "…" menu stays pinned to the right edge
                // and the name fills the room left of it, with no guessed reserve.
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), 22.0),
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        ui.menu_button("…", |ui| {
                            if ui.button("Delete pack").clicked() {
                                delete_pack = true;
                            }
                        });
                        let w = ui.available_width().max(40.0);
                        if row_label(ui, w, source, false).clicked() {
                            toggle = true;
                        }
                    },
                );
                if toggle {
                    if collapsed {
                        self.collapsed_packs.remove(source);
                    } else {
                        self.collapsed_packs.insert(source.clone());
                    }
                }
            });
            if delete_pack {
                self.delete_imported_pack(source);
                return;
            }
            if !collapsed {
                let in_pack: Vec<usize> = (0..self.presets.len())
                    .filter(|&i| {
                        self.preset_sources
                            .get(&self.presets[i].name)
                            .map(String::as_str)
                            == Some(source.as_str())
                    })
                    .collect();
                for idx in in_pack {
                    if self.preset_row(ui, idx) {
                        return;
                    }
                }
            }
        }
    }

    /// Size quick-pick, stroke preview, texture/jitter/spacing and tips.
    fn brush_controls(&mut self, ui: &mut egui::Ui) {
        ui.heading("Brush");
        // Sliders track the sidebar instead of keeping egui's default 100 px
        // track, which pushed their values past the panel edge when narrow.
        ui.spacing_mut().slider_width = (ui.available_width() - 130.0).clamp(36.0, 200.0);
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
        // Live stroke preview: arched stroke with a 0→1→0 pressure ramp so the
        // taper reads at a glance.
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
            ui.image((tex.id(), Vec2::new(132.0, 32.0)))
                .on_hover_text("Stroke preview with a pressure taper");
        }
        ui.separator();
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
            ui.label("Hue jitter");
            if ui
                .add(egui::Slider::new(&mut self.brush.hue_jitter, 0.0..=1.0))
                .on_hover_text("Per-dab hue variation (color dynamics)")
                .changed()
            {
                self.active_preset = None;
            }
        });
        ui.horizontal(|ui| {
            ui.label("Sat jitter");
            if ui
                .add(egui::Slider::new(&mut self.brush.sat_jitter, 0.0..=1.0))
                .on_hover_text("Per-dab saturation variation (color dynamics)")
                .changed()
            {
                self.active_preset = None;
            }
        });
        ui.horizontal(|ui| {
            ui.label("Val jitter");
            if ui
                .add(egui::Slider::new(&mut self.brush.val_jitter, 0.0..=1.0))
                .on_hover_text("Per-dab brightness variation (color dynamics)")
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
        if self.settings.show_pressure_controls {
            self.pressure_controls(ui);
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.strong("Tip");
            if ui
                .small_button("Import PNG…")
                .on_hover_text("PNG stamps: free tip sets from the web work")
                .clicked()
            {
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
        // Active tip preview, tinted with the FG color (the tip is an
        // alpha mask the engine paints in the current color).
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
                        px.extend_from_slice(&[self.fg[0], self.fg[1], self.fg[2], a]);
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
        ui.horizontal_wrapped(|ui| {
            if ui
                .small_button("Bundle…")
                .on_hover_text("Import .dbrush bundle or .kpp preset")
                .clicked()
            {
                self.import_brush_bundle();
            }
            if ui
                .small_button("Export…")
                .on_hover_text("Save the current brush as a shareable .dbrush bundle")
                .clicked()
            {
                self.export_brush_bundle();
            }
            if ui
                .small_button("Library…")
                .on_hover_text("Preview, pick and install brushes in a large list")
                .clicked()
            {
                self.show_brush_library = true;
            }
        });
    }

    /// One preset row: mini stroke preview next to the name, size readout,
    /// and a delete button for imported brushes.
    /// One preset row in the left panel. Returns `true` when the row removed
    /// the preset, in which case the caller must stop iterating: the indices
    /// it collected before the loop have shifted.
    fn preset_row(&mut self, ui: &mut egui::Ui, idx: usize) -> bool {
        let (name, size, sel) = {
            let p = &self.presets[idx];
            (
                p.name.clone(),
                p.config.size,
                self.active_preset.as_deref() == Some(p.name.as_str()),
            )
        };
        let imported = self.preset_sources.contains_key(&name);
        let tex = self.preset_preview_tex(ui, idx);
        let mut use_it = false;
        let mut remove = false;
        ui.horizontal(|ui| {
            let img = egui::Image::new((tex.id(), Vec2::new(72.0, 22.0)))
                .sense(egui::Sense::click());
            if ui.add(img).clicked() {
                use_it = true;
            }
            // Right-to-left: the remove control is placed first so it stays
            // pinned to the row's right edge, and the name takes what is left.
            // Sizing by the leftover width keeps the button from creeping left.
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), 24.0),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    if imported
                        && icon_button(
                            ui,
                            egui::include_image!("../assets/icons/x.svg"),
                            Color32::from_gray(170),
                            "Remove from list",
                        )
                        .clicked()
                    {
                        remove = true;
                    }
                    let w = ui.available_width().max(40.0);
                    if row_label(ui, w, &format!("{name} · {size:.0}px"), sel).clicked() {
                        use_it = true;
                    }
                },
            );
        });
        if use_it {
            let p = self.presets[idx].clone();
            self.apply_preset(&p);
        }
        if remove {
            self.delete_imported_preset(&name);
            return true;
        }
        false
    }

    /// Cached mini stroke preview for a preset. Uses a FIXED light tint so
    /// previews stay stable while the user changes the foreground color.
    fn preset_preview_tex(&mut self, ui: &mut egui::Ui, idx: usize) -> TextureHandle {
        let key = self.presets[idx].name.clone();
        if let Some(tex) = self.preset_previews.get(&key) {
            return tex.clone();
        }
        if self.preset_previews.len() > 1024 {
            self.preset_previews.clear();
        }
        let p = &self.presets[idx];
        let eraser = matches!(p.tool, BrushTool::Eraser);
        let img = render_brush_preview(&p.config, [235, 235, 235, 255], eraser);
        let tex = ui
            .ctx()
            .load_texture(format!("preset-{key}"), img, TextureOptions::NEAREST);
        self.preset_previews.insert(key, tex.clone());
        tex
    }

    /// Cached large stroke preview for the brush library.
    fn library_preview_tex(&mut self, ui: &mut egui::Ui, idx: usize) -> TextureHandle {
        let key = format!("lib:{}", self.presets[idx].name);
        if let Some(tex) = self.preset_previews.get(&key) {
            return tex.clone();
        }
        if self.preset_previews.len() > 1024 {
            self.preset_previews.clear();
        }
        let p = &self.presets[idx];
        let eraser = matches!(p.tool, BrushTool::Eraser);
        let img = render_brush_preview_sized(&p.config, [235, 235, 235, 255], eraser, 240, 60);
        let tex = ui.ctx().load_texture(
            format!("lib-preview-{}", p.name),
            img,
            TextureOptions::NEAREST,
        );
        self.preset_previews.insert(key, tex.clone());
        tex
    }

    /// Make a preset the active brush (shared by the panel and the library).
    fn apply_preset(&mut self, p: &BrushPreset) {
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
        self.tip_tex = None;
        self.status = format!("Preset '{}' — {:.0}px.", p.name, p.config.size);
    }

    /// One row of the brush library: clickable stroke preview, name, a one-line
    /// summary of what shapes the stroke, and Use / Remove.
    fn library_row(&mut self, ui: &mut egui::Ui, idx: usize) -> bool {
        let (name, summary, sel) = {
            let p = &self.presets[idx];
            (
                p.name.clone(),
                brush_summary(p),
                self.active_preset.as_deref() == Some(p.name.as_str()),
            )
        };
        let imported = self.preset_sources.contains_key(&name);
        let tex = self.library_preview_tex(ui, idx);
        let mut use_it = false;
        let mut remove = false;
        ui.horizontal(|ui| {
            let img = egui::Image::new((tex.id(), Vec2::new(240.0, 60.0)))
                .sense(egui::Sense::click());
            if ui
                .add(img)
                .on_hover_text("Click the stroke to use this brush")
                .clicked()
            {
                use_it = true;
            }
            ui.vertical(|ui| {
                let name_resp = ui.add(
                    egui::Label::new(egui::RichText::new(&name).strong().size(14.0))
                        .selectable(false)
                        .sense(egui::Sense::click()),
                );
                if name_resp.clicked() {
                    use_it = true;
                }
                ui.weak(summary);
                ui.horizontal(|ui| {
                    if ui
                        .selectable_label(sel, if sel { "Active" } else { "Use" })
                        .clicked()
                    {
                        use_it = true;
                    }
                    if imported && ui.small_button("Remove").clicked() {
                        remove = true;
                    }
                });
            });
        });
        if remove {
            self.delete_imported_preset(&name);
            return true;
        }
        if use_it {
            let p = self.presets[idx].clone();
            self.apply_preset(&p);
        }
        false
    }

    /// Brush library: install packs, preview every brush, pick one.
    fn brush_library_dialog(&mut self, ctx: &egui::Context) {
        let mut open = self.show_brush_library;
        egui::Window::new("Brush library")
            .open(&mut open)
            .default_size([560.0, 460.0])
            .min_width(360.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .resizable(true)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button("Install brushes…")
                        .on_hover_text(
                            "Import .dbrush (or legacy .cfbrush), .kpp, .abr, \
                             .brush/.brushset, .sut or a PNG tip stamp",
                        )
                        .clicked()
                    {
                        self.import_brush_bundle();
                    }
                    if ui.button("Add PNG tip…").clicked() {
                        self.import_brush_tip();
                    }
                    if ui.button("Export current…").clicked() {
                        self.export_brush_bundle();
                    }
                    ui.weak(format!("{} brushes", self.presets.len()));
                });
                ui.separator();
                // Flatten built-ins and packs into one row list, then draw only
                // the rows near the viewport. A library can hold hundreds of
                // brushes; laying every row out each frame (stroke texture +
                // name + summary + buttons) is what made this dialog crawl.
                enum LibRow {
                    Header(String, usize),
                    Preset(usize),
                }
                let mut rows: Vec<LibRow> = Vec::new();
                let builtin: Vec<usize> = (0..self.presets.len())
                    .filter(|&i| !self.preset_sources.contains_key(&self.presets[i].name))
                    .collect();
                if !builtin.is_empty() {
                    rows.push(LibRow::Header("Built-in".to_owned(), builtin.len()));
                    rows.extend(builtin.into_iter().map(LibRow::Preset));
                }
                let mut sources: Vec<String> =
                    self.preset_sources.values().cloned().collect();
                sources.sort();
                sources.dedup();
                for source in &sources {
                    let in_pack: Vec<usize> = (0..self.presets.len())
                        .filter(|&i| {
                            self.preset_sources
                                .get(&self.presets[i].name)
                                .map(String::as_str)
                                == Some(source.as_str())
                        })
                        .collect();
                    rows.push(LibRow::Header(source.clone(), in_pack.len()));
                    rows.extend(in_pack.into_iter().map(LibRow::Preset));
                }

                const ROW_H: f32 = 68.0;
                const HEAD_H: f32 = 30.0;
                egui::ScrollArea::vertical()
                    .id_salt("library_scroll")
                    .auto_shrink([false, false])
                    .scroll_source(egui::scroll_area::ScrollSource {
                        drag: egui::scroll_area::DragScroll::Never,
                        ..Default::default()
                    })
                    .show_viewport(ui, |ui, viewport| {
                        let mut y = 0.0f32;
                        let mut deleted = false;
                        for row in &rows {
                            let h = match row {
                                LibRow::Header(..) => HEAD_H,
                                LibRow::Preset(_) => ROW_H,
                            };
                            let visible =
                                y + h >= viewport.min.y - 160.0 && y <= viewport.max.y + 160.0;
                            if visible && !deleted {
                                ui.allocate_ui_with_layout(
                                    Vec2::new(ui.available_width(), h),
                                    egui::Layout::top_down(egui::Align::Min),
                                    |ui| match row {
                                        LibRow::Header(name, count) => {
                                            ui.separator();
                                            ui.horizontal(|ui| {
                                                ui.label(egui::RichText::new(name).strong());
                                                ui.weak(format!("{count}"));
                                            });
                                        }
                                        LibRow::Preset(idx) => {
                                            if self.library_row(ui, *idx) {
                                                deleted = true;
                                            }
                                        }
                                    },
                                );
                            } else {
                                ui.allocate_space(Vec2::new(ui.available_width(), h));
                            }
                            y += h + ui.spacing().item_spacing.y;
                        }
                        if deleted {
                            // Indices shifted; redraw the list from scratch.
                            ui.ctx().request_repaint();
                        }
                    });
                ui.separator();
                ui.weak(
                    "Previews use a fixed light tint, so they never change with the FG colour.",
                );
            });
        self.show_brush_library = open;
    }

    fn set_fg_rgb(&mut self, r: u8, g: u8, b: u8) {
        self.fg[0] = r;
        self.fg[1] = g;
        self.fg[2] = b;
        self.brush.color = self.fg;
        self.sync_picker_from_fg();
    }

    /// Set the RGB without touching the wheel's H/S/V. The wheel uses this for
    /// its own drags: a colour that is white, black or grey cannot carry a hue,
    /// so re-deriving the state would make the marker (and the ring) jump.
    fn set_fg_rgb_keep_hsv(&mut self, r: u8, g: u8, b: u8) {
        self.fg[0] = r;
        self.fg[1] = g;
        self.fg[2] = b;
        self.brush.color = self.fg;
    }

    /// Re-derive the wheel's H/S/V from the foreground colour. Call this after
    /// any colour change that did not come from the wheel (hex, RGB fields,
    /// swatches, eyedropper, preset, FG/BG swap).
    fn sync_picker_from_fg(&mut self) {
        self.picker_hsv = rgb_to_hsv(self.fg[0], self.fg[1], self.fg[2]);
    }

    fn color_model_tabs(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            for m in [ColorMode::Square, ColorMode::Triangle] {
                ui.selectable_value(&mut self.color_mode, m, m.name());
            }
        });
    }

    /// Combined hue-ring + picker in one self-contained widget. The ring,
    /// picker and markers are all drawn inside a single reserved rect, so
    /// nothing can overlap the Value slider / HEX field below. The picker
    /// is always half the ring's outer size.
    fn color_picker_ui(&mut self, ui: &mut egui::Ui) {
        use crate::common::hsv_to_rgb;
        // Fill the panel width: the wheel is the dominant control, so it tracks
        // the sidebar instead of sitting in a fixed 220 px box. The floor keeps
        // it usable when the panel is dragged down to its minimum.
        let outer = ui.available_width().max(64.0);
        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(outer), egui::Sense::click_and_drag());
        let c = rect.center();
        let (h, s, v) = self.picker_hsv;
        // The picker is pulled in to leave a real gutter between its corners
        // and the annulus: corners land at ~0.62 of the radius, the ring
        // starts at 0.79 (see hue_ring_image).
        let pick = (outer * 0.44).max(22.0) as u32;
        let bucket = h.round() as u32;
        let square = matches!(self.color_mode, ColorMode::Square);

        // Ring texture is size-dependent: rebuild when the sidebar changes
        // width, quantized to 8 px so a live resize doesn't rebuild every frame.
        let tex_px = ((outer.max(64.0) as u32) + 7) / 8 * 8;
        if self.ring_tex.is_none() || self.ring_size != tex_px {
            self.ring_tex = Some(ui.ctx().load_texture(
                "hue-ring",
                hue_ring_image(tex_px),
                TextureOptions::NEAREST,
            ));
            self.ring_size = tex_px;
        }
        // Picker texture (per model + hue bucket + size).
        let model = if square { 0 } else { 1 };
        let rebuild = self
            .sv_tex
            .as_ref()
            .map(|(m, hh, sz, _)| *m != model || *hh != bucket || *sz != pick)
            .unwrap_or(true);
        if rebuild {
            let img = if square {
                sv_square_image(pick, h)
            } else {
                sv_triangle_image(pick, h)
            };
            self.sv_tex = Some((
                model,
                bucket,
                pick,
                ui.ctx().load_texture("color-picker", img, TextureOptions::NEAREST),
            ));
        }
        let ring_id = self.ring_tex.as_ref().unwrap().id();
        let picker_id = self.sv_tex.as_ref().unwrap().3.id();
        let uv = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::Vec2::splat(1.0));

        // Ring.
        ui.painter().image(ring_id, rect, uv, Color32::WHITE);
        // Picker centered inside the ring.
        let inner = egui::Rect::from_center_size(c, Vec2::splat(pick as f32));
        ui.painter().image(picker_id, inner, uv, Color32::WHITE);

        // Markers scale with the wheel so they stay visible on a wide sidebar.
        let marker_r = (outer * 0.013).clamp(3.5, 7.0);
        // Hue marker on the annulus midline (0.79..=1.0 -> 0.895).
        let mid = outer * 0.5 * 0.895;
        let a = h.to_radians();
        let mp = c + Vec2::new(a.cos() * mid, a.sin() * mid);
        ui.painter()
            .circle_filled(mp, marker_r, Color32::from_rgb(self.fg[0], self.fg[1], self.fg[2]));
        ui.painter()
            .circle_stroke(mp, marker_r, egui::Stroke::new(1.5, Color32::WHITE));

        // Picker marker.
        if square {
            let mkr = inner.min + Vec2::new(s * pick as f32, (1.0 - v) * pick as f32);
            ui.painter()
                .circle_stroke(mkr, marker_r, egui::Stroke::new(1.5, Color32::WHITE));
            ui.painter()
                .circle_stroke(mkr, marker_r + 1.0, egui::Stroke::new(1.0, Color32::BLACK));
        } else {
            // Same weights the triangle image uses: hue * s*v, white * (1-s)*v,
            // black * (1-v). Feeding the marker from the picker state (not the
            // RGB) keeps it under the pointer even at pure white or black.
            let (hh, ww) = (s * v, (1.0 - s) * v);
            let (tx, ty, lx, ly, rx, ry) = tri_verts(pick);
            let mxp = inner.min.x + (hh * tx + ww * lx + (1.0 - hh - ww) * rx);
            let myp = inner.min.y + (hh * ty + ww * ly + (1.0 - hh - ww) * ry);
            let mkr = egui::pos2(mxp, myp);
            ui.painter()
                .circle_stroke(mkr, marker_r, egui::Stroke::new(1.5, Color32::WHITE));
            ui.painter()
                .circle_stroke(mkr, marker_r + 1.0, egui::Stroke::new(1.0, Color32::BLACK));
        }

        // Input: ring sets hue, picker sets S/V (square) or H/S (triangle).
        // The zone is latched at the PRESS POINT and held until the button is
        // released. egui only reports drag_started() once the pointer has
        // travelled past its drag threshold, so classifying there read a
        // position that had already drifted — with the picker close to the
        // annulus, a drag that began inside the square could silently switch
        // to the hue ring mid-stroke.
        // Read raw pointer state instead of this widget's own drag: the
        // enclosing ScrollArea can take the gesture away mid-stroke (egui
        // turns drag-to-scroll on whenever a touch screen / pen display is
        // reported), and egui's drag threshold makes `drag_started()` arrive
        // after the pointer has already moved. Either one made the ring
        // intermittently do nothing. A press that starts inside the wheel
        // keeps controlling it until the button comes up.
        let (down, origin, cur) = ui.input(|i| {
            (
                i.pointer.primary_down(),
                i.pointer.press_origin(),
                i.pointer.interact_pos(),
            )
        });
        if !down {
            self.color_drag_zone = None;
        } else if self.color_drag_zone.is_none() {
            // `press_origin` is where the button actually went down, not where
            // the pointer had drifted to by the time this frame runs. A press
            // that lands on a menu or popup (a foreground layer) is not ours.
            if let Some(o) = origin {
                let ctx = ui.ctx();
                let own_layer = ctx.layer_id_at(o) == Some(ui.layer_id());
                if rect.contains(o) && own_layer && !ctx.any_popup_open() {
                    self.color_drag_zone = Some(color_zone_at(o, c, outer));
                }
            }
        }
        let zone = if down {
            self.color_drag_zone
        } else if resp.clicked() {
            // A click can complete within a single frame; classify where it
            // was released.
            resp.interact_pointer_pos().map(|p| color_zone_at(p, c, outer))
        } else {
            None
        };
        let press_pos = if down { cur } else { resp.interact_pointer_pos() };
        if let (Some(zone), Some(p)) = (zone, press_pos) {
            match zone {
                ColorZone::Ring => {
                    let dx = p.x - c.x;
                    let dy = p.y - c.y;
                    let mut hue = dy.atan2(dx).to_degrees();
                    if hue < 0.0 {
                        hue += 360.0;
                    }
                    // Keep the wheel's own hue: at s=0 or v=0 the RGB cannot
                    // carry it, so re-deriving it made the ring look dead and
                    // snapped the marker back to red.
                    self.picker_hsv.0 = hue;
                    let [nr, ng, nb] = hsv_to_rgb(hue, self.picker_hsv.1, self.picker_hsv.2);
                    self.set_fg_rgb_keep_hsv(nr, ng, nb);
                }
                ColorZone::Picker => {
                    let nx = ((p.x - inner.min.x) / pick as f32).clamp(0.0, 1.0);
                    let ny = ((p.y - inner.min.y) / pick as f32).clamp(0.0, 1.0);
                    if square {
                        self.picker_hsv = (h, nx, 1.0 - ny);
                        let [nr, ng, nb] = hsv_to_rgb(h, nx, 1.0 - ny);
                        self.set_fg_rgb_keep_hsv(nr, ng, nb);
                    } else if let Some((wh, ww2, _)) =
                        tri_bary(p.x - inner.min.x, p.y - inner.min.y, pick)
                    {
                        let hc = hsv_to_rgb(h, 1.0, 1.0);
                        let rr =
                            (wh * hc[0] as f32 + ww2 * 255.0).round().clamp(0.0, 255.0) as u8;
                        let gg =
                            (wh * hc[1] as f32 + ww2 * 255.0).round().clamp(0.0, 255.0) as u8;
                        let bb =
                            (wh * hc[2] as f32 + ww2 * 255.0).round().clamp(0.0, 255.0) as u8;
                        // The image is hue/(white)/(black) barycentric, so the
                        // equivalent S/V is exactly recoverable from the weights.
                        let sum = wh + ww2;
                        self.picker_hsv = if sum > 1e-6 {
                            (h, wh / sum, sum)
                        } else {
                            (h, 0.0, 0.0)
                        };
                        self.set_fg_rgb_keep_hsv(rr, gg, bb);
                    }
                }
            }
        }
        // Value slider right below the picker.
        ui.horizontal(|ui| {
            ui.label("Value");
            let mut vv = v;
            if ui.add(egui::Slider::new(&mut vv, 0.0..=1.0)).changed() {
                self.picker_hsv.2 = vv;
                let [nr, ng, nb] = hsv_to_rgb(self.picker_hsv.0, self.picker_hsv.1, vv);
                self.set_fg_rgb_keep_hsv(nr, ng, nb);
            }
        });
    }

    /// Stabilizer: smoothing for shaky strokes, Off/Low/Med/High + slider.
    fn stabilizer_section(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Smooth");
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

    /// Right-click menu for a layer row: the controls that would clutter the
    /// row itself (blend, opacity, order, rename, delete) live here.
    fn layer_context_menu(&mut self, ui: &mut egui::Ui, idx: usize) {
        if idx >= self.doc.layers.len() {
            return;
        }
        let id = self.doc.layers[idx].id;

        ui.label(egui::RichText::new("Blend").strong());
        let mut blend = self.doc.layers[idx].blend;
        egui::ComboBox::from_id_salt(("ctx_blend", id))
            .selected_text(blend.name())
            .width(150.0)
            .show_ui(ui, |ui| {
                for b in BlendMode::all() {
                    ui.selectable_value(&mut blend, *b, b.name());
                }
            });
        if blend != self.doc.layers[idx].blend {
            self.commit_transform();
            let _ = self.history.transact("Blend mode", &mut self.doc, |d| {
                let i = d.find_layer(id).unwrap_or(idx);
                d.layers[i].blend = blend;
                d.mark_dirty();
                Ok(())
            });
            self.mark_composite_dirty();
        }

        ui.label(egui::RichText::new("Opacity").strong());
        let mut op = self.doc.layers[idx].opacity;
        let r = ui.add(
            egui::Slider::new(&mut op, 0.0..=1.0)
                .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
        );
        // One undo entry per gesture: snapshot when the slider is first
        // touched, push when the button comes back up. Pushing per tick would
        // clone the whole document dozens of times per drag.
        if (r.drag_started() || r.clicked()) && self.pending_undo_doc.is_none() {
            self.commit_transform();
            self.pending_undo_doc = Some(("Layer opacity", self.doc.clone()));
        }
        if r.changed() {
            let i = self.doc.find_layer(id).unwrap_or(idx);
            self.doc.layers[i].opacity = op;
            self.doc.mark_dirty();
            self.mark_composite_dirty();
        }
        if r.drag_stopped() || r.clicked() {
            if let Some((label, before)) = self.pending_undo_doc.take() {
                let after = self.doc.clone();
                self.history.push_structure(label, &before, &after);
            }
        }

        ui.separator();
        if ui.button("Duplicate").clicked() {
            self.commit_transform();
            let _ = self.history.transact("Duplicate layer", &mut self.doc, |d| {
                d.duplicate_layer(idx).map(|_| ())
            });
            self.mark_composite_dirty();
        }
        if ui.button("Merge down").clicked() {
            self.commit_transform();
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
                self.commit_transform();
                let _ = self.history.transact("Raise layer", &mut self.doc, |d| {
                    d.move_layer(idx, idx + 1)
                });
                self.mark_composite_dirty();
            }
        }
        if ui.button("Lower").clicked() {
            if idx > 0 {
                self.commit_transform();
                let _ = self.history.transact("Lower layer", &mut self.doc, |d| {
                    d.move_layer(idx, idx - 1)
                });
                self.mark_composite_dirty();
            }
        }
        ui.separator();
        let is_group = self.doc.layers[idx].is_group;
        let is_adjust = self.doc.layers[idx].adjust.is_some();
        let in_group = self.doc.layers[idx].parent.is_some();
        if is_group {
            if ui.button("Ungroup").clicked() {
                self.layer_edit("Ungroup", |d| d.ungroup(idx));
            }
        } else if in_group {
            if ui.button("Remove from group").clicked() {
                self.layer_edit("Remove from group", |d| d.move_out_of_group(idx));
            }
        } else if !is_adjust {
            if ui.button("New group").clicked() {
                self.layer_edit("New group", |d| d.new_group(idx).map(|_| ()));
            }
            let above = self.doc.layers.get(idx + 1).filter(|l| l.is_group).map(|l| (l.id, l.name.clone()));
            if let Some((marker_id, name)) = above {
                if ui.button(format!("Add to group “{name}”")).clicked() {
                    self.layer_edit("Add to group", |d| d.move_into_group(idx, marker_id));
                }
            }
        }

        if is_adjust {
            if ui.button("Edit adjustment…").clicked() {
                self.open_adjust_edit(idx);
            }
        } else {
            ui.menu_button("Add adjustment layer", |ui| {
                let presets = [
                    ("Brightness / contrast", FilterKind::BrightnessContrast { brightness: 0.0, contrast: 0.0 }),
                    ("Hue / saturation", FilterKind::HueSaturation { hue: 0.0, saturation: 0.0, lightness: 0.0 }),
                    ("Levels", FilterKind::Levels { black: 0, white: 255, gamma: 1.0 }),
                    ("Invert", FilterKind::Invert),
                    ("Desaturate", FilterKind::Desaturate),
                ];
                for (label, kind) in presets {
                    if ui.button(label).clicked() {
                        self.layer_edit("Add adjustment layer", |d| {
                            d.add_adjustment_layer(kind, None).map(|_| ())
                        });
                        let at = self.doc.active;
                        if self.doc.layers.get(at).is_some_and(|l| l.adjust.is_some())
                            && kind != FilterKind::Invert
                            && kind != FilterKind::Desaturate
                        {
                            self.open_adjust_edit(at);
                        }
                        ui.close();
                    }
                }
            });
        }

        ui.menu_button("Mask", |ui| {
            let has_mask = self.doc.layers[idx].mask.is_some();
            if !has_mask {
                if ui.button("Add (reveal all)").clicked() {
                    let n = self.doc.width as usize * self.doc.height as usize;
                    self.layer_edit("Add mask", |d| d.set_mask(idx, vec![255u8; n]));
                }
                let sel = self.selection_mask();
                if ui
                    .add_enabled(sel.is_some(), egui::Button::new("Add from selection"))
                    .clicked()
                {
                    if let Some(m) = sel {
                        self.layer_edit("Add mask from selection", |d| d.set_mask(idx, m));
                    }
                }
                return;
            }
            let mut enabled = self.doc.layers[idx].mask_enabled;
            if ui.checkbox(&mut enabled, "Enabled").changed() {
                self.layer_edit("Mask enabled", |d| d.set_mask_enabled(idx, enabled));
            }
            if ui.button("Invert").clicked() {
                self.layer_edit("Invert mask", |d| d.invert_mask(idx));
            }
            if ui
                .add_enabled(!is_group && !is_adjust, egui::Button::new("Apply (bake into pixels)"))
                .clicked()
            {
                self.layer_edit("Apply mask", |d| d.apply_mask(idx));
            }
            if ui.button("Remove").clicked() {
                self.layer_edit("Remove mask", |d| d.remove_mask(idx));
            }
        });
        let can_clip = self.doc.can_clip_to_below(idx) && !is_adjust;
        let mut clip = self.doc.layers[idx].clip_to_below;
        if ui
            .add_enabled(can_clip || clip, egui::Checkbox::new(&mut clip, "Clip to layer below"))
            .on_disabled_hover_text(
                "Needs a plain layer directly beneath it (not a group, an adjustment layer, or in a different group).",
            )
            .changed()
        {
            self.layer_edit("Clip to layer below", |d| d.set_clip_to_below(idx, clip));
        }
        let mut lock = self.doc.layers[idx].alpha_lock;
        if ui
            .add_enabled(!is_group && !is_adjust, egui::Checkbox::new(&mut lock, "Lock transparent pixels"))
            .changed()
        {
            self.layer_edit("Alpha lock", |d| d.set_alpha_lock(idx, lock));
        }
        ui.separator();
        if ui.button("Rename…").clicked() {
            self.rename_target = Some(idx);
        }
        if ui.button("Delete").clicked() {
            self.commit_transform();
            match self.history.transact("Delete layer", &mut self.doc, |d| {
                d.remove_layer(idx).map(|_| ())
            }) {
                Ok(()) => {}
                Err(e) => self.status = e.to_string(),
            }
            self.mark_composite_dirty();
        }
    }

    fn right_panels(&mut self, ui: &mut egui::Ui) {
        // Split the sidebar by hand: colour controls scroll on top, layers fill
        // the bottom with the action bar pinned to the panel's very edge. A
        // nested resizable Panel kept stealing the whole height, so this is a
        // plain measured split instead.
        let avail_h = ui.available_height();
        // Colour takes what its content needs (measured last frame) so the
        // HEX/RGB/alpha rows stay reachable; layers keep a usable minimum.
        let hist_h = (avail_h * 0.18).clamp(96.0, 180.0);
        let layers_min = 170.0;
        let want_h = if self.color_content_h > 0.0 {
            self.color_content_h + 4.0
        } else {
            430.0
        };
        let top_h = want_h.min(avail_h - layers_min - hist_h - 12.0).max(80.0);

        let color_out = egui::ScrollArea::vertical()
            .id_salt("right_scroll")
            .max_height(top_h)
            // Never let a drag on the wheel/sliders scroll the panel: egui
            // enables drag-to-scroll whenever a touch screen is detected, and
            // pen displays report one — that stole hue-ring drags mid-gesture.
            .scroll_source(egui::scroll_area::ScrollSource {
                drag: egui::scroll_area::DragScroll::Never,
                ..Default::default()
            })
            .show(ui, |ui| {
                ui.heading("Color");
                ui.separator();
                self.color_model_tabs(ui);
                self.color_picker_ui(ui);
                ui.separator();
                // Sliders track the sidebar width so the value boxes stay inside it.
                ui.spacing_mut().slider_width = (ui.available_width() - 90.0).clamp(36.0, 220.0);
                let mut rgb = [self.fg[0], self.fg[1], self.fg[2]];
                for (label, v) in ["R", "G", "B"].into_iter().zip(rgb.iter_mut()) {
                    ui.horizontal(|ui| {
                        ui.add_sized([14.0, 18.0], egui::Label::new(label));
                        ui.add(egui::Slider::new(v, 0..=255));
                    });
                }
                if rgb != [self.fg[0], self.fg[1], self.fg[2]] {
                    self.fg[..3].copy_from_slice(&rgb);
                    self.brush.color = self.fg;
                    self.sync_picker_from_fg();
                }
                ui.horizontal(|ui| {
                    ui.add_sized([14.0, 18.0], egui::Label::new("A"));
                    ui.add(egui::Slider::new(&mut self.fg[3], 0..=255));
                });
                ui.horizontal(|ui| {
                    ui.label("HEX");
                    let mut hex = crate::common::rgba_to_hex(self.fg);
                    if ui.text_edit_singleline(&mut hex).changed() {
                        if let Some([r, g, b]) = crate::common::hex_to_rgb(&hex) {
                            self.fg[0] = r;
                            self.fg[1] = g;
                            self.fg[2] = b;
                            self.brush.color = self.fg;
                            self.sync_picker_from_fg();
                        }
                    }
                });
            });
        self.color_content_h = color_out.content_size.y;
        ui.separator();
        ui.add_space(2.0);
        self.history_panel(ui, hist_h);
        ui.separator();
        ui.add_space(2.0);
        self.layers_panel(ui);
    }

    /// Undo history list, Photoshop-style: the original state on top, each
    /// applied step below it, then the undone steps greyed out. Clicking a row
    /// jumps to that state by undoing or redoing the steps in between.
    fn history_panel(&mut self, ui: &mut egui::Ui, panel_h: f32) {
        let steps: Vec<(String, Option<String>)> = self
            .history
            .undo_steps()
            .into_iter()
            .chain(self.history.redo_steps())
            .map(|(l, n)| (l.to_string(), n.map(String::from)))
            .collect();
        let cur = self.history.len();
        let total = steps.len();
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("History").strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.weak(format!(
                    "{:.1} MB",
                    self.history.memory_bytes() as f32 / 1_048_576.0
                ));
                ui.weak(format!("{cur} of {total} steps · "));
            });
        });
        let bar_h = 34.0;
        let list_h = (panel_h - 26.0 - bar_h - 8.0).max(40.0);
        let mut jump: Option<usize> = None;
        let mut name_req: Option<(usize, Option<String>)> = None;
        egui::ScrollArea::vertical()
            .id_salt("history_scroll")
            .max_height(list_h)
            .auto_shrink([false, false])
            .scroll_source(egui::scroll_area::ScrollSource {
                drag: egui::scroll_area::DragScroll::Never,
                ..Default::default()
            })
            .show(ui, |ui| {
                // Bring the current position into view when it moves.
                let key = egui::Id::new("history_cur_pos");
                let moved = ui.ctx().data_mut(|d| {
                    let prev = d.get_temp::<usize>(key);
                    d.insert_temp(key, cur);
                    prev != Some(cur)
                });
                let w = ui.available_width();
                for j in 0..=total {
                    let applied = j <= cur;
                    let is_cur = j == cur;
                    let (text, name) = if j == 0 {
                        ("Original".to_string(), None)
                    } else {
                        steps[j - 1].clone()
                    };
                    let shown = match &name {
                        Some(n) => format!("{n}  ·  {text}"),
                        None => text,
                    };
                    let (rect, resp) =
                        ui.allocate_exact_size(Vec2::new(w, 22.0), egui::Sense::click());
                    if is_cur {
                        ui.painter()
                            .rect_filled(rect, 2.0, ui.visuals().selection.bg_fill);
                    } else if resp.hovered() {
                        ui.painter()
                            .rect_filled(rect, 2.0, ui.visuals().widgets.hovered.weak_bg_fill);
                    }
                    let color = if is_cur {
                        ui.visuals().selection.stroke.color
                    } else if applied {
                        ui.visuals().text_color()
                    } else {
                        ui.visuals().weak_text_color()
                    };
                    let mut rich = egui::RichText::new(shown).color(color);
                    if name.is_some() {
                        rich = rich.strong();
                    }
                    let mut text_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(rect.shrink2(Vec2::new(5.0, 1.0)))
                            .layout(egui::Layout::top_down(egui::Align::Min)),
                    );
                    text_ui.add(
                        egui::Label::new(rich)
                            .truncate()
                            .selectable(false)
                            .sense(egui::Sense::hover()),
                    );
                    if is_cur && moved {
                        resp.scroll_to_me(Some(egui::Align::Center));
                    }
                    if resp.clicked() && !is_cur {
                        jump = Some(j);
                    }
                    if j >= 1 && j <= cur {
                        let idx = j - 1;
                        if resp.secondary_clicked() {
                            self.history_name_draft = name.clone().unwrap_or_default();
                        }
                        resp.context_menu(|ui| {
                            ui.label("Checkpoint name");
                            ui.text_edit_singleline(&mut self.history_name_draft);
                            if ui.button("Save checkpoint").clicked() {
                                let t = self.history_name_draft.trim();
                                if !t.is_empty() {
                                    name_req = Some((idx, Some(t.to_string())));
                                }
                            }
                            if name.is_some() && ui.button("Remove checkpoint").clicked() {
                                name_req = Some((idx, None));
                            }
                        });
                    }
                }
            });
        if let Some((idx, name)) = name_req {
            self.history.set_step_name(idx, name);
        }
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
        if let Some(j) = jump {
            if j < cur {
                for _ in 0..(cur - j) {
                    self.undo();
                }
            } else {
                for _ in 0..(j - cur) {
                    self.redo();
                }
            }
        }
    }

    /// Layers dock: the rows fill the height and the action buttons sit at the
    /// very bottom, Photoshop-style. Lives outside the sidebar's scroll area so
    /// it stays put while the colour controls scroll above it.
    fn layers_panel(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Layers").strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.weak(format!("{}", self.doc.layers.len()));
            });
        });
        // Reserve the action bar, then let the rows take the remaining height.
        let bar_h = 34.0;
        let list_h = (ui.available_height() - bar_h - 8.0).max(48.0);
        let mut row_rects = vec![egui::Rect::NOTHING; self.doc.layers.len()];
        egui::ScrollArea::vertical()
            .id_salt("layers_scroll")
            .max_height(list_h)
            .auto_shrink([false, false])
            .scroll_source(egui::scroll_area::ScrollSource {
                drag: egui::scroll_area::DragScroll::Never,
                ..Default::default()
            })
            .show(ui, |ui| {
                if self.layer_drag.is_some() {
                    // Keep the list scrolling while a dragged layer is near an edge.
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                    ui.ctx().request_repaint();
                    if let Some(p) = ui.input(|i| i.pointer.latest_pos()) {
                        let clip = ui.clip_rect();
                        if p.y < clip.top() + 28.0 {
                            ui.scroll_with_delta(Vec2::new(0.0, 10.0));
                        } else if p.y > clip.bottom() - 28.0 {
                            ui.scroll_with_delta(Vec2::new(0.0, -10.0));
                        }
                    }
                }
                // Drop thumbnails of deleted layers (and masks that were removed).
                let live: Vec<Uuid> = self.doc.layers.iter().map(|l| l.id).collect();
                self.thumbs.retain(|id, _| live.contains(id));
                let masked: Vec<Uuid> = self
                    .doc
                    .layers
                    .iter()
                    .filter(|l| l.mask.is_some())
                    .map(|l| l.id)
                    .collect();
                self.mask_thumbs.retain(|id, _| masked.contains(id));
                let order: Vec<usize> = (0..self.doc.layers.len()).rev().collect();
                for idx in order {
                    let is_active = idx == self.doc.active;
                    // Snapshot row data first (short borrows).
                    let (id, gen, name, visible, opacity, blend) = {
                        let l = &self.doc.layers[idx];
                        (l.id, l.gen, l.name.clone(), l.visible, l.opacity, l.blend)
                    };
                    // Refresh cached thumbnail when the layer changed.
                    let (is_group, in_group, has_mask, members, is_adjust) = {
                        let l = &self.doc.layers[idx];
                        let members = if l.is_group {
                            self.doc.layers.iter().filter(|m| m.parent == Some(l.id)).count()
                        } else {
                            0
                        };
                        (l.is_group, l.parent.is_some(), l.mask.is_some(), members, l.adjust.is_some())
                    };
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
                    let mask_rebuild =
                        has_mask && self.mask_thumbs.get(&id).map(|e| e.gen != gen).unwrap_or(true);
                    if mask_rebuild {
                        if let Some(mask) = self.doc.layers[idx].mask.as_deref() {
                            let img = mask_thumbnail(mask, self.doc.width, self.doc.height);
                            let size = Vec2::new(img.width() as f32, img.height() as f32);
                            let tex = ui.ctx().load_texture(
                                format!("mask-thumb-{id}"),
                                img,
                                TextureOptions::NEAREST,
                            );
                            self.mask_thumbs.insert(id, ThumbEntry { gen, tex, size });
                        }
                    }
                    let mask_tex = if has_mask {
                        self.mask_thumbs.get(&id).map(|e| (e.tex.id(), e.size))
                    } else {
                        None
                    };
                    let (tex_id, tex_size) = {
                        let e = &self.thumbs[&id];
                        (e.tex.id(), e.size)
                    };
                    // One fixed-height row per layer, Photoshop-style. The row
                    // background is allocated FIRST so every control inside it
                    // stays on top for clicks and right-clicks: a full-row
                    // overlay allocated afterwards swallows them (that is what
                    // broke selection back when this used a dnd_drag_source).
                    let (row_rect, row_bg) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), 44.0),
                        egui::Sense::click_and_drag(),
                    );
                    let row_fill = if is_active {
                        Color32::from_rgb(0, 114, 188) // selection blue
                    } else if ui.rect_contains_pointer(row_rect) {
                        Color32::from_white_alpha(10)
                    } else {
                        Color32::TRANSPARENT
                    };
                    ui.painter().rect_filled(row_rect, 3.0, row_fill);
                    row_rects[idx] = row_rect;

                    let mut row_clicked = row_bg.clicked();
                    let mut begin_drag = row_bg.drag_started();
                    let mut menu_targets = vec![row_bg.clone()];
                    let inner_rect = row_rect.shrink2(Vec2::new(4.0, 4.0));
                    let mut row_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(inner_rect)
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    );
                    row_ui.spacing_mut().item_spacing = Vec2::new(6.0, 0.0);

                    // Members are indented under their group marker.
                    if in_group {
                        row_ui.add_space(14.0);
                    }
                    // Thumbnail over a transparency checker. A group marker
                    // has no pixels of its own, so it gets a flat tile.
                    let thumb_side = inner_rect.height();
                    let (thumb_rect, thumb) = row_ui
                        .allocate_exact_size(Vec2::splat(thumb_side), egui::Sense::click_and_drag());
                    if is_group {
                        row_ui.painter().rect_filled(thumb_rect, 1.0, Color32::from_gray(60));
                    } else {
                        paint_checker(&row_ui, thumb_rect, 5.0);
                        let fit = fit_size(Vec2::splat(thumb_side - 2.0), tex_size);
                        row_ui.painter().image(
                            tex_id,
                            egui::Rect::from_center_size(thumb_rect.center(), fit),
                            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    }
                    row_ui.painter().rect_stroke(
                        thumb_rect,
                        1.0,
                        egui::Stroke::new(1.0, Color32::from_gray(70)),
                        egui::StrokeKind::Middle,
                    );
                    let thumb = thumb.on_hover_text("Click to make active · drag to reorder");
                    begin_drag |= thumb.drag_started();
                    if thumb.clicked() {
                        row_clicked = true;
                    }
                    menu_targets.push(thumb);

                    // Mask thumbnail beside the pixel thumbnail (Photoshop-style).
                    // Clicking it toggles paint-on-mask for this layer.
                    if let Some((mtex, msize)) = mask_tex {
                        let mask_side = thumb_side * 0.75;
                        let (mrect, mresp) = row_ui
                            .allocate_exact_size(Vec2::splat(mask_side), egui::Sense::click());
                        let mask_on = is_active && self.mask_edit;
                        let can_paint = self.tool.brush_tool().is_some();
                        row_ui.painter().rect_filled(mrect, 1.0, Color32::from_gray(30));
                        let fit = fit_size(Vec2::splat(mask_side - 2.0), msize);
                        row_ui.painter().image(
                            mtex,
                            egui::Rect::from_center_size(mrect.center(), fit),
                            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                        let stroke = if mask_on {
                            egui::Stroke::new(2.0, Color32::WHITE)
                        } else {
                            egui::Stroke::new(1.0, Color32::from_gray(70))
                        };
                        row_ui
                            .painter()
                            .rect_stroke(mrect, 1.0, stroke, egui::StrokeKind::Middle);
                        let hint = if can_paint {
                            "Click to paint on the mask (white reveals, black hides)"
                        } else {
                            "Select a brush, pencil or eraser to paint on the mask."
                        };
                        let mresp = mresp.on_hover_text(hint);
                        if mresp.clicked() {
                            if can_paint {
                                self.doc.active = idx;
                                self.mask_edit = !mask_on;
                                self.status = if self.mask_edit {
                                    "Painting on mask: white reveals, black hides, eraser reveals.".into()
                                } else {
                                    "Painting on pixels.".into()
                                };
                            } else {
                                self.status = "Select a brush, pencil or eraser to paint on the mask.".into();
                            }
                        }
                        menu_targets.push(mresp);
                    }

                    // Name, and under it the kind — or the blend/opacity when
                    // they differ from the default.
                    let name_text = if is_active {
                        egui::RichText::new(name.clone())
                            .strong()
                            .color(Color32::WHITE)
                    } else {
                        egui::RichText::new(name.clone()).strong()
                    };
                    let base = if is_group {
                        format!("Group · {members} layer{}", if members == 1 { "" } else { "s" })
                    } else if is_adjust {
                        "Adjustment".to_string()
                    } else if (opacity - 1.0).abs() < 0.005 && blend == BlendMode::Normal {
                        "Image".to_string()
                    } else {
                        format!("{} · {}%", blend.name(), (opacity * 100.0).round() as u32)
                    };
                    let subtitle = if has_mask { format!("{base} · mask") } else { base };
                    let subtitle_text = egui::RichText::new(subtitle).italics().size(11.0);
                    let subtitle_text = if is_active {
                        subtitle_text.color(Color32::from_white_alpha(210))
                    } else {
                        subtitle_text.color(ui.visuals().weak_text_color())
                    };
                    row_ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let name_resp = ui.add(
                            egui::Label::new(name_text)
                                .selectable(false)
                                .sense(egui::Sense::click_and_drag()),
                        );
                        if name_resp.clicked() {
                            row_clicked = true;
                        }
                        begin_drag |= name_resp.drag_started();
                        let sub_resp = ui.add(
                            egui::Label::new(subtitle_text)
                                .selectable(false)
                                .sense(egui::Sense::click_and_drag()),
                        );
                        if sub_resp.clicked() {
                            row_clicked = true;
                        }
                        begin_drag |= sub_resp.drag_started();
                        menu_targets.push(name_resp);
                        menu_targets.push(sub_resp);
                    });

                    // Eye button at the right edge, like the mock.
                    row_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let tint = if visible {
                            Color32::from_gray(210)
                        } else {
                            Color32::from_gray(120)
                        };
                        if icon_button(
                            ui,
                            eye_icon(visible),
                            tint,
                            if visible {
                                "Layer shown — click to hide"
                            } else {
                                "Layer hidden — click to show"
                            },
                        )
                        .clicked()
                        {
                            self.commit_transform();
                            let vis = !visible;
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
                    });

                    if row_clicked {
                        self.doc.active = idx;
                        self.mask_edit = false;
                    }
                    if begin_drag {
                        self.layer_drag = Some(id);
                        self.doc.active = idx;
                    }
                    // Right-click menu (on the row background, thumbnail and
                    // name): blend, opacity and everything else lives there.
                    for target in &menu_targets {
                        target.context_menu(|ui| self.layer_context_menu(ui, idx));
                    }
                    if Some(idx) == self.rename_target {
                        let mut name = self.doc.layers[idx].name.clone();
                        ui.horizontal(|ui| {
                            ui.text_edit_singleline(&mut name);
                            if ui.small_button("OK").clicked() {
                                self.commit_transform();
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
                }
            });

        // Pointer-driven layer reorder: the insertion gap follows the pointer,
        // a line marks where the layer lands, and release commits the move.
        if let Some(drag_id) = self.layer_drag {
            let n = self.doc.layers.len();
            let pointer = ui.input(|i| i.pointer.latest_pos());
            let held = ui.input(|i| i.pointer.primary_down());
            match self.doc.find_layer(drag_id) {
                None => self.layer_drag = None,
                Some(from) => match pointer {
                    Some(p) if n > 0 => {
                        let gap = layer_drop_gap(&row_rects, p.y);
                        // Index the layer ends at after removal from `from`.
                        let to = if from < gap { gap - 1 } else { gap };
                        if held {
                            if to != from {
                                let r = row_rects[0];
                                let y = if gap == n {
                                    row_rects[n - 1].top()
                                } else if gap == 0 {
                                    row_rects[0].bottom()
                                } else {
                                    (row_rects[gap].bottom() + row_rects[gap - 1].top()) * 0.5
                                };
                                ui.painter().line_segment(
                                    [egui::pos2(r.left(), y), egui::pos2(r.right(), y)],
                                    egui::Stroke::new(2.0, Color32::from_rgb(0, 150, 220)),
                                );
                            }
                        } else {
                            self.layer_drag = None;
                            if to != from {
                                self.commit_transform();
                                match self.history.transact("Reorder layer", &mut self.doc, |d| {
                                    d.move_layer(from, to)
                                }) {
                                    Ok(()) => self.status = "Layer moved.".into(),
                                    Err(e) => self.status = e.to_string(),
                                }
                                self.mark_composite_dirty();
                            }
                        }
                    }
                    _ => {
                        if !held {
                            self.layer_drag = None;
                        }
                    }
                },
            }
        }

        // Action bar pinned to the bottom of the dock.
        ui.separator();
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), bar_h),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                    if icon_button_sized(
                        ui,
                        egui::include_image!("../assets/icons/trash-2.svg"),
                        Color32::from_gray(215),
                        30.0,
                        "Delete the active layer",
                    )
                    .clicked()
                    {
                        self.commit_transform();
                        let idx = self.doc.active;
                        match self.history.transact("Delete layer", &mut self.doc, |d| {
                            d.remove_layer(idx).map(|_| ())
                        }) {
                            Ok(()) => {}
                            Err(e) => self.status = e.to_string(),
                        }
                        self.mark_composite_dirty();
                    }
                    if icon_button_sized(
                        ui,
                        egui::include_image!("../assets/icons/copy.svg"),
                        Color32::from_gray(215),
                        30.0,
                        "Duplicate the active layer",
                    )
                    .clicked()
                    {
                        self.commit_transform();
                        let idx = self.doc.active;
                        let _ = self.history.transact("Duplicate layer", &mut self.doc, |d| {
                            d.duplicate_layer(idx).map(|_| ())
                        });
                        self.mark_composite_dirty();
                    }
                    if icon_button_sized(
                        ui,
                        egui::include_image!("../assets/icons/plus.svg"),
                        Color32::from_gray(215),
                        30.0,
                        "Add a new layer",
                    )
                    .clicked()
                    {
                        self.commit_transform();
                        let before = self.doc.clone();
                        self.doc.add_layer(None);
                        let after = self.doc.clone();
                        self.history.push_structure("Add layer", &before, &after);
                        self.mark_composite_dirty();
                    }
                    ui.weak("Right-click a layer");
            },
        );
    }

    /// Picks an image and shows it over the canvas, fitted and centred.
    fn import_reference(&mut self, ctx: &egui::Context) -> Result<(), ForgeError> {
        let Some(p) = crate::platform::pick_open_image() else {
            return Err(ForgeError::Cancelled);
        };
        let doc = crate::formats::import_image(&p)?;
        let (w, h) = (doc.width as usize, doc.height as usize);
        let rgba = doc.composite_fast();
        let img = ColorImage::from_rgba_unmultiplied([w, h], &rgba);
        let tex = ctx.load_texture("reference", img, TextureOptions::LINEAR);
        let (cw, ch) = (self.doc.width as f32, self.doc.height as f32);
        let scale = (cw / w as f32).min(ch / h as f32).min(1.0);
        let mut r = ReferenceImage {
            tex,
            pos: (0.0, 0.0),
            scale,
            opacity: 0.5,
            visible: true,
            move_mode: false,
            locked: false,
        };
        let (rw, rh) = r.size();
        r.pos = ((cw - rw) * 0.5, (ch - rh) * 0.5);
        self.reference = Some(r);
        self.ref_grab = None;
        self.show_reference = true;
        self.status = format!("Reference image: {}", p.display());
        Ok(())
    }

    /// Move-mode reference drag. Returns true while the reference owns the
    /// pointer, so tools stay idle during the drag.
    fn drive_reference_move(
        &mut self,
        img: egui::Rect,
        zoom: f32,
        can_start: bool,
        pressed: bool,
        released: bool,
        down: bool,
        pointer: Option<egui::Pos2>,
    ) -> bool {
        let Some(r) = self.reference.as_mut() else {
            self.ref_grab = None;
            return false;
        };
        if let Some((gx, gy)) = self.ref_grab {
            if released || !down {
                self.ref_grab = None;
            } else if let Some(p) = pointer {
                let (cx, cy) = to_canvas(img, zoom, p);
                r.pos = (cx - gx, cy - gy);
            }
            return true;
        }
        if !(r.move_mode && r.visible && !r.locked) {
            return false;
        }
        if pressed && can_start {
            if let Some(p) = pointer {
                let (cx, cy) = to_canvas(img, zoom, p);
                self.ref_grab = Some((cx - r.pos.0, cy - r.pos.1));
                return true;
            }
        }
        false
    }

    /// Floating controls for the reference image.
    fn reference_window(&mut self, ctx: &egui::Context) {
        if !self.show_reference {
            return;
        }
        let Some(r) = self.reference.as_mut() else {
            self.show_reference = false;
            return;
        };
        let (cw, ch) = (self.doc.width as f32, self.doc.height as f32);
        let [tw, th] = r.tex.size();
        let (tw, th) = (tw as f32, th as f32);
        let mut open = true;
        let mut remove = false;
        egui::Window::new("Reference image")
            .open(&mut open)
            .resizable(false)
            .default_pos(ctx.content_rect().right_top() + Vec2::new(-300.0, 90.0))
            .show(ctx, |ui| {
                ui.checkbox(&mut r.visible, "Show on canvas");
                ui.checkbox(&mut r.move_mode, "Move mode (drag on canvas moves it)")
                    .on_hover_text("While on, dragging the canvas moves the reference instead of painting.");
                ui.checkbox(&mut r.locked, "Lock position and size")
                    .on_hover_text("Stops canvas drags and the X/Y/scale controls from moving it.");
                ui.add(egui::Slider::new(&mut r.opacity, 0.0..=1.0).text("Opacity"));
                ui.add_enabled(
                    !r.locked,
                    egui::Slider::new(&mut r.scale, 0.05..=5.0)
                        .logarithmic(true)
                        .text("Scale"),
                );
                ui.add_enabled_ui(!r.locked, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("X");
                        ui.add(egui::DragValue::new(&mut r.pos.0).speed(1.0));
                        ui.label("Y");
                        ui.add(egui::DragValue::new(&mut r.pos.1).speed(1.0));
                    });
                });
                ui.add_enabled_ui(!r.locked, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("Fit to canvas").clicked() {
                            r.scale = (cw / tw).min(ch / th).min(5.0).max(0.05);
                        }
                        if ui.button("Center").clicked() {
                            let (rw, rh) = (tw * r.scale, th * r.scale);
                            r.pos = ((cw - rw) * 0.5, (ch - rh) * 0.5);
                        }
                    });
                });
                ui.separator();
                if ui.button("Remove reference").clicked() {
                    remove = true;
                }
            });
        if remove {
            self.reference = None;
            self.ref_grab = None;
            self.show_reference = false;
        } else if !open {
            self.show_reference = false;
        }
    }

    fn canvas_area(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let full = ui.available_rect_before_wrap();
        let mut available = full;
        if self.show_rulers {
            available.min += Vec2::splat(RULER_W);
        }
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

        let canvas_bg = match self.settings.theme {
            Theme::Dark => Color32::from_gray(24),
            Theme::Light => Color32::from_gray(236),
        };
        ui.painter()
            .rect_filled(full, 0.0, canvas_bg);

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

        if let Some(r) = self.reference.as_ref().filter(|r| r.visible) {
            let (rw, rh) = r.size();
            let rect = egui::Rect::from_min_size(
                img_rect.min + Vec2::new(r.pos.0, r.pos.1) * self.zoom,
                Vec2::new(rw, rh) * self.zoom,
            );
            ui.painter().with_clip_rect(available).image(
                r.tex.id(),
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::from_white_alpha((r.opacity * 255.0).round() as u8),
            );
        }

        let response = ui.interact(
            available,
            ui.id().with("canvas_surface"),
            egui::Sense::click_and_drag(),
        );
        let pointer_pos = ctx.input(|i| i.pointer.hover_pos());
        let over_image = pointer_pos.map(|p| img_rect.contains(p)).unwrap_or(false);
        self.paint_text_draft(ui, img_rect);
        self.paint_grid_and_rulers(
            ui,
            full,
            available,
            img_rect,
            pointer_pos.filter(|_| over_image),
        );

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
        // Hover outline turns to the pointer's recent direction, the same
        // angle a stamped stroke would take (see build_dabs).
        match (self.cursor_canvas, self.hover_last) {
            (Some(cc), Some(last)) => {
                let (dx, dy) = (cc.0 - last.0, cc.1 - last.1);
                if dx * dx + dy * dy >= 2.25 {
                    self.hover_angle = dy.atan2(dx);
                    self.hover_last = Some(cc);
                }
            }
            (Some(cc), None) => self.hover_last = Some(cc),
            (None, _) => self.hover_last = None,
        }
        let pen = crate::platform_win::pen_sample();
        let raw_pressure = pen.map(|s| s.pressure01).unwrap_or(1.0);
        // User-tunable response curve: raw stylus pressure is gamma-mapped
        // before it drives size/opacity (Brush > Pen pressure sensitivity).
        let pressure =
            crate::brush::apply_pressure_curve(raw_pressure, self.brush.pressure_sensitivity);
        // Real pen data when the Windows Pointer hook reports it; mouse and
        // unsupported tablets fall back to 1.0 (UI says so honestly). The
        // diagnostic readout keeps the raw value so a bad driver still shows.
        self.last_pressure = if over_image { Some(raw_pressure) } else { None };
        self.pen_eraser = pen.map(|s| s.eraser).unwrap_or(false);
        self.pen_tilt = pen.and_then(|s| s.tilt);
        self.pen_has_pressure = pen.is_some();
        // Menus/popups must not leak pointer input to the canvas. A popup
        // closes on the very frame it is dismissed, which is exactly when
        // any_popup_open() already reads false — hence the short cooldown.
        let popup_open = ctx.any_popup_open();
        if popup_open {
            self.popup_cooldown = Some(Instant::now());
        }
        let popup_blocked = popup_open
            || self
                .popup_cooldown
                .map(|t| t.elapsed() < Duration::from_millis(150))
                .unwrap_or(false);
        // Modal windows (welcome/settings/dialogs) are separate egui areas,
        // not popups — they must not let clicks through to the canvas.
        let dialog_open = self.show_welcome
            || self.show_settings
            || self.show_brush_library
            || self.show_new_doc
            || self.show_shortcuts
            || self.show_about
            || self.show_export
            || self.adjust_edit.is_some()
            || self.confirm_pending.is_some()
            || self.rename_target.is_some();
        // The canvas surface is only usable when the pointer is over the
        // image AND nothing else (popup, window, panel widget) covers it.
        // Topmost-layer check: menus, combo lists and tooltips are separate
        // foreground layers, so a click on them must never reach the canvas.
        let on_canvas_layer = pointer_pos
            .and_then(|p| ctx.layer_id_at(p))
            .map_or(true, |l| l == ui.layer_id());
        let canvas_usable = response.hovered()
            && over_image
            && on_canvas_layer
            && !popup_blocked
            && !dialog_open;
        // Press edge: classic pointer-pressed-over-canvas (works for every
        // tool) OR the z-order-aware down-on-canvas transition.
        let pressed_edge = ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Primary));
        let released_edge = ctx.input(|i| i.pointer.button_released(egui::PointerButton::Primary));
        let primary_down = ctx.input(|i| i.pointer.primary_down());
        let shift = ctx.input(|i| i.modifiers.shift);
        let zoom = self.zoom;
        let down_on_canvas = response.is_pointer_button_down_on();
        // While a transform or distort box is open it owns the pointer: presses that
        // land on it (handles, body, rotate knob) drive it and never start a stroke
        // or selection. A press elsewhere commits it and reaches the tool.
        let xform_was_open = self.xform_op.is_some();
        let persp_was_open = self.persp_op.is_some();
        if !xform_was_open && !persp_was_open {
            self.auto_open_transform(ctx);
        }
        let press_now = pressed_edge
            && response.hovered()
            && on_canvas_layer
            && !popup_blocked
            && !dialog_open
            && !self.panning
            && !space_down;
        let latest = ctx.input(|i| i.pointer.latest_pos());
        let press = if press_now {
            latest.map(|p| to_canvas(img_rect, zoom, p))
        } else {
            None
        };
        let cur = latest.map(|p| to_canvas(img_rect, zoom, p));
        if press.is_some() && self.tool != Tool::Text {
            self.commit_text_draft();
        }
        let persp_owns_press = persp_was_open
            && self.drive_perspective(press, cur, released_edge, primary_down, zoom);
        let xform_owns_press = persp_owns_press
            || (xform_was_open
                && self.drive_transform(press, cur, released_edge, primary_down, shift, zoom));
        // Move-mode reference takes canvas drags; while it owns the pointer
        // every tool branch below sees the canvas as blocked.
        let ref_owns = !xform_owns_press
            && self.drive_reference_move(
                img_rect,
                zoom,
                canvas_usable && !self.panning && !space_down,
                pressed_edge,
                released_edge,
                primary_down,
                pointer_pos,
            );
        let popup_blocked = popup_blocked || ref_owns;
        let mirror_owns = !xform_owns_press
            && !ref_owns
            && self.drive_mirror_drag(
                img_rect,
                zoom,
                canvas_usable && !self.panning && !space_down,
                pressed_edge,
                released_edge,
                primary_down,
                pointer_pos,
            );
        let popup_blocked = popup_blocked || mirror_owns;
        let pressed_on_canvas = canvas_usable
            && !xform_owns_press
            && !ref_owns
            && !mirror_owns
            && ((pressed_edge && over_image) || (down_on_canvas && !self.prev_canvas_down));
        self.prev_canvas_down = down_on_canvas;

        // Abort any in-flight canvas work the moment the pointer is captured
        // by UI again — otherwise a stroke keeps painting under a menu.
        if !canvas_usable {
            self.commit_pixel_stroke();
            if self.active_stroke.is_some() {
                let label = self.brush_stroke_label();
                self.end_stroke(label);
            }
            if self.move_op.is_some() {
                self.cancel_move();
            }
            if self.shape_draft.is_some() {
                self.shape_draft = None;
            }
        }

        // A stroke ends on release wherever the release lands. Gating this on
        // popups, panning or space used to let a release slip through: the
        // stroke stayed open and the next press silently replaced it, so its
        // pixels never reached undo history.
        if self.active_stroke.is_some() && (released_edge || !primary_down) {
            let label = self.brush_stroke_label();
            self.end_stroke(label);
        }

        if self.pixel_stroke.is_some() && (released_edge || !primary_down) {
            self.commit_pixel_stroke();
        }

        if !popup_blocked && !dialog_open && !self.panning && !space_down && self.tool.brush_tool().is_some() {
            if pressed_on_canvas {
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
        } else if !popup_blocked && !dialog_open && !self.panning && !space_down && self.tool.is_pixel_stroke() {
            if pressed_on_canvas {
                if let Some(cc) = self.cursor_canvas {
                    self.begin_pixel_stroke(cc, pressure);
                }
            } else if primary_down && self.pixel_stroke.is_some() {
                if let Some(cc) = self.cursor_canvas {
                    self.stamp_pixel_stroke(cc, pressure);
                }
            }
        } else if !popup_blocked && !dialog_open && !self.panning && !space_down && self.tool.is_shape() {
            if pressed_on_canvas {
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
        } else if !popup_blocked && !dialog_open && !self.panning && !space_down && self.tool == Tool::RectSelect {
            match self.select_shape {
                SelectionShape::Rect | SelectionShape::Ellipse => {
                    if pressed_on_canvas {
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
                    if pressed_on_canvas {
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
                    if pressed_on_canvas {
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
        }
        // ---- Crop: handle-based editing (no drag-to-select) ----
        if self.tool == Tool::Crop {
            // Start from the full canvas so there is always something to grab.
            if self.crop_rect.is_none() {
                self.crop_rect = Some(IRect::new(
                    0,
                    0,
                    self.doc.width,
                    self.doc.height,
                ));
            }
            if !popup_blocked && !dialog_open && !self.panning && !space_down && pressed_on_canvas {
                if let (Some(p), Some(r)) = (pointer_pos, self.crop_rect) {
                    let cc = to_canvas(img_rect, zoom, p);
                    self.crop_handle = crop_hit_test(&r, img_rect, zoom, p);
                    if self.crop_handle.is_some() {
                        self.crop_anchor = Some(cc);
                        self.crop_origin = Some(r);
                    }
                }
            } else if primary_down {
                if let (Some(handle), Some(a), Some(origin)) =
                    (self.crop_handle, self.crop_anchor, self.crop_origin)
                {
                    if let Some(p) = pointer_pos {
                        let cur = to_canvas(img_rect, zoom, p);
                        // Clamp position, never shrink or cancel the edit.
                        let next = crop_clamp_to_doc(
                            crop_adjust(origin, handle, a, cur),
                            self.doc.width,
                            self.doc.height,
                        );
                        self.crop_rect = Some(next);
                    }
                    ctx.request_repaint();
                }
            }
            if released_edge && (self.crop_handle.is_some() || self.crop_anchor.is_some()) {
                // A click without a drag keeps the rect where it is.
                self.crop_handle = None;
                self.crop_anchor = None;
                self.crop_origin = None;
                if let Some(r) = self.crop_rect {
                    if r.w == 0 || r.h == 0 {
                        self.crop_rect = Some(IRect::new(
                            0,
                            0,
                            self.doc.width,
                            self.doc.height,
                        ));
                    }
                }
            }
        }
        if !popup_blocked && !dialog_open && !self.panning && !space_down && self.tool == Tool::Move {
            if pressed_on_canvas {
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
        } else if self.tool == Tool::Text && pressed_on_canvas {
            if let Some((x, y)) = self.cursor_canvas {
                self.text_click(x, y);
            }
        } else if self.tool == Tool::Eyedropper && pressed_on_canvas {
            if let Some((x, y)) = self.cursor_canvas {
                if let Some(c) = self.doc.sample_composite(x as i32, y as i32) {
                    self.fg = c;
                    self.brush.color = self.fg;
                    self.sync_picker_from_fg();
                    self.status =
                        format!("Picked #{:02X}{:02X}{:02X} a={}", c[0], c[1], c[2], c[3]);
                    self.tool = Tool::Brush;
                }
            }
        } else if self.tool == Tool::MagicWand && pressed_on_canvas {
            if let Some((x, y)) = self.cursor_canvas {
                self.magic_wand_at(x as i32, y as i32);
            }
        } else if self.tool == Tool::Fill && pressed_on_canvas {
            if let Some((x, y)) = self.cursor_canvas {
                let before = self.doc.clone();
                let idx = self.doc.active;
                let w = self.doc.width;
                let h = self.doc.height;
                let tolerance = (self.fill_tolerance * 2.55).round().clamp(0.0, 255.0) as u8;
                let n = crate::brush::flood_fill(
                    &mut self.doc.layers[idx].pixels,
                    w,
                    h,
                    x as i32,
                    y as i32,
                    self.fg,
                    tolerance,
                    self.brush.opacity,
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
                Tool::Gradient => {
                    let (a, b) = (to_screen(d.start), to_screen(d.end));
                    let stops = crate::filters::sorted_stops(&self.gradient_stops);
                    let painter = ui.painter();
                    if self.gradient_radial {
                        painter.circle_stroke(
                            a,
                            (b - a).length(),
                            egui::Stroke::new(1.5, Color32::from_white_alpha(170)),
                        );
                    }
                    painter.line_segment([a, b], egui::Stroke::new(4.0, Color32::BLACK));
                    painter.line_segment([a, b], egui::Stroke::new(2.0, Color32::WHITE));
                    for (pos, c) in stops {
                        let p = a + (b - a) * pos;
                        painter.circle_filled(p, 7.0, Color32::BLACK);
                        painter.circle_filled(p, 5.5, Color32::WHITE);
                        painter.circle_filled(p, 4.0, Color32::from_rgb(c[0], c[1], c[2]));
                    }
                }
                _ => {}
            }
            ctx.request_repaint();
        }

        // Selection: live drafts + marching ants (outline-based so every
        // shape — rect, ellipse, lasso, polygon, smooth — marches correctly).
        let ants_phase = if ctx.global_style().animation_time == 0.0 { 0.0 } else { ctx.input(|i| (i.time * 18.0 % 14.0) as f32) };
        let to_screen_pt =
            |c: (f32, f32)| img_rect.min + Vec2::new(c.0 * self.zoom, c.1 * self.zoom);
        let ants_outline = |painter: &egui::Painter, pts: &[(f32, f32)]| {
            for ring in pts.split(|p| p.0.is_nan()) {
                if ring.len() < 2 {
                    continue;
                }
                let sp: Vec<egui::Pos2> = ring.iter().map(|&c| to_screen_pt(c)).collect();
                paint_marching_polyline(painter, &sp, true, ants_phase);
            }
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
        if let Some(op) = self.xform_op.as_mut() {
            if op.gpu && op.tex.is_none() {
                let b = op.origin.bounds;
                let img = ColorImage::from_rgba_unmultiplied(
                    [b.w as usize, b.h as usize],
                    &op.src,
                );
                op.tex = Some(ctx.load_texture("transform-src", img, TextureOptions::LINEAR));
            }
        }
        if let Some(op) = &self.xform_op {
            let (xf, half) = (op.xf, op.half);
            if let Some(tex) = &op.tex {
                let alpha = self
                    .doc
                    .layers
                    .get(op.layer_idx)
                    .map_or(1.0, |l| l.opacity.clamp(0.0, 1.0));
                let tint = Color32::from_white_alpha((alpha * 255.0).round() as u8);
                // Local corners (-1,-1)…(-1,1) map to UV (0,0)…(0,1), matching the source image.
                let local = [(-1.0, -1.0, 0.0, 0.0), (1.0, -1.0, 1.0, 0.0), (1.0, 1.0, 1.0, 1.0), (-1.0, 1.0, 0.0, 1.0)];
                let mut mesh = egui::Mesh::with_texture(tex.id());
                for (ax, ay, u, v) in local {
                    mesh.vertices.push(egui::epaint::Vertex {
                        pos: to_screen_pt(xform_point(&xf, half, ax, ay)),
                        uv: egui::pos2(u, v),
                        color: tint,
                    });
                }
                mesh.add_triangle(0, 1, 2);
                mesh.add_triangle(0, 2, 3);
                ui.painter().add(egui::Shape::mesh(mesh));
            }
            let accent = Color32::from_rgb(0, 200, 255);
            let outline = if op.origin.shape == SelectionShape::Rect || op.origin.outline.len() < 3 {
                [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)]
                    .iter()
                    .map(|&(ax, ay)| xform_point(&xf, half, ax, ay))
                    .collect()
            } else {
                xform_outline(&xf, op.start.src_centre, &op.origin.outline)
            };
            ants_outline(ui.painter(), &outline);
            let top_mid = to_screen_pt(xform_point(&xf, half, 0.0, -1.0));
            let up = (xf.rot.sin(), -xf.rot.cos());
            let knob = top_mid + Vec2::new(up.0, up.1) * XFORM_ROT_GAP_PX;
            ui.painter()
                .line_segment([top_mid, knob], egui::Stroke::new(1.5, accent));
            ui.painter().circle_filled(knob, 5.0, Color32::WHITE);
            ui.painter()
                .circle_stroke(knob, 5.0, egui::Stroke::new(1.5, accent));
            for ay in -1..=1i32 {
                for ax in -1..=1i32 {
                    if ax == 0 && ay == 0 {
                        continue;
                    }
                    let p = to_screen_pt(xform_point(&xf, half, ax as f32, ay as f32));
                    ui.painter().circle_filled(p, 4.0, Color32::WHITE);
                    ui.painter()
                        .circle_stroke(p, 4.0, egui::Stroke::new(1.5, accent));
                }
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }
        if let Some(op) = self.persp_op.as_mut() {
            if op.gpu && op.tex.is_none() {
                let b = op.origin.bounds;
                let img = ColorImage::from_rgba_unmultiplied(
                    [b.w as usize, b.h as usize],
                    &op.src,
                );
                op.tex = Some(ctx.load_texture("perspective-src", img, TextureOptions::LINEAR));
            }
        }
        if let Some(op) = &self.persp_op {
            let accent = Color32::from_rgb(0, 200, 255);
            let b = op.origin.bounds;
            let (bw, bh) = (b.w as f32, b.h as f32);
            if let (Some(tex), Some(m)) = (&op.tex, perspective::src_to_quad(b.w, b.h, &op.corners)) {
                let alpha = self
                    .doc
                    .layers
                    .get(op.layer_idx)
                    .map_or(1.0, |l| l.opacity.clamp(0.0, 1.0));
                let tint = Color32::from_white_alpha((alpha * 255.0).round() as u8);
                let n = PERSP_GRID;
                let stride = n + 1;
                let mut mesh = egui::Mesh::with_texture(tex.id());
                for j in 0..=n {
                    for i in 0..=n {
                        let (u, v) = (i as f32 / n as f32, j as f32 / n as f32);
                        let p = perspective::map_points(&m, &[(u * bw, v * bh)])[0];
                        mesh.vertices.push(egui::epaint::Vertex {
                            pos: to_screen_pt(p),
                            uv: egui::pos2(u, v),
                            color: tint,
                        });
                    }
                }
                for j in 0..n {
                    for i in 0..n {
                        let a = (j * stride + i) as u32;
                        let b_ = a + 1;
                        let c = a + stride as u32;
                        let d = c + 1;
                        mesh.add_triangle(a, b_, d);
                        mesh.add_triangle(a, d, c);
                    }
                }
                ui.painter().add(egui::Shape::mesh(mesh));
            }
            ants_outline(ui.painter(), &op.corners[..]);
            for c in &op.corners {
                let p = to_screen_pt(*c);
                ui.painter().circle_filled(p, 5.0, Color32::WHITE);
                ui.painter()
                    .circle_stroke(p, 5.0, egui::Stroke::new(1.5, accent));
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }
        if let Some(sel) = &self.selection {
            // Hide ants while a move drag is previewing (the pixels move) or a
            // transform or distort box is shown in their place.
            if self.move_op.is_none() && self.xform_op.is_none() && self.persp_op.is_none() {
                ants_outline(ui.painter(), &sel.outline);
                ctx.request_repaint_after(std::time::Duration::from_millis(120));
            }
        }
        // Crop rect overlay: handle grab points (Crop tool only).
        let crop_rect = if self.tool == Tool::Crop {
            self.crop_rect
        } else {
            None
        };
        if let Some(cr) = &crop_rect {
            let sr = egui::Rect::from_min_size(
                to_screen_pt((cr.x as f32, cr.y as f32)),
                Vec2::new(cr.w as f32 * self.zoom, cr.h as f32 * self.zoom),
            );
            let accent = Color32::from_rgb(0, 200, 255);
            // Frame.
            ui.painter().rect_stroke(
                sr,
                0.0,
                egui::Stroke::new(2.0, accent),
                egui::StrokeKind::Inside,
            );
            // Rule-of-thirds guides.
            let third_x = [sr.left() + sr.width() / 3.0, sr.left() + sr.width() * 2.0 / 3.0];
            let third_y = [sr.top() + sr.height() / 3.0, sr.top() + sr.height() * 2.0 / 3.0];
            for x in third_x {
                ui.painter().line_segment(
                    [egui::pos2(x, sr.top()), egui::pos2(x, sr.bottom())],
                    egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 60)),
                );
            }
            for y in third_y {
                ui.painter().line_segment(
                    [egui::pos2(sr.left(), y), egui::pos2(sr.right(), y)],
                    egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 60)),
                );
            }
            // 8 grab handles (4 corners + 4 edges).
            let h = (8.0 / self.zoom.max(0.05)).max(3.0);
            let handle_at = |p: egui::Pos2, corner: bool| {
                let s = if corner { h } else { h * 0.8 };
                ui.painter().rect_filled(
                    egui::Rect::from_center_size(p, Vec2::splat(s)),
                    1.5,
                    accent,
                );
                ui.painter().rect_stroke(
                    egui::Rect::from_center_size(p, Vec2::splat(s)),
                    1.5,
                    egui::Stroke::new(1.0, Color32::WHITE),
                    egui::StrokeKind::Middle,
                );
            };
            let (l, r) = (sr.left(), sr.right());
            let (t, b) = (sr.top(), sr.bottom());
            let (mx, my) = (sr.center().x, sr.center().y);
            handle_at(egui::pos2(l, t), true);
            handle_at(egui::pos2(r, t), true);
            handle_at(egui::pos2(l, b), true);
            handle_at(egui::pos2(r, b), true);
            handle_at(egui::pos2(mx, t), false);
            handle_at(egui::pos2(mx, b), false);
            handle_at(egui::pos2(l, my), false);
            handle_at(egui::pos2(r, my), false);
            ctx.request_repaint();
        }
        if let Some(p) = pointer_pos {
            if over_image && self.tool.brush_tool().is_some() && !self.panning {
                let drawn = self.brush.tip.as_ref().is_some_and(|t| {
                    // Only tips that turn with the stroke follow its direction.
                    let angle = if t.turns_with_stroke() { self.hover_angle } else { 0.0 };
                    t.valid()
                        && paint_tip_outline(
                            ui.painter(),
                            t,
                            self.brush.size * self.zoom,
                            p,
                            angle,
                        )
                });
                if !drawn {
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

    /// Compact pen readout for the status bar plus the driver diagnostics
    /// (shown on hover) that used to crowd it.
    fn pen_status_text(&self) -> (String, String) {
        let d = crate::platform_win::pen_debug();
        let mut detail = format!(
            "pointer type {} | pen mask {:#x} | raw pressure {} | axis max {} | props {}",
            d.pointer_type, d.pen_mask, d.raw_pressure, d.pointer_axis_max, d.pointer_props
        );
        if d.wintab {
            detail.push_str(&format!(
                "\nWintab raw {} | span {} | packets {}",
                d.wintab_raw, d.wintab_span, d.wintab_packets
            ));
        }
        let wt = crate::platform_win::pen_wintab_status();
        if !wt.is_empty() {
            detail.push_str(&format!("\nWintab: {wt}"));
        }
        let short = match self.last_pressure {
            Some(p) => match self.pen_tilt {
                Some((tx, ty)) if crate::pressure_available() => {
                    format!("Pen {p:.2} · tilt {tx:.0}/{ty:.0}")
                }
                _ => format!("Pen {p:.2}"),
            },
            None if !crate::platform_win::pen_hook_installed() => "Pen: unavailable".into(),
            None if crate::platform_win::pen_packet_count() == 0 => {
                if crate::platform_win::pen_other_packet_count() > 0 {
                    detail.push_str("\nMouse/touch packets arrive but no pen input: Windows Ink may be off.");
                }
                "Pen: not detected".into()
            }
            None if !crate::platform_win::pen_has_pressure() => "Pen: no pressure data".into(),
            None => "Pen: ready".into(),
        };
        (short, detail)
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
            let (pen_short, pen_detail) = self.pen_status_text();
            ui.label(pen_short).on_hover_text(pen_detail);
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
            // Lay the right-hand readouts out first, then give the status hint
            // the room that is left. Drawing the hint first let long messages
            // run underneath the undo/perf text.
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
                ui.separator();
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(self.status.clone()).truncate());
                });
            });
        });
    }

    /// App settings: theme, checkerboard, renderer backend, preferred GPU.
    /// Theme and checkerboard apply immediately; renderer/GPU changes take
    /// effect on the next launch (eframe picks the backend at startup).
    fn settings_dialog(&mut self, ctx: &egui::Context) {
        let mut open = self.show_settings;
        let mut theme_changed = false;
        let mut checker_changed = false;
        let mut reload_gpus = false;
        // Probe adapters once, lazily (PowerShell CIM costs a few hundred ms).
        if !self.gpu_list_loaded {
            self.gpu_list = detect_gpus();
            self.gpu_list_loaded = true;
        }
        egui::Window::new("Settings")
            .open(&mut open)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(400.0)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.heading("Appearance");
                    ui.checkbox(&mut self.settings.reduce_motion, "Reduce motion").on_hover_text("Disable animations. Windows animation preferences are also respected.");
                    ui.horizontal(|ui| {
                        ui.label("Theme");
                        let mut t = self.settings.theme;
                        egui::ComboBox::from_id_salt("theme")
                            .selected_text(match self.settings.theme {
                                Theme::Dark => "Dark",
                                Theme::Light => "Light",
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut t, Theme::Dark, "Dark");
                                ui.selectable_value(&mut t, Theme::Light, "Light");
                            });
                        if t != self.settings.theme {
                            self.settings.theme = t;
                            theme_changed = true;
                        }
                    });
                    if ui
                        .checkbox(&mut self.settings.checkerboard, "Transparency checkerboard")
                        .changed()
                    {
                        checker_changed = true;
                    }
                    ui.weak(match self.settings.theme {
                        Theme::Dark => "Dark theme draws dark checker tones.",
                        Theme::Light => "Light theme draws light checker tones.",
                    });

                    ui.separator();
                    ui.heading("Brushes");
                    ui.checkbox(
                        &mut self.settings.show_pressure_controls,
                        "Show pressure controls in the brush panel",
                    )
                    .on_hover_text(
                        "Pressure -> size, min size, response curve and the pen status line. \
                         Off keeps the brush panel simple; the defaults stay in effect.",
                    );

                    ui.separator();
                    ui.heading("Discord");
                    ui.checkbox(
                        &mut self.settings.discord_rpc,
                        "Show what I'm editing in Discord",
                    )
                    .on_hover_text(
                        "Rich Presence shows the open file name, the current tool and brush. \
                         Full paths are never sent. Needs the Discord desktop app running.",
                    );

                    ui.separator();
                    ui.heading("Graphics");
                    ui.horizontal(|ui| {
                        ui.label("Renderer");
                        let mut r = self.settings.renderer;
                        egui::ComboBox::from_id_salt("renderer")
                            .selected_text(match self.settings.renderer {
                                RendererChoice::Auto => "Automatic (recommended)",
                                RendererChoice::OpenGl => "OpenGL",
                                RendererChoice::Wgpu => "GPU (Vulkan / Direct3D 12)",
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut r,
                                    RendererChoice::Auto,
                                    "Automatic (recommended)",
                                );
                                ui.selectable_value(&mut r, RendererChoice::OpenGl, "OpenGL");
                                ui.selectable_value(
                                    &mut r,
                                    RendererChoice::Wgpu,
                                    "GPU (Vulkan / Direct3D 12)",
                                );
                            });
                        if r != self.settings.renderer {
                            self.settings.renderer = r;
                        }
                    });
                    ui.weak("Applies on next launch.");

                    // Preferred GPU picker over the detected adapters.
                    let auto = self.settings.preferred_gpu.is_empty();
                    let label = if auto {
                        "Automatic".to_string()
                    } else {
                        self.settings.preferred_gpu.clone()
                    };
                    egui::ComboBox::from_label("Preferred GPU")
                        .selected_text(label)
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_label(auto, "Automatic")
                                .clicked()
                            {
                                self.settings.preferred_gpu.clear();
                            }
                            for g in &self.gpu_list {
                                let sel = self.settings.preferred_gpu == g.name;
                                let vram = if g.vram > 0 {
                                    format!(" ({} MB reported)", g.vram / 1024 / 1024)
                                } else {
                                    String::new()
                                };
                                if ui
                                    .selectable_label(
                                        sel,
                                        format!("{}{}", g.name, vram),
                                    )
                                    .clicked()
                                {
                                    self.settings.preferred_gpu = g.name.clone();
                                }
                            }
                        });
                    if self.gpu_list.is_empty() {
                        ui.horizontal(|ui| {
                            ui.weak("No adapters reported.");
                            if ui.small_button("Retry").clicked() {
                                reload_gpus = true;
                            }
                        });
                    }
                    ui.weak("Which device the driver picks is decided by the OS; the choice is recorded for multi-GPU systems.");

                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("Close").clicked() {
                            self.show_settings = false;
                        }
                        if ui.button("Restart now").clicked() {
                            save_settings(&self.settings);
                            if let Ok(exe) = std::env::current_exe() {
                                let _ = std::process::Command::new(exe).spawn();
                            }
                            std::process::exit(0);
                        }
                    });
                });
            });
        self.show_settings = open;
        if theme_changed {
            self.apply_theme(ctx);
        }
        if checker_changed {
            self.mark_composite_dirty();
        }
        if reload_gpus {
            self.gpu_list = detect_gpus();
            self.gpu_list_loaded = !self.gpu_list.is_empty();
        }
        save_settings(&self.settings);
    }

    /// Publishes the Discord presence for this frame. Cheap: the worker only
    /// hears about real changes.
    fn sync_discord_presence(&mut self) {
        if !self.settings.discord_rpc {
            self.discord.set(None);
            return;
        }
        let project = self
            .current_path
            .as_ref()
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Untitled".to_string());
        let tool = self.tool.name().split(" (").next().unwrap_or("Editing");
        let brush = if self.tool == Tool::Brush {
            self.active_preset.as_deref()
        } else {
            None
        };
        self.discord.set(Some(crate::discord::Presence::new(
            &project,
            tool,
            brush,
            self.session_started_ms,
        )));
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if self.show_settings {
            self.settings_dialog(ctx);
        }
        if self.show_brush_library {
            self.brush_library_dialog(ctx);
        }
        self.reference_window(ctx);
        if self.show_welcome {
            if self.welcome_art.is_none() {
                if let Some(img) = welcome_art_image() {
                    self.welcome_art = Some(ctx.load_texture("welcome-art", img, egui::TextureOptions::LINEAR));
                }
            }
            egui::Window::new("Welcome to Doodl")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    if let Some(tex) = self.welcome_art.clone() {
                        // Crop the portrait artwork to a landscape banner around the lake.
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(340.0, 190.0), egui::Sense::hover());
                        let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.36), egui::pos2(1.0, 0.732));
                        ui.painter().image(tex.id(), rect, uv, egui::Color32::WHITE);
                    }
                    ui.set_width(340.0);
                    ui.label("A focused raster painting studio for Windows.");
                    ui.add_space(4.0);
                    egui::Grid::new("welcome_tips")
                        .num_columns(2)
                        .spacing([14.0, 3.0])
                        .show(ui, |ui| {
                            for (keys, what) in [
                                ("B  E  L/U/O", "Brush, eraser, shapes"),
                                ("M  V  C  H  I", "Select, move, crop, hand, picker"),
                                ("[  ]", "Brush size"),
                                ("Middle-drag · Wheel", "Pan · zoom"),
                                ("Ctrl+Z · Ctrl+Shift+Z", "Undo · redo"),
                                ("Ctrl+S", "Save"),
                            ] {
                                ui.label(egui::RichText::new(keys).strong());
                                ui.weak(what);
                                ui.end_row();
                            }
                        });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("Start painting").strong().color(Color32::WHITE),
                                )
                                .fill(Color32::from_rgb(0, 120, 190)),
                            )
                            .clicked()
                        {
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
                    ui.horizontal(|ui| {
                        if ui
                            .button("Brush library…")
                            .on_hover_text("Preview, pick and install brushes")
                            .clicked()
                        {
                            // Dismiss the start screen: this window would otherwise
                            // be drawn on top of the library/settings.
                            self.show_welcome = false;
                            self.show_brush_library = true;
                        }
                        if ui
                            .button("Settings…")
                            .on_hover_text("Theme, checkerboard, renderer and GPU")
                            .clicked()
                        {
                            self.show_welcome = false;
                            self.show_settings = true;
                        }
                    });
                    if !self.recent.is_empty() {
                        ui.separator();
                        ui.label(egui::RichText::new("Recent").strong());
                        let recent = self.recent.clone();
                        for r in recent.iter().take(5) {
                            let p = PathBuf::from(r);
                            let name = p
                                .file_name()
                                .map_or_else(|| r.clone(), |n| n.to_string_lossy().into_owned());
                            let resp = ui.link(name).on_hover_text(r.as_str());
                            if resp.clicked() {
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
                    ui.set_min_width(540.0);
                    ui.horizontal(|ui| {
                        for (i, group) in NEW_DOC_GROUPS.iter().enumerate() {
                            if ui.selectable_label(self.new_doc_tab == i, *group).clicked() {
                                self.new_doc_tab = i;
                            }
                        }
                    });
                    ui.separator();
                    let group = NEW_DOC_GROUPS[self.new_doc_tab.min(NEW_DOC_GROUPS.len() - 1)];
                    egui::ScrollArea::vertical()
                        .max_height(320.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                for &(tab, name, w, h) in NEW_DOC_PRESETS {
                                    if tab != group {
                                        continue;
                                    }
                                    let selected = self.new_w == w && self.new_h == h;
                                    if preset_tile(ui, name, w, h, selected) {
                                        self.new_w = w;
                                        self.new_h = h;
                                    }
                                }
                            });
                        });
                    ui.separator();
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
                        if ui.button("Create").clicked() {
                            self.do_new_document(ctx);
                        }
                        if ui.button("Cancel").clicked() {
                            self.show_new_doc = false;
                        }
                    });
                });
        }

        if self.show_export {
            let mut run = false;
            egui::Window::new("Export")
                .open(&mut self.show_export)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .resizable(false)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut self.export_format, ExportFormat::Png, "PNG (keeps transparency)");
                        ui.radio_value(&mut self.export_format, ExportFormat::Jpeg, "JPEG (flattened)");
                    });
                    ui.add(
                        egui::Slider::new(&mut self.export_scale_pct, 10..=400)
                            .suffix(" %")
                            .text("Scale"),
                    );
                    if self.export_format == ExportFormat::Jpeg {
                        ui.add(
                            egui::Slider::new(&mut self.export_jpeg_quality, 1..=100)
                                .text("JPEG quality"),
                        );
                    }
                    let scale = self.export_scale_pct as f32 / 100.0;
                    let ow = ((self.doc.width as f32 * scale).round() as u32).max(1);
                    let oh = ((self.doc.height as f32 * scale).round() as u32).max(1);
                    ui.label(format!("Output: {ow} × {oh} px"));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label("Quick scale:");
                        for pct in [50u32, 100, 200] {
                            if ui.small_button(format!("{pct}%")).clicked() {
                                self.export_scale_pct = pct;
                            }
                        }
                    });
                    ui.add_space(6.0);
                    if ui.button("Export…").clicked() {
                        run = true;
                    }
                });
            if run {
                self.run_export();
            }
        }

        if self.show_shortcuts {
            let keymap = self.settings.keymap.clone();
            let rebinding = self.rebinding;
            let mut start_capture = None;
            let mut reset_one = None;
            let mut reset_all = false;
            egui::Window::new("Keyboard shortcuts")
                .open(&mut self.show_shortcuts)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.weak("Click Change, then press the new key. Esc cancels, Del unbinds.");
                    ui.weak("Fixed: Enter, Esc, Del/Backspace. Middle-drag or Space+drag pans; mouse wheel zooms.");
                    if ui.button("Reset all to defaults").clicked() {
                        reset_all = true;
                    }
                    ui.separator();
                    egui::ScrollArea::vertical()
                        .max_height(420.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            egui::Grid::new("shortcuts")
                                .num_columns(4)
                                .spacing([12.0, 6.0])
                                .show(ui, |ui| {
                                    for action in crate::keymap::Action::ALL.iter().copied() {
                                        ui.label(action.label());
                                        let text = if rebinding == Some(action) {
                                            "Press a key…".to_string()
                                        } else {
                                            keymap
                                                .binding(action)
                                                .map_or("Unbound".to_string(), |b| b.label())
                                        };
                                        ui.monospace(text);
                                        if ui.button("Change").clicked() {
                                            start_capture = Some(action);
                                        }
                                        let reset = ui.add_enabled(
                                            !keymap.is_default(action),
                                            egui::Button::new("Reset"),
                                        );
                                        if reset.clicked() {
                                            reset_one = Some(action);
                                        }
                                        ui.end_row();
                                    }
                                });
                        });
                });
            if !self.show_shortcuts {
                self.rebinding = None;
            }
            if let Some(action) = start_capture {
                self.rebinding = Some(action);
                self.status = format!("Press a key for {}.", action.label());
            }
            if let Some(action) = reset_one {
                self.settings.keymap.reset_one(action);
                save_settings(&self.settings);
            }
            if reset_all {
                self.settings.keymap.reset_all();
                save_settings(&self.settings);
            }
        }

        if let Some(edit) = self.adjust_edit {
            match self.doc.layers.iter().position(|l| l.id == edit.id) {
                None => self.adjust_edit = None,
                Some(idx) => {
                    let live = self.doc.layers[idx].adjust.unwrap_or(edit.before);
                    let mut current = live;
                    let mut open = true;
                    // Some(true) = Done, Some(false) = Cancel.
                    let mut choice: Option<bool> = None;
                    egui::Window::new("Adjustment layer")
                        .collapsible(false)
                        .resizable(false)
                        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                        .open(&mut open)
                        .show(ctx, |ui| {
                            ui.set_min_width(260.0);
                            adjust_controls(ui, &mut current);
                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                if ui.button("Done").clicked() {
                                    choice = Some(true);
                                }
                                if ui.button("Cancel").clicked() {
                                    choice = Some(false);
                                }
                            });
                        });
                    if choice == Some(false) {
                        self.cancel_adjust_edit();
                    } else if choice == Some(true) || !open {
                        // The live preview is already in the document. Put the
                        // original back, then commit the change as one undo step.
                        let _ = self.doc.set_adjustment(idx, edit.before);
                        if current != edit.before {
                            self.layer_edit("Adjust layer", |d| d.set_adjustment(idx, current));
                        }
                        self.adjust_edit = None;
                        self.mark_composite_dirty();
                    } else if current != live {
                        if let Err(e) = self.doc.set_adjustment(idx, current) {
                            self.status = e.to_string();
                        }
                        self.mark_composite_dirty();
                    }
                }
            }
        }

        if self.show_about {
            let mut open_licences = false;
            egui::Window::new("About Doodl")
                .open(&mut self.show_about)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.heading("Doodl 0.1.0");
                    ui.label("Professional-grade raster painting for Windows 10/11.");
                    ui.label(format!(
                        "Build: {} · egui/eframe 0.36 · sRGB working space (linear-light deferred).",
                        crate::platform::app_version()
                    ));
                    ui.label("Pressure uses real tablet data when the backend reports it; otherwise 1.0. Tilt not yet exposed.");
                    ui.separator();
                    ui.label("MIT OR Apache-2.0. Third-party licences and credits are built into this app.");
                    if ui.button("View licences").clicked() {
                        open_licences = true;
                    }
                    ui.weak("Credits: brushkit by Paweł Woźniak (MIT) for ABR and .brush/.brushset decoding · Inter (OFL) and Ubuntu/Hack fonts · Wintab (Wacom; portions LCS/Telegraphics) pressure API.");
                });
            if open_licences {
                self.show_licences = true;
            }
        }

        if self.show_licences {
            egui::Window::new("Licences")
                .open(&mut self.show_licences)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_size([680.0, 520.0])
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.licences_page, 0, "Third-party");
                        ui.selectable_value(&mut self.licences_page, 1, "Doodl (MIT)");
                        ui.selectable_value(&mut self.licences_page, 2, "Doodl (Apache-2.0)");
                    });
                    ui.separator();
                    let mut text: &str = match self.licences_page {
                        0 => THIRD_PARTY_LICENSES,
                        1 => DOODL_LICENSE_MIT,
                        _ => DOODL_LICENSE_APACHE,
                    };
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut text)
                                    .font(egui::TextStyle::Monospace)
                                    .desired_width(f32::INFINITY),
                            );
                        });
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
                                self.confirm_pending = None;
                                match self.do_save() {
                                    Ok(()) => {
                                        self.exit_after_job = true;
                                    }
                                    Err(ForgeError::Cancelled) => {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn dims(r: IRect) -> (i32, i32, u32, u32) {
        (r.x, r.y, r.w, r.h)
    }

    #[test]
    fn crop_move_applies_total_offset_from_origin() {
        let origin = IRect::new(10, 10, 100, 100);
        let a = (50.0, 50.0);
        // Each frame re-applies the same pointer position to the same origin,
        // so the result must not depend on how many frames ran.
        let first = crop_adjust(origin, CropHandle::Move, a, (60.0, 47.0));
        let again = crop_adjust(origin, CropHandle::Move, a, (60.0, 47.0));
        assert_eq!(dims(first), (20, 7, 100, 100));
        assert_eq!(dims(again), dims(first));
    }

    #[test]
    fn crop_corner_drag_moves_only_that_corner() {
        let origin = IRect::new(0, 0, 200, 100);
        let r = crop_adjust(origin, CropHandle::CornerSE, (200.0, 100.0), (150.0, 80.0));
        assert_eq!(dims(r), (0, 0, 150, 80));
    }

    #[test]
    fn crop_edge_drag_cannot_invert() {
        let origin = IRect::new(0, 0, 50, 50);
        let r = crop_adjust(origin, CropHandle::East, (50.0, 25.0), (-40.0, 25.0));
        assert_eq!(r.w, 1, "dragging past the west edge stops at 1px");
        assert_eq!(r.x, 0);
    }

    #[test]
    fn crop_hit_test_ignores_presses_outside_frame() {
        let rect = IRect::new(0, 0, 100, 100);
        let img = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(100.0, 100.0));
        assert_eq!(
            crop_hit_test(&rect, img, 1.0, egui::pos2(50.0, 50.0)),
            Some(CropHandle::Move)
        );
        assert_eq!(
            crop_hit_test(&rect, img, 1.0, egui::pos2(100.0, 100.0)),
            Some(CropHandle::CornerSE)
        );
        assert_eq!(crop_hit_test(&rect, img, 1.0, egui::pos2(300.0, 300.0)), None);
    }

    fn identity_xform(centre: (f32, f32)) -> Xform {
        Xform {
            src_centre: centre,
            pos: centre,
            scale: (1.0, 1.0),
            rot: 0.0,
        }
    }

    #[test]
    fn xform_outline_scales_about_source_centre() {
        let xf = Xform {
            src_centre: (10.0, 10.0),
            pos: (10.0, 10.0),
            scale: (2.0, 2.0),
            rot: 0.0,
        };
        let out = xform_outline(&xf, (10.0, 10.0), &[(10.0, 10.0), (14.0, 10.0)]);
        assert!((out[0].0 - 10.0).abs() < 1e-3 && (out[0].1 - 10.0).abs() < 1e-3);
        assert!((out[1].0 - 18.0).abs() < 1e-3 && (out[1].1 - 10.0).abs() < 1e-3);
    }

    #[test]
    fn xform_grab_finds_corner_body_and_miss() {
        let xf = identity_xform((50.0, 50.0));
        let half = (40.0, 40.0);
        assert_eq!(
            xform_grab_at(&xf, half, (90.0, 90.0), XFORM_TOL_PX, XFORM_ROT_GAP_PX),
            Some(XformGrab::Handle(1, 1))
        );
        assert_eq!(
            xform_grab_at(&xf, half, (50.0, 50.0), XFORM_TOL_PX, XFORM_ROT_GAP_PX),
            Some(XformGrab::Body)
        );
        assert_eq!(
            xform_grab_at(&xf, half, (300.0, 300.0), XFORM_TOL_PX, XFORM_ROT_GAP_PX),
            None
        );
        // The knob sits above the top edge: 50 - 40 - 24 = -14.
        assert_eq!(
            xform_grab_at(&xf, half, (50.0, -14.0), XFORM_TOL_PX, XFORM_ROT_GAP_PX),
            Some(XformGrab::Rotate)
        );
    }

    #[test]
    fn xform_corner_scale_pins_opposite_corner() {
        let xf = identity_xform((10.0, 10.0));
        let half = (4.0, 4.0);
        let drag = xform_start_drag(&xf, half, XformGrab::Handle(1, 1), (14.0, 14.0));
        let out = xform_drag_to(&xf, drag, half, (22.0, 22.0), false);
        assert!((out.scale.0 - 2.0).abs() < 1e-4);
        assert!((out.scale.1 - 2.0).abs() < 1e-4);
        assert!((out.pos.0 - 14.0).abs() < 1e-4);
        assert!((out.pos.1 - 14.0).abs() < 1e-4);
    }

    #[test]
    fn xform_rotate_follows_pointer_angle() {
        let xf = identity_xform((0.0, 0.0));
        let half = (4.0, 4.0);
        let drag = xform_start_drag(&xf, half, XformGrab::Rotate, (0.0, -10.0));
        let out = xform_drag_to(&xf, drag, half, (10.0, 0.0), false);
        assert!((out.rot - std::f32::consts::FRAC_PI_2).abs() < 1e-4);
    }

    #[test]
    fn xform_shift_rotate_snaps_to_fifteen_degrees() {
        let xf = identity_xform((0.0, 0.0));
        let half = (4.0, 4.0);
        let drag = xform_start_drag(&xf, half, XformGrab::Rotate, (10.0, 0.0));
        let out = xform_drag_to(&xf, drag, half, (10.0 * 0.2f32.cos(), 10.0 * 0.2f32.sin()), true);
        assert!((out.rot - std::f32::consts::PI / 12.0).abs() < 1e-4);
    }
}

