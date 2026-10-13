//! Windows pen backend: real pressure / tilt / eraser via the Pointer API.
//!
//! winit (and therefore eframe/egui) does not forward pen packets, so the UI
//! stack can only ever report pressure 1.0. This module subclasses the main
//! HWND with a classic `SetWindowLongPtrW(GWLP_WNDPROC)` hook — every message
//! except pen-pointer packets passes straight through to winit untouched —
//! and reads `GetPointerPenInfo` (pressure 0..1024, tilt, eraser flag) into a
//! global latest-sample slot that the UI thread polls once per frame.
//!
//! `unsafe` is confined to the documented Win32 calls in this file. If the
//! hook cannot be installed, everything degrades to pressure 1.0 and the UI
//! says so honestly via [`pen_seen_recently`].

use std::time::{Duration, Instant};

/// Fresh pen sample for the current frame.
#[derive(Debug, Clone, Copy)]
pub struct PenSample {
    /// 0..=1.
    pub pressure01: f32,
    /// Tilt degrees (x, y) when the driver reports it.
    pub tilt: Option<(f32, f32)>,
    /// True while the inverted (eraser) end is in contact.
    pub eraser: bool,
}

/// Latest sample when it is fresh (< 500 ms old), else None.
pub fn pen_sample() -> Option<PenSample> {
    imp::latest()
}

/// True when any pen packet arrived in the last 2 s. Drives the honest
/// "pressure: live/n-a" UI indicator.
pub fn pen_seen_recently() -> bool {
    imp::seen_recently()
}

/// Install the pointer hook for the window behind `frame` (idempotent,
/// reinstalls if the HWND ever changes).
pub fn install_for_frame(frame: &eframe::Frame) {
    imp::install(frame);
}

#[cfg(windows)]
mod imp {
    use super::{Duration, Instant, PenSample};
    use std::sync::atomic::AtomicIsize;
    use std::sync::{LazyLock, Mutex};

    #[derive(Debug, Clone, Copy)]
    struct PenState {
        pressure01: f32,
        tilt: Option<(f32, f32)>,
        eraser: bool,
        at: Instant,
    }

    static PEN: LazyLock<Mutex<Option<PenState>>> = LazyLock::new(|| Mutex::new(None));
    static INSTALLED_HWND: AtomicIsize = AtomicIsize::new(0);

    pub fn latest() -> Option<PenSample> {
        let guard = PEN.lock().ok()?;
        let st = (*guard)?;
        if st.at.elapsed() < Duration::from_millis(500) {
            Some(PenSample {
                pressure01: st.pressure01,
                tilt: st.tilt,
                eraser: st.eraser,
            })
        } else {
            None
        }
    }

    pub fn seen_recently() -> bool {
        PEN.lock()
            .ok()
            .and_then(|g| *g)
            .map(|st| st.at.elapsed() < Duration::from_secs(2))
            .unwrap_or(false)
    }

    fn store(pressure01: f32, tilt: Option<(f32, f32)>, eraser: bool) {
        if let Ok(mut g) = PEN.lock() {
            *g = Some(PenState {
                pressure01,
                tilt,
                eraser,
                at: Instant::now(),
            });
        }
    }

    pub fn install(frame: &eframe::Frame) {
        let Some(hwnd) = winit_hwnd(frame) else {
            return;
        };
        if INSTALLED_HWND.load(std::sync::atomic::Ordering::Relaxed) == hwnd {
            return;
        }
        // SAFETY: classic subclassing of our own top-level window. The new
        // proc forwards every message to the previous proc; on failure the
        // window is left untouched.
        unsafe {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                CallWindowProcW, GetWindowLongPtrW, SetWindowLongPtrW, GWLP_WNDPROC,
            };
            let prev = GetWindowLongPtrW(hwnd as _, GWLP_WNDPROC);
            if prev == 0 {
                log::warn!("pen hook: GetWindowLongPtrW failed, pressure stays 1.0");
                return;
            }
            {
                let mut slot = OLD_PROC.lock().unwrap_or_else(|e| e.into_inner());
                *slot = prev;
            }
            let applied = SetWindowLongPtrW(hwnd as _, GWLP_WNDPROC, pen_wnd_proc as isize);
            if applied == 0 {
                log::warn!("pen hook: SetWindowLongPtrW failed, pressure stays 1.0");
                return;
            }
            INSTALLED_HWND.store(hwnd, std::sync::atomic::Ordering::Relaxed);
            log::info!("pen hook installed (HWND {hwnd:#x})");
        }
    }

    static OLD_PROC: LazyLock<Mutex<isize>> = LazyLock::new(|| Mutex::new(0));

    fn winit_hwnd(frame: &eframe::Frame) -> Option<isize> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let window = frame.winit_window()?;
        match window.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(h.hwnd.get() as isize),
            _ => None,
        }
    }

    unsafe extern "system" fn pen_wnd_proc(
        hwnd: windows_sys::Win32::Foundation::HWND,
        msg: u32,
        wparam: windows_sys::Win32::Foundation::WPARAM,
        lparam: windows_sys::Win32::Foundation::LPARAM,
    ) -> windows_sys::Win32::Foundation::LRESULT {
        use windows_sys::Win32::UI::Input::Pointer::{
            GetPointerPenInfo, GetPointerType, POINTER_PEN_INFO,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CallWindowProcW, PEN_FLAG_ERASER, PEN_MASK_PRESSURE, PEN_MASK_TILT_X, PEN_MASK_TILT_Y,
            PT_PEN, WM_POINTERDOWN, WM_POINTERUP, WM_POINTERUPDATE,
        };
        if msg == WM_POINTERDOWN || msg == WM_POINTERUPDATE || msg == WM_POINTERUP {
            // SAFETY: pointer id is valid while handling its own message.
            unsafe {
                let pointer_id = (wparam & 0xFFFF) as u32;
                let mut ptype = 0;
                if GetPointerType(pointer_id, &mut ptype) != 0 && ptype == PT_PEN {
                    let mut info: std::mem::MaybeUninit<POINTER_PEN_INFO> =
                        std::mem::MaybeUninit::uninit();
                    if GetPointerPenInfo(pointer_id, info.as_mut_ptr()) != 0 {
                        let info = info.assume_init();
                        let pressure = if info.penMask & PEN_MASK_PRESSURE != 0 {
                            (info.pressure as f32 / 1024.0).clamp(0.0, 1.0)
                        } else {
                            1.0
                        };
                        let tilt = if info.penMask & (PEN_MASK_TILT_X | PEN_MASK_TILT_Y) != 0 {
                            Some((info.tiltX as f32, info.tiltY as f32))
                        } else {
                            None
                        };
                        let eraser = info.penFlags & PEN_FLAG_ERASER != 0;
                        store(pressure, tilt, eraser);
                    }
                }
            }
        }
        // Forward everything (including the pointer message) to winit.
        // (Lock released before the call: the old proc may re-enter us.)
        let prev: isize = { *OLD_PROC.lock().unwrap_or_else(|e| e.into_inner()) };
        let prev_fn: windows_sys::Win32::UI::WindowsAndMessaging::WNDPROC =
            std::mem::transmute(prev);
        CallWindowProcW(prev_fn, hwnd, msg, wparam, lparam)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{Duration, Instant, PenSample};

    pub fn latest() -> Option<PenSample> {
        let _ = (Duration::ZERO, Instant::now());
        None
    }

    pub fn seen_recently() -> bool {
        false
    }

    pub fn install(_frame: &eframe::Frame) {}
}
