mod app;
mod brush;
mod common;
mod document;
mod formats;
mod history;
mod input;
mod platform;

use app::CanvasForgeApp;

/// Honest tablet-pressure reporting: true only when a backend supplies data.
/// Currently always false — the UI reflects this and the brush engine falls
/// back to pressure 1.0.
pub fn pressure_available() -> bool {
    false
}

fn main() -> eframe::Result<()> {
    env_logger::init();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("CanvasForge — 0.1.0")
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([960.0, 600.0])
            .with_icon(std::sync::Arc::new(load_icon())),
        ..Default::default()
    };

    eframe::run_native(
        "canvasforge",
        options,
        Box::new(|cc| Ok(Box::new(CanvasForgeApp::new(cc)))),
    )
}

fn load_icon() -> egui::IconData {
    // 32x32 solid dark-blue square with a lighter brush dot; keeps packaging
    // simple (no external asset required).
    let size = 32u32;
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - 16.0;
            let dy = y as f32 - 16.0;
            let d = (dx * dx + dy * dy).sqrt();
            let (r, g, b, a) = if d < 9.0 {
                (0, 150, 220, 255)
            } else {
                (24, 24, 28, 255)
            };
            let _ = (y, x);
            rgba.extend_from_slice(&[r, g, b, a]);
        }
    }
    egui::IconData {
        rgba,
        width: size,
        height: size,
    }
}

#[cfg(test)]
mod vertical_slice_tests {
    //! Headless end-to-end: new doc -> paint stroke -> undo/redo -> layers
    //! -> save/load -> PNG export. Proves the Phase-1 workflow without a window.
    use crate::brush::{apply_dab, build_dabs, BrushConfig, BrushTool};
    use crate::common::IRect;
    use crate::document::Document;
    use crate::history::UndoStack;

    #[test]
    fn full_drawing_workflow() {
        // 1. New document.
        let mut doc = Document::new(256, 256).unwrap();
        let mut hist = UndoStack::new();

        // 2. Paint a brush stroke (two segments) on the active layer.
        let cfg = BrushConfig {
            size: 16.0,
            opacity: 1.0,
            hardness: 0.8,
            spacing: 0.15,
            color: [200, 30, 30, 255],
            ..Default::default()
        };
        let layer_idx = doc.active;
        let before_full = doc.layers[layer_idx].pixels.clone();
        let mut bounds: Option<IRect> = None;
        let mut last = (20.0f32, 20.0f32);
        for end in [(80.0, 80.0), (140.0, 60.0)] {
            for d in build_dabs(
                BrushTool::Brush,
                &cfg,
                last.0,
                last.1,
                1.0,
                end.0,
                end.1,
                1.0,
            ) {
                apply_dab(&mut doc.layers[layer_idx].pixels, 256, 256, &d);
                let r = (d.size * 0.5).ceil() as i32 + 1;
                let dr = IRect::new(
                    d.x as i32 - r,
                    d.y as i32 - r,
                    (2 * r) as u32,
                    (2 * r) as u32,
                );
                bounds = Some(match bounds {
                    Some(b) => b.union(&dr),
                    None => dr,
                });
            }
            last = end;
        }
        doc.mark_dirty();
        let rect = bounds.unwrap().clamp(256, 256).unwrap();
        let w = 256usize;
        let mut before = vec![0u8; rect.w as usize * rect.h as usize * 4];
        let mut after = vec![0u8; rect.w as usize * rect.h as usize * 4];
        for ry in 0..rect.h {
            for rx in 0..rect.w {
                let si = (((rect.y + ry as i32) as usize) * w + (rect.x + rx as i32) as usize) * 4;
                let di = (ry as usize * rect.w as usize + rx as usize) * 4;
                before[di..di + 4].copy_from_slice(&before_full[si..si + 4]);
                after[di..di + 4].copy_from_slice(&doc.layers[layer_idx].pixels[si..si + 4]);
            }
        }
        assert_ne!(before, after, "stroke must change pixels");
        hist.push_pixels(
            "Brush stroke",
            doc.layers[layer_idx].id,
            rect,
            before,
            after,
        );

        // 3. Eraser dab.
        let ecfg = BrushConfig {
            size: 24.0,
            ..Default::default()
        };
        let dabs = build_dabs(BrushTool::Eraser, &ecfg, 60.0, 60.0, 1.0, 62.0, 62.0, 1.0);
        assert!(!dabs.is_empty());
        for d in &dabs {
            apply_dab(&mut doc.layers[layer_idx].pixels, 256, 256, d);
        }

        // 4. Undo the brush stroke (eraser was not recorded; undo restores
        //    the stroke rect to pre-stroke — eraser work inside that rect is
        //    also reverted, which is correct rect-diff semantics).
        hist.undo(&mut doc).unwrap();
        let (_, px) = doc.get_rect(layer_idx, &IRect::new(20, 20, 4, 4)).unwrap();
        assert!(px.iter().all(|&v| v == 0), "undo must restore transparency");
        hist.redo(&mut doc).unwrap();

        // 5. Layer workflow.
        hist.transact("Add layer", &mut doc, |d| {
            d.add_layer(Some("Sketch".into()));
            Ok(())
        })
        .unwrap();
        assert_eq!(doc.layers.len(), 2);
        doc.fill_active_layer([0, 0, 255, 255]);
        hist.undo(&mut doc).unwrap();
        assert_eq!(doc.layers.len(), 1);
        hist.redo(&mut doc).unwrap();
        assert_eq!(doc.layers.len(), 2);

        // 6. Save / load round trip.
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path().join("work.cfp");
        crate::formats::save_native(&doc, &proj).unwrap();
        let back = crate::formats::load_native(&proj).unwrap();
        assert_eq!(back.width, 256);
        assert_eq!(back.layers.len(), 2);
        assert_eq!(back.composite(), doc.composite());

        // 7. PNG export valid with correct dimensions.
        let png = dir.path().join("work.png");
        crate::formats::export_png(&doc, &png).unwrap();
        let img = image::open(&png).unwrap();
        use image::GenericImageView;
        assert_eq!(img.dimensions(), (256, 256));
    }
}
