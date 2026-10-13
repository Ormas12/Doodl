mod app;
mod brush;
mod common;
mod document;
mod formats;
mod history;
mod input;
mod platform;
mod platform_win;
mod selection;

use app::CanvasForgeApp;

/// Honest tablet-pressure reporting: true only while the Windows Pointer
/// hook sees live pen data (otherwise mouse pressure reads 1.0).
pub fn pressure_available() -> bool {
    crate::platform_win::pen_seen_recently()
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
                apply_dab(&mut doc.layers[layer_idx].pixels, 256, 256, &d, None);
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
            apply_dab(&mut doc.layers[layer_idx].pixels, 256, 256, d, None);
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

    #[test]
    fn checker_covers_full_canvas() {
        // Transparent composite must still yield an opaque, full-size display
        // image (regression test for the clipped checkerboard).
        let comp = vec![0u8; 64 * 48 * 4];
        let disp = crate::app::composite_over_checker(&comp, 64, 48);
        assert_eq!(disp.len(), 64 * 48 * 4);
        assert!(disp.chunks_exact(4).all(|p| p[3] == 255));
        // Both checker tones appear.
        let tones: std::collections::HashSet<[u8; 3]> =
            disp.chunks_exact(4).map(|p| [p[0], p[1], p[2]]).collect();
        assert_eq!(tones.len(), 2);
        // Opaque source pixels pass through untouched.
        let mut comp2 = vec![0u8; 4 * 4 * 4];
        comp2
            .chunks_exact_mut(4)
            .for_each(|p| p.copy_from_slice(&[200, 10, 10, 255]));
        let disp2 = crate::app::composite_over_checker(&comp2, 4, 4);
        assert!(disp2.chunks_exact(4).all(|p| p[0] == 200 && p[3] == 255));
    }

    #[test]
    fn drag_normalization() {
        use crate::app::CanvasForgeApp;
        let r = CanvasForgeApp::normalize_drag((10.0, 10.0), (30.0, 20.0), false);
        assert_eq!((r.x, r.y, r.w, r.h), (10, 10, 20, 10));
        // Reversed drag normalizes.
        let r = CanvasForgeApp::normalize_drag((30.0, 20.0), (10.0, 10.0), false);
        assert_eq!((r.x, r.y, r.w, r.h), (10, 10, 20, 10));
        // Square constraint.
        let r = CanvasForgeApp::normalize_drag((0.0, 0.0), (30.0, 10.0), true);
        assert_eq!((r.w, r.h), (30, 30));
    }

    #[test]
    fn blit_clips_at_edges() {
        let mut dst = vec![0u8; 4 * 4 * 4];
        let src = vec![255u8; 4 * 4 * 4];
        crate::app::blit_copy(&mut dst, 4, 4, &src, 2, 2, 3, 3);
        // Only pixel (3,3) written.
        assert_eq!(
            &dst[(3 * 4 + 3) * 4..(3 * 4 + 3) * 4 + 4],
            &[255, 255, 255, 255]
        );
        assert_eq!(&dst[0..4], &[0, 0, 0, 0]);
    }

    #[test]
    fn selection_cut_paste_roundtrip() {
        // Document-level selection ops: cut a rect, paste it back elsewhere.
        let mut doc = Document::new(32, 32).unwrap();
        doc.fill_active_layer([0, 200, 0, 255]);
        let rect = crate::common::IRect::new(4, 4, 8, 8);
        let (_, data) = doc.get_rect(0, &rect).unwrap();
        assert!(data.chunks_exact(4).all(|p| p[1] == 200));
        // Cut.
        doc.put_rect(0, &rect, &vec![0u8; 8 * 8 * 4]).unwrap();
        let (_, cut) = doc.get_rect(0, &rect).unwrap();
        assert!(cut.iter().all(|&v| v == 0));
        // Paste at offset via blit.
        crate::app::blit_copy(&mut doc.layers[0].pixels, 32, 32, &data, 8, 8, 16, 16);
        let (_, pasted) = doc
            .get_rect(0, &crate::common::IRect::new(16, 16, 8, 8))
            .unwrap();
        assert_eq!(pasted, data);
    }
}
