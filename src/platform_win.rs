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
//! says so honestly via [`pen_hook_installed`] / [`pen_has_pressure`]. When
//! the driver never reports pressure at all (e.g. Windows Ink disabled), the
//! status bar says exactly that instead of inventing a number.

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

/// What the driver actually delivers, for honest diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PenDebug {
    /// POINTER_INPUT_TYPE: 2 = touch, 3 = pen, 4 = mouse, -1 = unknown.
    pub pointer_type: i32,
    pub pen_mask: u32,
    pub raw_pressure: u32,
    /// Tip-pressure axis max the pointer path normalises by; 0 = the driver
    /// did not report one and the 32767 fallback is in use.
    pub pointer_axis_max: u32,
    /// Device property count the driver returned (u32::MAX = query failed).
    pub pointer_props: u32,
    /// True once any packet carried real pressure data.
    pub ever_pressure: bool,
    /// True once a Wintab context is live (pressure path).
    pub wintab: bool,
    /// Last raw pressure seen through the Wintab path (its own scale).
    pub wintab_raw: u32,
    /// Packets collected through the Wintab path.
    pub wintab_packets: u64,
    /// The Wintab context's current device index, or -1.
    pub wintab_device: i32,
    /// Span (max - min) the Wintab pressure is normalised by.
    pub wintab_span: i32,
}

/// Latest sample when it is fresh (< 500 ms old) AND the driver has ever
/// reported pressure, else None.
pub fn pen_sample() -> Option<PenSample> {
    imp::latest()
}

/// True when any pen packet arrived in the last 2 s. Drives the honest
/// "pressure: live/n/a" UI indicator.
pub fn pen_seen_recently() -> bool {
    imp::seen_recently()
}

/// True once the subclass hook is installed on a window.
pub fn pen_hook_installed() -> bool {
    imp::hook_installed()
}

/// Pen packets received (0 = driver sends no pen pointer input).
pub fn pen_packet_count() -> u64 {
    imp::packet_count()
}

/// Pointer packets that were not pens (mouse-emulation tell-tale).
pub fn pen_other_packet_count() -> u64 {
    imp::other_packet_count()
}

/// True once real pressure data arrived from the driver.
pub fn pen_has_pressure() -> bool {
    imp::has_pressure()
}

/// Raw driver state for the status-bar diagnostic.
pub fn pen_debug() -> PenDebug {
    imp::debug_info()
}

/// One-line account of how far the Wintab path got. Empty until an attempt
/// is made; after that it says exactly which step failed, so the UI never
/// has to guess why pressure is missing.
pub fn pen_wintab_status() -> String {
    imp::wintab_status()
}

/// Install the pointer hook for the window behind `frame` (idempotent,
/// reinstalls if the HWND ever changes).
pub fn install_for_frame(frame: &eframe::Frame) {
    imp::install(frame);
}

