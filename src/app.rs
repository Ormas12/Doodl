//! CanvasForge application: window, UI panels, canvas viewport, stroke loop.
//! Targets eframe/egui 0.36 (Panel + MenuBar + App::ui API).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::{Color32, ColorImage, TextureHandle, TextureOptions, Vec2};

use crate::brush::{build_dabs, default_presets, BrushConfig, BrushPreset, BrushTool};
use crate::common::{ForgeError, IRect};
use crate::document::{BlendMode, Document};
use crate::history::UndoStack;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tool {
    Brush,
    Pencil,
    Eraser,
    Eyedropper,
    Hand,
    Fill,
}

impl Tool {
    fn name(&self) -> &'static str {
        match self {
            Self::Brush => "Brush (B)",
            Self::Pencil => "Pencil (P)",
            Self::Eraser => "Eraser (E)",
            Self::Eyedropper => "Picker (I)",
            Self::Hand => "Hand (H)",
            Self::Fill => "Fill (G)",
        }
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
    composite: Vec<u8>,
    composite_dirty: bool,

    active_stroke: Option<ActiveStroke>,
    cursor_canvas: Option<(f32, f32)>,
    last_pressure: Option<f32>,
    panning: bool,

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

    last_autosave: Instant,
    autosave_interval: Duration,
    frame_count: u64,
}

impl CanvasForgeApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        crate::platform::ensure_dirs();
        let mut visuals = egui::Visuals::dark();
        visuals.selection.bg_fill = Color32::from_rgb(0, 150, 220);
        cc.egui_ctx.set_visuals(visuals);

        let doc = Document::new(1920, 1080).expect("default dims valid");
        let composite = doc.composite();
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
            composite,
            composite_dirty: true,
            active_stroke: None,
            cursor_canvas: None,
            last_pressure: None,
            panning: false,
            current_path: None,
            recent: load_recent(),
            status: "Ready. Draw with left mouse. Middle-drag to pan, Ctrl+wheel to zoom.".into(),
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
        ((p.x - img.min.x) / self.zoom, (p.y - img.min.y) / self.zoom)
    }

    fn mark_composite_dirty(&mut self) {
        self.composite_dirty = true;
    }

    fn refresh_composite(&mut self, ctx: &egui::Context) {
        if !self.composite_dirty {
            return;
        }
        self.composite = self.doc.composite();
        let img = ColorImage::from_rgba_unmultiplied(
            [self.doc.width as usize, self.doc.height as usize],
            &self.composite,
        );
        match &mut self.texture {
            Some(t) => t.set(img, TextureOptions::NEAREST),
            None => {
                self.texture = Some(ctx.load_texture("canvas", img, TextureOptions::NEAREST));
            }
        }
        self.composite_dirty = false;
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
        self.brush.color = if tool.is_eraser() {
            [0, 0, 0, 255]
        } else {
            self.fg
        };
        let cfg = self.brush.sanitized();
        let sm = crate::brush::smooth_point(st.smoothed, canvas, cfg.stabilizer);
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
        let layer = &mut self.doc.layers[st.layer_idx];
        for d in &dabs {
            crate::brush::apply_dab(&mut layer.pixels, w, h, d);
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
        }
        st.last_canvas = sm;
        st.last_pressure = pressure;
        self.doc.mark_dirty();
        self.mark_composite_dirty();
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
        self.composite_dirty = true;
        self.current_path = None;
        self.zoom = 0.5;
        self.pan = Vec2::ZERO;
        self.fit_requested = true;
        self.show_new_doc = false;
        self.status = format!("New document {w}x{h}");
        self.refresh_composite(ctx);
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
        self.composite_dirty = true;
        self.current_path = if ext == "cfp" {
            Some(p.to_path_buf())
        } else {
            None
        };
        self.pan = Vec2::ZERO;
        self.fit_requested = true;
        self.push_recent(p.to_string_lossy().to_string());
        self.status = format!("Opened {}", p.display());
        self.refresh_composite(ctx);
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
                self.composite_dirty = true;
                self.status = format!("Undo: {label}");
            }
            Err(e) => self.status = e.to_string(),
        }
    }

    fn redo(&mut self) {
        match self.history.redo(&mut self.doc) {
            Ok(label) => {
                self.texture = None;
                self.composite_dirty = true;
                self.status = format!("Redo: {label}");
            }
            Err(e) => self.status = e.to_string(),
        }
    }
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

// ---------------------------------------------------------------------------
// eframe::App (0.36 API: ui instead of update)
// ---------------------------------------------------------------------------

impl eframe::App for CanvasForgeApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.frame_count += 1;

        // Intercept window close when dirty.
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        if close_requested && self.doc.dirty && self.confirm_pending.is_none() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm_pending = Some("confirm_exit".into());
        }

        self.handle_shortcuts(&ctx);
        self.autosave_tick();
        self.refresh_composite(&ctx);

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
            .resizable(false)
            .default_size(52.0)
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

        if self.active_stroke.is_some() {
            ctx.request_repaint();
        }
    }
}

