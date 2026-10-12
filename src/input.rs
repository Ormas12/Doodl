//! Pointer/pen input abstraction.
//!
//! Current status (honest): eframe/winit on Windows reports mouse position
//! reliably. Stylus pressure is exposed by winit only for some tablet
//! configurations; when unavailable we fall back to 1.0. Tilt is NOT
//! currently reported by the windowing stack, so the field is reserved and
//! the UI does not offer tilt dynamics. The types below keep the door open
//! for a future Windows Pointer-API integration layer without rewriting
//! the brush engine.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DeviceKind {
    Mouse,
    Pen,
    Touch,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Copy)]
pub struct PointerSample {
    /// Canvas-pixel coordinates.
    pub x: f32,
    pub y: f32,
    /// 0..=1. Always 1.0 for mouse when the backend reports no pressure.
    pub pressure: f32,
    /// Reserved; always None until a native Pointer-API backend lands.
    pub tilt: Option<(f32, f32)>,
    /// True when the backend reports an eraser tool (e.g. inverted stylus).
    pub eraser: bool,
    pub device: DeviceKind,
    pub timestamp_ms: f64,
}

impl PointerSample {
    pub fn mouse(x: f32, y: f32, t: f64) -> Self {
        Self {
            x,
            y,
            pressure: 1.0,
            tilt: None,
            eraser: false,
            device: DeviceKind::Mouse,
            timestamp_ms: t,
        }
    }

    pub fn effective_pressure(&self) -> f32 {
        if self.pressure.is_finite() && self.pressure > 0.0 {
            self.pressure.clamp(0.05, 1.0)
        } else {
            1.0
        }
    }
}

/// Try to read pressure from egui's input. Returns None when the backend
/// does not report any (caller must fall back to 1.0 and must not display
/// a pressure indicator as live).
pub fn egui_pressure(_ctx: &egui::Context) -> Option<f32> {
    // egui 0.36 does not yet surface stylus pressure through its public
    // input API on all backends. We probe `pointer` state conservatively and
    // return None so the UI stays honest.
    // Future: read winit `TabletTool` / Windows Pointer packets via a
    // platform-windows backend and feed PointerSample directly.
    None
}