#[cfg(windows)]
mod imp {
    use super::{Duration, Instant, PenDebug, PenSample};
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, AtomicU64};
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
    /// Pen packets (PT_PEN that passed GetPointerPenInfo).
    static PACKETS: AtomicU64 = AtomicU64::new(0);
    /// Pointer packets that were NOT pens (mouse-emulation tell-tale).
    static OTHER_PACKETS: AtomicU64 = AtomicU64::new(0);
    /// Set once a packet carried a pressure value.
    static EVER_PRESSURE: AtomicBool = AtomicBool::new(false);
    static LAST_TYPE: AtomicI32 = AtomicI32::new(-1);
    static LAST_MASK: AtomicU32 = AtomicU32::new(0);
    static LAST_RAW: AtomicU32 = AtomicU32::new(0);
    static PTR_AXIS_MAX: AtomicU32 = AtomicU32::new(0);
    static PTR_PROP_COUNT: AtomicU32 = AtomicU32::new(0);

    pub fn latest() -> Option<PenSample> {
        // Never invent a pressure: without a driver that reports one there
        // is no pressure, and silently reading 1.0 hides that fact.
        if !EVER_PRESSURE.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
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

    /// True once the subclass hook is installed on a window.
    pub fn hook_installed() -> bool {
        INSTALLED_HWND.load(std::sync::atomic::Ordering::Relaxed) != 0
    }

    /// Pen packets received (0 = driver sends no pen pointer input).
    pub fn packet_count() -> u64 {
        PACKETS.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Pointer packets that were not pens.
    pub fn other_packet_count() -> u64 {
        OTHER_PACKETS.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// True once real pressure data arrived from the driver.
    pub fn has_pressure() -> bool {
        EVER_PRESSURE.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn debug_info() -> PenDebug {
        PenDebug {
            pointer_type: LAST_TYPE.load(std::sync::atomic::Ordering::Relaxed),
            pen_mask: LAST_MASK.load(std::sync::atomic::Ordering::Relaxed),
            raw_pressure: LAST_RAW.load(std::sync::atomic::Ordering::Relaxed),
            pointer_axis_max: PTR_AXIS_MAX.load(std::sync::atomic::Ordering::Relaxed),
            pointer_props: PTR_PROP_COUNT.load(std::sync::atomic::Ordering::Relaxed),
            ever_pressure: EVER_PRESSURE.load(std::sync::atomic::Ordering::Relaxed),
            wintab: wintab::ctx_loaded(),
            wintab_raw: wintab::last_raw(),
            wintab_packets: wintab::packet_count(),
            wintab_device: wintab::device(),
            wintab_span: wintab::span(),
        }
    }

    /// One-line account of the Wintab attempt.
    pub fn wintab_status() -> String {
        wintab::status()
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

    /// Update the pressure while preserving the flags the *other* backend
    /// supplied. Wintab gives us no eraser or tilt datum, so it must not
    /// clobber what the pointer path reported — otherwise flipping the pen
    /// over would flicker between erasing and painting as packets and
    /// pointer messages interleave.
    fn store_pressure_keeping_flags(pressure01: f32) {
        let (tilt, eraser) = PEN
            .lock()
            .ok()
            .and_then(|g| g.map(|s| (s.tilt, s.eraser)))
            .unwrap_or((None, false));
        store(pressure01, tilt, eraser);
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
                GetWindowLongPtrW, SetWindowLongPtrW, GWLP_WNDPROC,
            };
            let prev = GetWindowLongPtrW(hwnd as _, GWLP_WNDPROC);
            if prev == 0 {
                log::warn!("pen hook: GetWindowLongPtrW failed, no pen data");
                return;
            }
            {
                let mut slot = OLD_PROC.lock().unwrap_or_else(|e| e.into_inner());
                *slot = prev;
            }
            let applied = SetWindowLongPtrW(hwnd as _, GWLP_WNDPROC, pen_wnd_proc as isize);
            if applied == 0 {
                log::warn!("pen hook: SetWindowLongPtrW failed, no pen data");
                return;
            }
            INSTALLED_HWND.store(hwnd, std::sync::atomic::Ordering::Relaxed);
            log::info!("pen hook installed (HWND {hwnd:#x})");
            // Secondary path: Wintab (wintab32.dll) covers tablets whose
            // pointer input carries no pressure data.
            wintab::open(hwnd);
        }
    }

    static OLD_PROC: LazyLock<Mutex<isize>> = LazyLock::new(|| Mutex::new(0));

    // ------------------------------------------------------------------
    // Wintab: the classic tablet API, and the path that actually carries
    // pressure on most Windows tablets. Written from the public Wintab SDK
    // (wintab.h and its documentation) only. The following details are
    // load-bearing:
    //
    //  * a context must be ENABLED (`WTEnable`) and raised in the overlap
    //    order (`WTOverlap`) after opening, or it never sees a packet;
    //  * the pressure axis is per-device and only readable from the live
    //    context (`WTGet` -> `WTI_DEVICES + lcDevice`, `DVC_NPRESSURE`),
    //    which is why it is re-read on every `WT_PROXIMITY`;
    //  * `lcMoveMask` must accompany `lcPktData`;
    //  * packets are collected with `WTPacketsGet` (drain) rather than
    //    `WTPacket` (single serial) so none are dropped.
    //
    // Everything here degrades to "absent" when wintab32.dll is missing;
    // the pointer hook above still runs, and [`status`] records exactly
    // how far this got so the UI never has to guess.
    // ------------------------------------------------------------------
    mod wintab {
        use super::{
            store_pressure_keeping_flags, AtomicI32, AtomicIsize, AtomicU32, AtomicU64, LazyLock,
            Mutex, EVER_PRESSURE,
        };
        use std::sync::atomic::Ordering;

        /// LOGCONTEXT layout from wintab.h (wtabtype.h). All fields are
        /// 4-byte; lcName is a 40-byte char array, so the struct is 172
        /// bytes. Buffers below are over-sized on purpose.
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct LogContext {
            lc_name: [u8; 40],
            lc_options: u32,
            lc_status: u32,
            lc_locks: u32,
            lc_msg_base: u32,
            lc_device: u32,
            lc_pkt_rate: u32,
            lc_pkt_data: u32,
            lc_pkt_mode: u32,
            lc_move_mask: u32,
            lc_btn_dn_mask: u32,
            lc_btn_up_mask: u32,
            lc_in_org_x: u32,
            lc_in_org_y: u32,
            lc_in_org_z: u32,
            lc_in_ext_x: u32,
            lc_in_ext_y: u32,
            lc_in_ext_z: u32,
            lc_out_org_x: u32,
            lc_out_org_y: u32,
            lc_out_ext_x: u32,
            lc_out_ext_y: u32,
            lc_out_ext_z: u32,
            lc_sens_x: u32,
            lc_sens_y: u32,
            lc_sens_z: u32,
            lc_sys_mode: i32,
            lc_sys_org_x: i32,
            lc_sys_org_y: i32,
            lc_sys_ext_x: i32,
            lc_sys_ext_y: i32,
            lc_sys_sens_x: u32,
            lc_sys_sens_y: u32,
            lc_sys_sens_z: u32,
        }

        impl LogContext {
            fn zeroed() -> Self {
                // SAFETY: plain-old-data, all-zero is a valid context.
                unsafe { std::mem::zeroed() }
            }
            fn as_bytes(&self) -> &[u8] {
                // SAFETY: matches the file layout the DLL writes.
                unsafe {
                    std::slice::from_raw_parts(
                        self as *const Self as *const u8,
                        std::mem::size_of::<Self>(),
                    )
                }
            }
            fn as_bytes_mut(&mut self) -> &mut [u8] {
                unsafe {
                    std::slice::from_raw_parts_mut(
                        self as *mut Self as *mut u8,
                        std::mem::size_of::<Self>(),
                    )
                }
            }
        }

        /// axMin/axMax/axUnits/axResolution (4 longs).
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct Axis {
            min: i32,
            max: i32,
            units: i32,
            res: i32,
        }

        // ---------------------------------------------------------------
        // wintab.h constants. These were previously guessed and the guess
        // was wrong (the pressure axis is 15, not 3), so they are now
        // transcribed from the header distributed with the Wintab SDK
        // (Wacom Company, Ltd.; portions LCS/Telegraphics).
        // ---------------------------------------------------------------

        /// Packet tag bits (`PK_*`), in increasing bit-value order.
        const PK_CURSOR: u32 = 0x0020;
        const PK_BUTTONS: u32 = 0x0040;
        const PK_X: u32 = 0x0080;
        const PK_Y: u32 = 0x0100;
        const PK_NORMAL_PRESSURE: u32 = 0x0400;

        /// Context options (`CXO_*`).
        const CXO_MESSAGES: u32 = 0x0004;
        const CXO_CSRMESSAGES: u32 = 0x0008;

        /// Context status bits (`CXS_*`).
        const CXS_DISABLED: u32 = 0x0001;

        /// `WTInfo` categories.
        const WTI_INTERFACE: u32 = 1;
        const WTI_DEFSYSCTX: u32 = 4;
        const WTI_DEVICES: u32 = 100;
        /// `WTI_INTERFACE` sub-index: number of devices.
        const IFC_NDEVICES: u32 = 4;
        /// `WTI_DEVICES` sub-index: the tablet's normal (tip) pressure axis.
        const DVC_NPRESSURE: u32 = 15;

        /// Message offsets added to the context's message base.
        const WT_PACKET_OFF: u32 = 0;
        const WT_PROXIMITY_OFF: u32 = 5;

        /// `WTInfoA`/`WTOpenA`/... as resolved from wintab32.dll. Every
        /// parameter is 32-bit because that is what the real exports take
        /// (`UINT`, `HCTX`, `BOOL` on Win32).
        struct Api {
            info: unsafe extern "system" fn(u32, u32, *mut u8) -> u32,
            open: unsafe extern "system" fn(isize, *const u8, i32) -> isize,
            close: unsafe extern "system" fn(isize) -> i32,
            packets_get: unsafe extern "system" fn(isize, i32, *mut u8) -> i32,
            enable: unsafe extern "system" fn(isize, i32) -> i32,
            overlap: unsafe extern "system" fn(isize, i32) -> i32,
            get: unsafe extern "system" fn(isize, *mut u8) -> i32,
        }

        static CTX: AtomicIsize = AtomicIsize::new(0);
        static PACKET_MSG: AtomicU32 = AtomicU32::new(0);
        static PROX_MSG: AtomicU32 = AtomicU32::new(u32::MAX);
        /// Pressure axis minimum, and its span (max - min).
        static PMIN: AtomicI32 = AtomicI32::new(0);
        /// Used until the driver's axis is read. 32767 covers the Intuos
        /// readings seen so far; a real sample above it widens the span.
        static PSPAN: AtomicI32 = AtomicI32::new(32767);
        static PRESSURE_OFF: AtomicU32 = AtomicU32::new(0);
        static STRIDE: AtomicU32 = AtomicU32::new(20);
        /// The context's current device index (for the status line).
        static DEVICE: AtomicI32 = AtomicI32::new(-1);
        /// Packets collected through this path.
        static WINTAB_PACKETS: AtomicU64 = AtomicU64::new(0);
        /// Last raw pressure seen through this path (diagnostics).
        static LAST_WRAW: AtomicU32 = AtomicU32::new(0);
        /// One-line account of how far the Wintab path got, for the UI.
        static NOTE: LazyLock<Mutex<String>> = LazyLock::new(|| Mutex::new(String::new()));
        static AUTH: LazyLock<Mutex<Option<Api>>> = LazyLock::new(|| Mutex::new(None));

        fn wide(s: &str) -> Vec<u16> {
            s.encode_utf16().chain(std::iter::once(0)).collect()
        }

        fn ascii(s: &str) -> Vec<u8> {
            let mut v: Vec<u8> = s.bytes().collect();
            v.push(0);
            v
        }

        /// Record how far this path got, for the status bar and the log.
        fn note(msg: String) {
            log::info!("pen wintab: {msg}");
            if let Ok(mut g) = NOTE.lock() {
                *g = msg;
            }
        }

        /// The recorded Wintab account (empty until an attempt is made).
        pub fn status() -> String {
            NOTE.lock().map(|g| g.clone()).unwrap_or_default()
        }

        /// Normalise one raw Wintab pressure against the axis. A sample above
        /// the span proves the axis is wider than it was set to, so the span
        /// is widened to cover it rather than saturating at the old limit.
        fn normalise_raw(raw: u32, min: i32, span: &mut i32) -> f32 {
            let above = raw as i64 - min as i64;
            if above > *span as i64 {
                *span = above.min(i32::MAX as i64) as i32;
            }
            ((raw as f32 - min as f32) / (*span).max(1) as f32).clamp(0.0, 1.0)
        }

        fn load_api() -> Option<Api> {
            unsafe fn addr(m: *mut std::ffi::c_void, name: &str) -> Option<isize> {
                use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
                let p = GetProcAddress(m, ascii(name).as_ptr());
                p.map(|f| f as *const () as isize)
            }
            unsafe {
                use windows_sys::Win32::System::LibraryLoader::{
                    LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
                };
                let name = wide("wintab32.dll");
                let m = LoadLibraryExW(
                    name.as_ptr(),
                    std::ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                );
                if m.is_null() {
                    return None;
                }
                let info = addr(m, "WTInfoA")?;
                let open = addr(m, "WTOpenA")?;
                let close = addr(m, "WTClose")?;
                let packets_get = addr(m, "WTPacketsGet")?;
                // The visibility and context-edit functions are what make a
                // context actually deliver packets; without them there is no
                // point opening one.
                let enable = addr(m, "WTEnable")?;
                let overlap = addr(m, "WTOverlap")?;
                let get = addr(m, "WTGetA")?;
                Some(Api {
                    info: std::mem::transmute(info),
                    open: std::mem::transmute(open),
                    close: std::mem::transmute(close),
                    packets_get: std::mem::transmute(packets_get),
                    enable: std::mem::transmute(enable),
                    overlap: std::mem::transmute(overlap),
                    get: std::mem::transmute(get),
                })
            }
        }

        /// Copy a context the driver wrote into staging into our struct,
        /// never reading past the driver's own reported size.
        fn read_context(dst: &mut LogContext, src: &[u8], n: usize) -> bool {
            let need = std::mem::size_of::<LogContext>();
            if n < need || src.len() < need {
                return false;
            }
            // SAFETY: `dst` is a live plain-old-data struct of exactly `need`
            // bytes and `src` is at least that long.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    src.as_ptr(),
                    dst as *mut LogContext as *mut u8,
                    need,
                );
            }
            true
        }

        /// Re-read the pressure axis from the live context.
        ///
        /// The axis belongs to the context's *current device*, and the
        /// driver's sensitivity setting can change at any time, so this is
        /// re-queried rather than cached once at start-up.
        fn refresh_pressure_range(api: &Api) {
            let c = CTX.load(Ordering::Relaxed);
            if c == 0 {
                return;
            }
            let mut staging = [0u8; 256];
            let got = unsafe { (api.get)(c, staging.as_mut_ptr()) };
            if got == 0 {
                return;
            }
            let mut lc = LogContext::zeroed();
            if !read_context(&mut lc, &staging, got as usize) {
                return;
            }
            let mut ax = Axis {
                min: 0,
                max: 0,
                units: 0,
                res: 0,
            };
            let r = unsafe {
                (api.info)(
                    WTI_DEVICES + lc.lc_device,
                    DVC_NPRESSURE,
                    &mut ax as *mut Axis as *mut u8,
                )
            };
            if (r as usize) >= std::mem::size_of::<Axis>() && ax.max > ax.min {
                PMIN.store(ax.min, Ordering::Relaxed);
                PSPAN.store(ax.max - ax.min, Ordering::Relaxed);
                DEVICE.store(lc.lc_device as i32, Ordering::Relaxed);
            }
        }

        /// Fields requested from the driver; also fixes the byte offset of
        /// the pressure value inside each packet.
        const MASK: u32 = PK_CURSOR | PK_BUTTONS | PK_X | PK_Y | PK_NORMAL_PRESSURE;

        /// Every field we request is 4 bytes wide (none of the multi-word
        /// `ORIENTATION`/`ROTATION` blocks are asked for), so the stride
        /// between packets is simply the requested field count times 4.
        /// `WTPacketsGet` lays packets out back to back at this stride.
        fn packet_stride(mask: u32) -> u32 {
            mask.count_ones() * 4
        }

        /// Byte offset of the pressure field. Wintab orders packet fields by
        /// increasing tag bit value — which is exactly how `pktdef.h` builds
        /// the `PACKET` struct — so this is derived, not guessed.
        fn pressure_offset(mask: u32) -> u32 {
            (mask & (PK_NORMAL_PRESSURE - 1)).count_ones() * 4
        }

        /// Open a Wintab context for this window (idempotent per HWND).
        pub fn open(hwnd: isize) -> bool {
            let mut slot = AUTH.lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_none() {
                match load_api() {
                    Some(api) => *slot = Some(api),
                    None => {
                        note("wintab32.dll not found".into());
                        return false;
                    }
                }
            }
            let Some(api) = slot.as_ref() else {
                return false;
            };
            if CTX.load(Ordering::Relaxed) != 0 {
                return true;
            }
            // Start from the system's default context, which carries
            // CXO_SYSTEM so the pen still drives the cursor and the rest of
            // the UI keeps working exactly as before.
            let mut staging = [0u8; 256];
            let n = unsafe { (api.info)(WTI_DEFSYSCTX, 0, staging.as_mut_ptr()) };
            let mut ctx = LogContext::zeroed();
            if !read_context(&mut ctx, &staging, n as usize) {
                note(format!(
                    "WTInfoA(DEFSYSCTX) size {n} too small for {} — cannot open",
                    std::mem::size_of::<LogContext>()
                ));
                return false;
            }
            ctx.lc_pkt_data = MASK;
            ctx.lc_move_mask = MASK;
            ctx.lc_pkt_mode = 0;
            ctx.lc_options |= CXO_MESSAGES | CXO_CSRMESSAGES;
            let c = unsafe { (api.open)(hwnd, ctx.as_bytes().as_ptr(), 1) };
            if c == 0 {
                note("WTOpenA failed".into());
                return false;
            }
            CTX.store(c, Ordering::Relaxed);
            PACKET_MSG.store(ctx.lc_msg_base + WT_PACKET_OFF, Ordering::Relaxed);
            PROX_MSG.store(ctx.lc_msg_base + WT_PROXIMITY_OFF, Ordering::Relaxed);
            PRESSURE_OFF.store(pressure_offset(MASK), Ordering::Relaxed);
            STRIDE.store(packet_stride(MASK), Ordering::Relaxed);
            // Enable and raise. WTOpenA alone leaves a context that never
            // reports: Wintab hands the tablet to whichever context is on top
            // of the overlap order and enabled, and both are opt-in.
            let enabled = unsafe { (api.enable)(c, 1) } != 0;
            let on_top = unsafe { (api.overlap)(c, 1) } != 0;
            refresh_pressure_range(api);
            let mut ndev: u32 = 0;
            unsafe { (api.info)(WTI_INTERFACE, IFC_NDEVICES, &mut ndev as *mut u32 as *mut u8) };
            let disabled = (ctx.lc_status & CXS_DISABLED) != 0;
            note(format!(
                "ctx opened dev={} bases={}/{} pkt={}B off={} pressure {}..{} \
                 enable={} overlap={} devices={}{}",
                ctx.lc_device,
                ctx.lc_msg_base + WT_PACKET_OFF,
                ctx.lc_msg_base + WT_PROXIMITY_OFF,
                STRIDE.load(Ordering::Relaxed),
                PRESSURE_OFF.load(Ordering::Relaxed),
                PMIN.load(Ordering::Relaxed),
                PMIN.load(Ordering::Relaxed) + PSPAN.load(Ordering::Relaxed),
                enabled,
                on_top,
                ndev,
                if disabled { " status=DISABLED" } else { "" }
            ));
            true
        }

        /// Handle a message addressed to the wintab context, if any.
        pub unsafe fn handle(msg: u32, _wparam: usize) {
            let c = CTX.load(Ordering::Relaxed);
            if c == 0 {
                return;
            }
            // Bind the guard so the Api reference stays alive across calls.
            let guard = AUTH.lock().unwrap_or_else(|e| e.into_inner());
            let Some(api) = guard.as_ref() else {
                return;
            };
            if msg == PROX_MSG.load(Ordering::Relaxed) {
                // Pen entered (or left) range. This is when the axis becomes
                // readable, so re-read it here rather than only at open.
                refresh_pressure_range(api);
                return;
            }
            if msg != PACKET_MSG.load(Ordering::Relaxed) {
                return;
            }
            // Drain the whole queue in one call. WTPacket(serial) fetches a
            // single packet, and a dropped one is pressure that never lands.
            const MAX_PKTS: usize = 64;
            let stride = STRIDE.load(Ordering::Relaxed).max(4) as usize;
            let mut buf = [0u8; MAX_PKTS * 32];
            let n = unsafe { (api.packets_get)(c, MAX_PKTS as i32, buf.as_mut_ptr()) };
            if n <= 0 {
                return;
            }
            let off = PRESSURE_OFF.load(Ordering::Relaxed) as usize;
            let min = PMIN.load(Ordering::Relaxed);
            let mut span = PSPAN.load(Ordering::Relaxed).max(1);
            let mut last: Option<(u32, f32)> = None;
            for i in 0..(n as usize).min(MAX_PKTS) {
                let base = i * stride;
                if base + off + 4 > buf.len() {
                    break;
                }
                let raw = u32::from_ne_bytes([
                    buf[base + off],
                    buf[base + off + 1],
                    buf[base + off + 2],
                    buf[base + off + 3],
                ]);
                // A packet carrying real pressure is the proof that this
                // path works; without recording it the sample would be
                // discarded and the UI would keep saying "no pressure".
                if raw > 0 {
                    EVER_PRESSURE.store(true, Ordering::Relaxed);
                }
                WINTAB_PACKETS.fetch_add(1, Ordering::Relaxed);
                last = Some((raw, normalise_raw(raw, min, &mut span)));
            }
            PSPAN.store(span, Ordering::Relaxed);
            if let Some((raw, p)) = last {
                LAST_WRAW.store(raw, Ordering::Relaxed);
                // Keep the eraser/tilt the pointer path reported: Wintab
                // does not carry them, and overwriting would make the eraser
                // tip flicker back to painting.
                store_pressure_keeping_flags(p);
            }
        }

        /// Packets collected through this path (diagnostics).
        pub fn packet_count() -> u64 {
            WINTAB_PACKETS.load(Ordering::Relaxed)
        }

        /// Last raw pressure seen through this path (diagnostics).
        pub fn last_raw() -> u32 {
            LAST_WRAW.load(Ordering::Relaxed)
        }

        /// The context's current device index, or -1 (diagnostics).
        pub fn device() -> i32 {
            DEVICE.load(Ordering::Relaxed)
        }

        /// The pressure span raw values are normalised by (diagnostics).
        pub fn span() -> i32 {
            PSPAN.load(Ordering::Relaxed)
        }

        pub unsafe fn close_all() {
            let c = CTX.swap(0, Ordering::Relaxed);
            if c != 0 {
                if let Some(api) = AUTH.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    unsafe { (api.close)(c) };
                }
            }
        }

        /// True once a Wintab context is live (diagnostics only).
        pub fn ctx_loaded() -> bool {
            CTX.load(Ordering::Relaxed) != 0
        }

        #[cfg(test)]
        mod tests {
            use super::*;

            /// Light touch must not saturate on the real Intuos axis. A raw
            /// value well under the span stays well under full pressure, and
            /// a sample above a stale span widens it instead of clamping.
            #[test]
            fn normalise_raw_uses_axis_and_widens_when_exceeded() {
                let mut span = 32767;
                assert!((normalise_raw(3000, 0, &mut span) - 3000.0 / 32767.0).abs() < 1e-6);
                assert_eq!(span, 32767);
                assert_eq!(normalise_raw(32767, 0, &mut span), 1.0);

                let mut stale = 1023;
                let p = normalise_raw(3000, 0, &mut stale);
                assert_eq!(stale, 3000, "a sample above the span widens it");
                assert_eq!(p, 1.0);
                assert!(normalise_raw(1500, 0, &mut stale) < 0.6);

                let mut s = 32767;
                assert_eq!(normalise_raw(0, 0, &mut s), 0.0);
                assert_eq!(normalise_raw(10, 20, &mut s), 0.0, "below min clamps to 0");
            }

            /// The context layout must match `LOGCONTEXTA` byte for byte.
            /// Getting this wrong is silent: the driver simply reports a
            /// size we reject, or we write options into the wrong fields.
            #[test]
            fn log_context_matches_the_wintab_header_layout() {
                let lc = LogContext::zeroed();
                let base = &lc as *const LogContext as usize;
                let off = |p: usize| p - base;
                assert_eq!(std::mem::size_of::<LogContext>(), 172, "LOGCONTEXTA size");
                assert_eq!(off(&lc.lc_options as *const u32 as usize), 40);
                assert_eq!(off(&lc.lc_status as *const u32 as usize), 44);
                assert_eq!(off(&lc.lc_msg_base as *const u32 as usize), 52);
                assert_eq!(off(&lc.lc_device as *const u32 as usize), 56);
                assert_eq!(off(&lc.lc_pkt_data as *const u32 as usize), 64);
                assert_eq!(off(&lc.lc_move_mask as *const u32 as usize), 72);
            }

            /// Packet layout is derived from the mask, never guessed:
            /// five 4-byte fields with pressure last.
            #[test]
            fn packet_offset_and_stride_follow_the_mask() {
                assert_eq!(packet_stride(MASK), 20);
                assert_eq!(pressure_offset(MASK), 16);
                // Pressure on its own starts at the front of the packet.
                assert_eq!(pressure_offset(PK_NORMAL_PRESSURE), 0);
                assert_eq!(packet_stride(PK_NORMAL_PRESSURE), 4);
                // One field ahead of it.
                assert_eq!(pressure_offset(PK_X | PK_NORMAL_PRESSURE), 4);
                // Tags we never request must not shift the offset.
                // PK_CONTEXT (0x1) and PK_STATUS (0x2) sit below pressure in
                // bit order, so they *do* push it back…
                assert_eq!(pressure_offset(MASK | 0x0001 | 0x0002), 24);
                // …while higher-valued tags (PK_ORIENTATION 0x1000) do not,
                // because pressure is ordered before them.
                assert_eq!(pressure_offset(MASK | 0x1000 | 0x2000), 16);
            }
        }
    }

    fn winit_hwnd(frame: &eframe::Frame) -> Option<isize> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let window = frame.winit_window()?;
        match window.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(h.hwnd.get() as isize),
            _ => None,
        }
    }

    /// Normalises a WM_POINTER pen pressure against the device's axis top.
    fn pointer_pressure01(raw: u32, max: f32) -> f32 {
        (raw as f32 / max.max(1.0)).clamp(0.0, 1.0)
    }

    /// Top of the pen's tip-pressure axis for `device`, read from the
    /// driver's own pointer-device properties (digitizer usage 0x0D/0x30).
    ///
    /// WM_POINTER pressure is the driver's raw axis (about 0..32767 on a
    /// Wacom Intuos), not 0..1024, so a fixed 1024 divisor saturated almost
    /// any touch to full pressure. Falls back to 32767 when the driver reports
    /// no properties. Cached per device.
    fn pen_pressure_max(device: windows_sys::Win32::Foundation::HANDLE) -> f32 {
        use std::sync::Mutex;
        use windows_sys::Win32::UI::Controls::POINTER_DEVICE_PROPERTY;
        use windows_sys::Win32::UI::Input::Pointer::GetPointerDeviceProperties;
        static CACHE: Mutex<Option<(isize, f32)>> = Mutex::new(None);
        const FALLBACK: f32 = 32767.0;
        let key = device as isize;
        if let Ok(g) = CACHE.lock() {
            if let Some((k, max)) = *g {
                if k == key {
                    return max;
                }
            }
        }
        let max = unsafe {
            let mut count: u32 = 0;
            let first = GetPointerDeviceProperties(device, &mut count, std::ptr::null_mut());
            let mut props: Vec<POINTER_DEVICE_PROPERTY> = Vec::with_capacity(count as usize);
            let mut found = None;
            PTR_PROP_COUNT.store(
                if first != 0 { count } else { u32::MAX },
                std::sync::atomic::Ordering::Relaxed,
            );
            if count > 0 {
                props.resize_with(count as usize, || std::mem::zeroed());
                let second = GetPointerDeviceProperties(device, &mut count, props.as_mut_ptr());
                PTR_PROP_COUNT.store(
                    if second != 0 { count } else { u32::MAX },
                    std::sync::atomic::Ordering::Relaxed,
                );
                if second != 0 {
                    found = props
                        .iter()
                        .take(count as usize)
                        .find(|p| p.usagePageId == 0x0D && p.usageId == 0x30)
                        .map(|p| p.logicalMax as f32)
                        .filter(|m| *m > 0.0);
                }
            }
            found.unwrap_or(FALLBACK)
        };
        if let Ok(mut g) = CACHE.lock() {
            *g = Some((key, max));
        }
        PTR_AXIS_MAX.store(
            if max == FALLBACK { 0 } else { max as u32 },
            std::sync::atomic::Ordering::Relaxed,
        );
        max
    }

    unsafe extern "system" fn pen_wnd_proc(
        hwnd: windows_sys::Win32::Foundation::HWND,
        msg: u32,
        wparam: windows_sys::Win32::Foundation::WPARAM,
        lparam: windows_sys::Win32::Foundation::LPARAM,
    ) -> windows_sys::Win32::Foundation::LRESULT {
        use windows_sys::Win32::UI::Input::Pointer::{GetPointerPenInfo, GetPointerType, POINTER_PEN_INFO};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CallWindowProcW, PEN_FLAG_ERASER, PEN_MASK_PRESSURE, PEN_MASK_TILT_X, PEN_MASK_TILT_Y,
            POINTER_INPUT_TYPE, PT_PEN, WM_POINTERDOWN, WM_POINTERUP, WM_POINTERUPDATE,
        };
        // Wintab (Wacom) delivers pressure on its own private message.
        unsafe { wintab::handle(msg, wparam) };
        if msg == WM_POINTERDOWN || msg == WM_POINTERUPDATE || msg == WM_POINTERUP {
            // SAFETY: pointer id is valid while handling its own message.
            unsafe {
                let pointer_id = (wparam & 0xFFFF) as u32;
                let mut ptype: POINTER_INPUT_TYPE = 0;
                let is_pen =
                    GetPointerType(pointer_id, &mut ptype) != 0 && ptype == PT_PEN;
                LAST_TYPE.store(if is_pen { 3 } else { -2 }, std::sync::atomic::Ordering::Relaxed);
                if is_pen {
                    let mut info: std::mem::MaybeUninit<POINTER_PEN_INFO> =
                        std::mem::MaybeUninit::uninit();
                    if GetPointerPenInfo(pointer_id, info.as_mut_ptr()) != 0 {
                        let info = info.assume_init();
                        LAST_MASK.store(info.penMask, std::sync::atomic::Ordering::Relaxed);
                        LAST_RAW.store(info.pressure, std::sync::atomic::Ordering::Relaxed);
                        PACKETS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        // Wacom drivers frequently report a real pressure
                        // value WITHOUT setting PEN_MASK_PRESSURE; trust a
                        // non-zero raw pressure as well.
                        let has_pressure =
                            (info.penMask & PEN_MASK_PRESSURE) != 0 || info.pressure > 0;
                        if has_pressure {
                            EVER_PRESSURE.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        // A contact packet that carries no pressure datum
                        // keeps the last one instead of collapsing to 0.
                        let pressure = if has_pressure {
                            pointer_pressure01(
                                info.pressure,
                                pen_pressure_max(info.pointerInfo.sourceDevice),
                            )
                        } else {
                            PEN.lock()
                                .ok()
                                .and_then(|g| g.map(|s| s.pressure01))
                                .unwrap_or(1.0)
                        };
                        let tilt = if (info.penMask & (PEN_MASK_TILT_X | PEN_MASK_TILT_Y)) != 0 {
                            Some((info.tiltX as f32, info.tiltY as f32))
                        } else {
                            None
                        };
                        let eraser = (info.penFlags & PEN_FLAG_ERASER) != 0;
                        store(pressure, tilt, eraser);
                    }
                } else {
                    OTHER_PACKETS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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

    #[cfg(test)]
    mod tests {
        use super::*;

        /// A driver axis of 32767 must not saturate on light touch: a reading
        /// around 3000 is well under full pressure.
        #[test]
        fn pointer_pressure_uses_device_axis_not_fixed_1024() {
            assert!((pointer_pressure01(3000, 32767.0) - 3000.0 / 32767.0).abs() < 1e-6);
            assert!(pointer_pressure01(3000, 32767.0) < 0.1);
            assert_eq!(pointer_pressure01(0, 32767.0), 0.0);
            assert_eq!(pointer_pressure01(32767, 32767.0), 1.0);
            assert_eq!(pointer_pressure01(5000, 0.0), 1.0);
        }

        /// Both backends feed one sample slot. Wintab carries pressure only,
        /// so it must not wipe the eraser/tilt the pointer path reported.
        #[test]
        fn wintab_pressure_update_keeps_pointer_flags() {
            EVER_PRESSURE.store(true, std::sync::atomic::Ordering::Relaxed);
            // Pointer path: eraser tip, tilted, no usable pressure.
            store(0.4, Some((12.0, -7.0)), true);
            // Wintab path: real pressure arrives.
            store_pressure_keeping_flags(0.82);
            let s = latest().expect("a fresh sample should be available");
            assert!(
                (s.pressure01 - 0.82).abs() < 1e-6,
                "Wintab pressure must win, got {}",
                s.pressure01
            );
            assert!(s.eraser, "pointer eraser flag must survive");
            assert_eq!(s.tilt, Some((12.0, -7.0)), "pointer tilt must survive");
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{Duration, Instant, PenDebug, PenSample};

    pub fn latest() -> Option<PenSample> {
        let _ = (Duration::ZERO, Instant::now());
        None
    }

    pub fn seen_recently() -> bool {
        false
    }

    pub fn hook_installed() -> bool {
        false
    }

    pub fn packet_count() -> u64 {
        0
    }

    pub fn other_packet_count() -> u64 {
        0
    }

    pub fn has_pressure() -> bool {
        false
    }

    pub fn debug_info() -> PenDebug {
        PenDebug::default()
    }

    pub fn wintab_status() -> String {
        String::new()
    }

    pub fn install(_frame: &eframe::Frame) {}
}

/// Follow the Windows accessibility preference, including changes while running.
pub fn system_reduced_motion() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION};
        let mut enabled: i32 = 1;
        // SAFETY: SPI writes one BOOL to a valid aligned pointer.
        let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0,
            (&mut enabled as *mut i32).cast(), 0) };
        ok != 0 && enabled == 0
    }
    #[cfg(not(windows))]
    { false }
}