// ---------------------------------------------------------------------------
// UI pieces
// ---------------------------------------------------------------------------

impl CanvasForgeApp {
    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let typing = ctx.egui_wants_keyboard_input();
        ctx.input_mut(|i| {
            if typing {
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
            if i.key_pressed(egui::Key::X) {
                std::mem::swap(&mut self.fg, &mut self.bg);
                if self.tool.brush_tool().is_some() {
                    self.brush.color = self.fg;
                }
            }
        });
        let (ctrl, key_z, key_y, key_s, key_o, key_n, key_plus, key_minus, key_0) =
            ctx.input(|i| {
                (
                    i.modifiers.ctrl,
                    i.key_pressed(egui::Key::Z),
                    i.key_pressed(egui::Key::Y),
                    i.key_pressed(egui::Key::S),
                    i.key_pressed(egui::Key::O),
                    i.key_pressed(egui::Key::N),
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
        }
        if rb && !typing_now {
            self.brush.size = (self.brush.size + 4.0).clamp(0.5, 500.0);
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
                            self.composite_dirty = true;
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
                        Tool::Fill,
                        Tool::Eyedropper,
                        Tool::Hand,
                    ] {
                        ui.selectable_value(&mut self.tool, t, t.name());
                    }
                });
            ui.separator();
            ui.label("Size");
            ui.add(egui::Slider::new(&mut self.brush.size, 0.5..=200.0).logarithmic(true));
            ui.label("Opacity");
            ui.add(egui::Slider::new(&mut self.brush.opacity, 0.0..=1.0));
            ui.label("Hard");
            ui.add(egui::Slider::new(&mut self.brush.hardness, 0.0..=1.0));
            ui.label("Stab");
            ui.add(egui::Slider::new(&mut self.brush.stabilizer, 0.0..=0.9));
            ui.separator();
            ui.label("FG");
            if ui
                .color_edit_button_srgba_unmultiplied(&mut self.fg)
                .changed()
                && self.tool.brush_tool().is_some()
                && !self.tool.brush_tool().unwrap().is_eraser()
            {
                self.brush.color = self.fg;
            }
            ui.label("BG");
            ui.color_edit_button_srgba_unmultiplied(&mut self.bg);
            if ui.small_button("Swap (X)").clicked() {
                std::mem::swap(&mut self.fg, &mut self.bg);
                self.brush.color = self.fg;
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
        ui.vertical_centered(|ui| {
            for (t, glyph) in [
                (Tool::Brush, "B"),
                (Tool::Pencil, "P"),
                (Tool::Eraser, "E"),
                (Tool::Fill, "G"),
                (Tool::Eyedropper, "I"),
                (Tool::Hand, "H"),
            ] {
                let sel = self.tool == t;
                if ui.selectable_label(sel, glyph).clicked() {
                    self.tool = t;
                }
            }
        });
        ui.separator();
        ui.vertical_centered(|ui| {
            ui.monospace(format!(
                "#{:02X}{:02X}{:02X}",
                self.fg[0], self.fg[1], self.fg[2]
            ));
        });
    }

    fn right_panels(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new("Color")
            .default_open(true)
            .show(ui, |ui| {
                if ui
                    .color_edit_button_srgba_unmultiplied(&mut self.fg)
                    .changed()
                {
                    self.brush.color = self.fg;
                }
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

        egui::CollapsingHeader::new("Brush presets")
            .default_open(true)
            .show(ui, |ui| {
                let presets = self.presets.clone();
                for p in &presets {
                    if ui
                        .selectable_label(false, format!("{} · {:.0}px", p.name, p.config.size))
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
                    }
                }
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("Spacing");
                    ui.add(egui::Slider::new(&mut self.brush.spacing, 0.05..=1.0));
                });
                ui.checkbox(&mut self.brush.pressure_size, "Pressure → size");
                ui.checkbox(&mut self.brush.pressure_opacity, "Pressure → opacity");
                if !crate::pressure_available() {
                    ui.weak("Pressure: no tablet data (mouse = 1.0).");
                }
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
                    if ui.small_button("Dup").clicked() {
                        let idx = self.doc.active;
                        let _ = self
                            .history
                            .transact("Duplicate layer", &mut self.doc, |d| {
                                d.duplicate_layer(idx).map(|_| ())
                            });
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
                });
                ui.horizontal(|ui| {
                    if ui.small_button("Up").clicked() {
                        let idx = self.doc.active;
                        if idx + 1 < self.doc.layers.len() {
                            let _ = self.history.transact("Raise layer", &mut self.doc, |d| {
                                d.move_layer(idx, idx + 1)
                            });
                            self.mark_composite_dirty();
                        }
                    }
                    if ui.small_button("Down").clicked() {
                        let idx = self.doc.active;
                        if idx > 0 {
                            let _ = self.history.transact("Lower layer", &mut self.doc, |d| {
                                d.move_layer(idx, idx - 1)
                            });
                            self.mark_composite_dirty();
                        }
                    }
                    if ui.small_button("Merge").clicked() {
                        let idx = self.doc.active;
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
                });
                ui.separator();
                let order: Vec<usize> = (0..self.doc.layers.len()).rev().collect();
                for idx in order {
                    let is_active = idx == self.doc.active;
                    ui.horizontal(|ui| {
                        let mut vis = self.doc.layers[idx].visible;
                        if ui.checkbox(&mut vis, "").changed() {
                            let id = self.doc.layers[idx].id;
                            let _ =
                                self.history
                                    .transact("Toggle visibility", &mut self.doc, |d| {
                                        let i = d.find_layer(id).unwrap();
                                        d.layers[i].visible = vis;
                                        d.mark_dirty();
                                        Ok(())
                                    });
                            self.mark_composite_dirty();
                        }
                        let name = self.doc.layers[idx].name.clone();
                        if ui.selectable_label(is_active, name).clicked() {
                            self.doc.active = idx;
                        }
                        if ui.small_button("Rename").clicked() {
                            self.rename_target = Some(idx);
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

        let checker = 12.0 * self.zoom.clamp(0.3, 2.0);
        let painter = ui.painter().clone();
        let clip = img_rect.intersect(available);
        if !clip.is_negative() && clip.width() > 0.0 && clip.height() > 0.0 {
            painter.rect_filled(clip, 0.0, Color32::from_gray(40));
            let x0 = (clip.min.x / checker).floor() as i32;
            let y0 = (clip.min.y / checker).floor() as i32;
            let x1 = (clip.max.x / checker).ceil() as i32;
            let y1 = (clip.max.y / checker).ceil() as i32;
            let mut drawn = 0;
            for cy in y0..=y1 {
                for cx in x0..=x1 {
                    if drawn > 4000 {
                        break;
                    }
                    if (cx + cy) % 2 == 0 {
                        continue;
                    }
                    let r = egui::Rect::from_min_size(
                        egui::pos2(cx as f32 * checker, cy as f32 * checker),
                        Vec2::splat(checker),
                    );
                    if clip.intersects(r) {
                        let ir = clip.intersect(r);
                        if !ir.is_negative() && ir.width() > 0.0 && ir.height() > 0.0 {
                            painter.rect_filled(ir, 0.0, Color32::from_gray(52));
                            drawn += 1;
                        }
                    }
                }
            }
        }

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

        let (scroll, ctrl) = ctx.input(|i| (i.smooth_scroll_delta, i.modifiers.ctrl));
        if ctrl && scroll.y != 0.0 && response.hovered() {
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
        let pressure = crate::input::egui_pressure(ctx).unwrap_or(1.0);
        self.last_pressure = if over_image { Some(pressure) } else { None };

        let pressed_edge = ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Primary));
        let released_edge = ctx.input(|i| i.pointer.button_released(egui::PointerButton::Primary));

        if !self.panning && !space_down && self.tool.brush_tool().is_some() {
            if pressed_edge && over_image {
                if let Some(cc) = self.cursor_canvas {
                    self.begin_stroke(cc, pressure);
                }
            } else if ctx.input(|i| i.pointer.primary_down()) && self.active_stroke.is_some() {
                if let Some(cc) = self.cursor_canvas {
                    self.extend_stroke(cc, pressure);
                } else if let Some(p) = pointer_pos {
                    let cc = self.screen_to_canvas(img_rect, p);
                    self.extend_stroke(cc, pressure);
                }
            }
            if released_edge && self.active_stroke.is_some() {
                let label = match self.tool {
                    Tool::Eraser => "Erase",
                    Tool::Pencil => "Pencil stroke",
                    _ => "Brush stroke",
                };
                self.end_stroke(label);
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
                    self.doc.mark_dirty();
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
                    ui.label(format!("pressure {p:.2}"));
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
            ui.label(self.status.clone());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(format!("{} undo", self.history.len()));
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
                    ui.label("• Left-drag to paint · Middle-drag to pan · Ctrl+wheel to zoom");
                    ui.label("• B brush · E eraser · I picker · H hand · [ ] brush size");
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
                            ("G / I / H", "Fill / Picker / Hand"),
                            ("[  ]", "Brush size down / up"),
                            ("X", "Swap foreground / background"),
                            ("Ctrl+Z / Ctrl+Shift+Z", "Undo / redo"),
                            ("Ctrl+N / Ctrl+O", "New / open"),
                            ("Ctrl+S / Ctrl+Shift+S", "Save / save as"),
                            ("Ctrl++ / Ctrl+- / Ctrl+0", "Zoom in / out / 100%"),
                            ("Middle-drag / Space+drag", "Pan canvas"),
                            ("Ctrl+wheel", "Zoom toward cursor"),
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
