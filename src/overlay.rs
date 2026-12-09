use crate::config::{OverlayCorner, OverlayHotkey, OverlaySettings};
use crate::ipc::{FrameGenLiveStatus, TelemetrySnapshot};
use crate::logger;
use ab_glyph::{Font, FontArc, PxScale, ScaleFont};
use std::ffi::c_void;
use std::fs;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use windows_sys::Win32::Foundation::{COLORREF, HANDLE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
    AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP,
    HDC, HGDIOBJ,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetSystemMetrics,
    MsgWaitForMultipleObjectsEx, PeekMessageW, RegisterClassW, SetWindowDisplayAffinity,
    SetWindowPos, ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW, HWND_TOPMOST, MSG,
    MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, UpdateLayeredWindow,
    WDA_EXCLUDEFROMCAPTURE, WDA_MONITOR, WM_HOTKEY, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const HOTKEY_ID_TOGGLE: i32 = 0x4B42;

fn to_wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn load_overlay_font() -> Option<FontArc> {
    let candidates = [
        r"C:\Windows\Fonts\consolab.ttf",
        r"C:\Windows\Fonts\consola.ttf",
        r"C:\Windows\Fonts\seguisb.ttf",
        r"C:\Windows\Fonts\segoeui.ttf",
    ];
    for p in candidates {
        if let Ok(bytes) = fs::read(p) {
            if let Ok(font) = FontArc::try_from_vec(bytes) {
                return Some(font);
            }
        }
    }
    None
}

fn hotkey_params(hk: OverlayHotkey) -> (u32, u32) {
    match hk {
        OverlayHotkey::CtrlShiftO => (MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, b'O' as u32),
        OverlayHotkey::CtrlAltO => (MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, b'O' as u32),
        OverlayHotkey::CtrlShiftF => (MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, b'F' as u32),
        OverlayHotkey::F9 => (MOD_NOREPEAT, 0x78),
        OverlayHotkey::F10 => (MOD_NOREPEAT, 0x79),
    }
}

#[derive(Clone, Copy)]
struct Rgba {
    r: u8,
    g: u8,
    b: u8,
    a: u8,
}

impl Rgba {
    const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
}

struct HudCanvas {
    width: usize,
    height: usize,
    // Straight RGBA float accumulator or premultiplied BGRA directly
    pixels: Vec<[f32; 4]>, // r, g, b, a in 0..1 (premultiplied)
}

impl HudCanvas {
    fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            pixels: vec![[0.0; 4]; width * height],
        }
    }

    #[inline]
    fn blend_pixel(&mut self, x: i32, y: i32, r: f32, g: f32, b: f32, a: f32) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 || a <= 0.001 {
            return;
        }
        let idx = (y as usize) * self.width + (x as usize);
        let dst = self.pixels[idx];
        let inv = 1.0 - a;
        self.pixels[idx] = [
            r * a + dst[0] * inv,
            g * a + dst[1] * inv,
            b * a + dst[2] * inv,
            a + dst[3] * inv,
        ];
    }

    fn fill_rounded_rect(&mut self, x0: f32, y0: f32, w: f32, h: f32, radius: f32, col: Rgba) {
        let cr = col.r as f32 / 255.0;
        let cg = col.g as f32 / 255.0;
        let cb = col.b as f32 / 255.0;
        let ca = col.a as f32 / 255.0;

        let cx = x0 + w * 0.5;
        let cy = y0 + h * 0.5;
        let bx = w * 0.5 - radius;
        let by = h * 0.5 - radius;

        let min_x = (x0.floor() as i32 - 1).max(0);
        let min_y = (y0.floor() as i32 - 1).max(0);
        let max_x = ((x0 + w).ceil() as i32 + 1).min(self.width as i32 - 1);
        let max_y = ((y0 + h).ceil() as i32 + 1).min(self.height as i32 - 1);

        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let qx = (px as f32 + 0.5 - cx).abs() - bx;
                let qy = (py as f32 + 0.5 - cy).abs() - by;
                let dist = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.001 {
                    self.blend_pixel(px, py, cr, cg, cb, ca * cov);
                }
            }
        }
    }

    fn stroke_rounded_rect(&mut self, x0: f32, y0: f32, w: f32, h: f32, radius: f32, col: Rgba) {
        let cr = col.r as f32 / 255.0;
        let cg = col.g as f32 / 255.0;
        let cb = col.b as f32 / 255.0;
        let ca = col.a as f32 / 255.0;

        let cx = x0 + w * 0.5;
        let cy = y0 + h * 0.5;
        let bx = w * 0.5 - radius;
        let by = h * 0.5 - radius;

        let min_x = (x0.floor() as i32 - 1).max(0);
        let min_y = (y0.floor() as i32 - 1).max(0);
        let max_x = ((x0 + w).ceil() as i32 + 1).min(self.width as i32 - 1);
        let max_y = ((y0 + h).ceil() as i32 + 1).min(self.height as i32 - 1);

        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let qx = (px as f32 + 0.5 - cx).abs() - bx;
                let qy = (py as f32 + 0.5 - cy).abs() - by;
                let dist = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
                let cov = (1.0 - (dist.abs() - 0.1)).clamp(0.0, 1.0);
                if cov > 0.001 {
                    self.blend_pixel(px, py, cr, cg, cb, ca * cov);
                }
            }
        }
    }

    fn draw_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, col: Rgba) {
        let cr = col.r as f32 / 255.0;
        let cg = col.g as f32 / 255.0;
        let cb = col.b as f32 / 255.0;
        let ca = col.a as f32 / 255.0;

        let steps = ((x1 - x0).abs().max((y1 - y0).abs()) * 2.0).ceil().max(1.0) as i32;
        for s in 0..=steps {
            let t = s as f32 / steps as f32;
            let fx = x0 + (x1 - x0) * t;
            let fy = y0 + (y1 - y0) * t;
            let ix = fx.floor() as i32;
            let iy = fy.floor() as i32;
            for oy in 0..=1 {
                for ox in 0..=1 {
                    let dx = (fx - (ix + ox) as f32).abs();
                    let dy = (fy - (iy + oy) as f32).abs();
                    let w = (1.0 - dx).max(0.0) * (1.0 - dy).max(0.0);
                    if w > 0.02 {
                        self.blend_pixel(ix + ox, iy + oy, cr, cg, cb, ca * w);
                    }
                }
            }
        }
    }

    fn draw_text(
        &mut self,
        font: &Option<FontArc>,
        x: f32,
        y: f32,
        px_size: f32,
        col: Rgba,
        text: &str,
    ) {
        let Some(font) = font else {
            return;
        };
        let cr = col.r as f32 / 255.0;
        let cg = col.g as f32 / 255.0;
        let cb = col.b as f32 / 255.0;
        let ca = col.a as f32 / 255.0;

        let scale = PxScale::from(px_size);
        let scaled = font.as_scaled(scale);
        let mut cursor_x = x;
        let baseline_y = y + scaled.ascent();

        for ch in text.chars() {
            let gid = font.glyph_id(ch);
            let adv = scaled.h_advance(gid);
            let glyph = gid.with_scale_and_position(scale, ab_glyph::point(cursor_x, baseline_y));
            if let Some(outlined) = font.outline_glyph(glyph) {
                let bounds = outlined.px_bounds();
                outlined.draw(|gx, gy, cov| {
                    let px = bounds.min.x as i32 + gx as i32;
                    let py = bounds.min.y as i32 + gy as i32;
                    if cov > 0.01 {
                        self.blend_pixel(px, py, cr, cg, cb, ca * cov);
                    }
                });
            }
            cursor_x += adv;
        }
    }

    fn write_premul_bgra(&self, dst: &mut [u8]) {
        for (i, p) in self.pixels.iter().enumerate() {
            let off = i * 4;
            let b = (p[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            let g = (p[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            let r = (p[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            let a = (p[3].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            dst[off] = b;
            dst[off + 1] = g;
            dst[off + 2] = r;
            dst[off + 3] = a;
        }
    }
}

struct DibSurface {
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl DibSurface {
    fn new(width: i32, height: i32) -> Option<Self> {
        unsafe {
            let mem_dc = CreateCompatibleDC(std::ptr::null_mut());
            if mem_dc.is_null() {
                return None;
            }
            let mut bmi: BITMAPINFO = zeroed();
            bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = width;
            bmi.bmiHeader.biHeight = -height; // Top-down DIB
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;

            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(
                mem_dc,
                &bmi,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            );
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(mem_dc);
                return None;
            }
            let old_obj = SelectObject(mem_dc, bitmap);
            Some(Self {
                mem_dc,
                bitmap,
                old_obj,
                bits: bits as *mut u8,
                width,
                height,
            })
        }
    }

    fn slice_mut(&mut self) -> &mut [u8] {
        unsafe {
            std::slice::from_raw_parts_mut(
                self.bits,
                (self.width as usize) * (self.height as usize) * 4,
            )
        }
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem_dc, self.old_obj);
            DeleteObject(self.bitmap);
            DeleteDC(self.mem_dc);
        }
    }
}

struct CachedHudBg {
    key: (usize, usize, u8, bool, bool, u8),
    pixels: Vec<[f32; 4]>,
}

fn hud_dimensions(cfg: &OverlaySettings) -> (usize, usize, f32, f32, f32) {
    let scale = (cfg.font_size / 13.5).clamp(0.8, 1.7);
    let w = (336.0 * scale).round() as usize;
    let pad = (12.0 * scale).round();
    let line_h = (18.0 * scale).round();

    let mut total_h = pad + (22.0 * scale);
    if cfg.show_fps {
        total_h += line_h * 1.15;
    }
    if cfg.show_frametime_graph {
        total_h += 38.0 * scale;
    }
    if cfg.show_gpu_stats {
        total_h += line_h;
    }
    if cfg.show_cpu_ram {
        total_h += line_h;
    }
    total_h += pad * 0.85;
    let h = (total_h.round() as usize).max(52);
    (w, h, scale, pad, line_h)
}

fn build_cached_bg(
    font: &Option<FontArc>,
    cfg: &OverlaySettings,
    fg_state: u8,
) -> CachedHudBg {
    let (w, h, scale, pad, _line_h) = hud_dimensions(cfg);
    let bg_alpha = (cfg.opacity.clamp(0.35, 0.98) * 255.0) as u8;
    let mut c = HudCanvas::new(w, h);

    c.fill_rounded_rect(
        1.0,
        1.0,
        (w - 2) as f32,
        (h - 2) as f32,
        10.0 * scale,
        Rgba::new(7, 9, 14, bg_alpha),
    );
    c.fill_rounded_rect(
        2.0,
        2.0,
        (w - 4) as f32,
        22.0 * scale,
        8.0 * scale,
        Rgba::new(0, 112, 243, (bg_alpha / 7).max(16)),
    );
    c.stroke_rounded_rect(
        1.0,
        1.0,
        (w - 2) as f32,
        (h - 2) as f32,
        10.0 * scale,
        Rgba::new(0, 168, 255, 210),
    );

    let y = pad * 0.75;
    c.draw_text(
        font,
        pad,
        y,
        11.5 * scale,
        Rgba::new(0, 180, 255, 255),
        "KBRIDGE",
    );

    if cfg.show_fg_badge {
        let (badge_txt, badge_bg, badge_fg) = match fg_state {
            2 => (
                "FG: ACTIVE (2x)",
                Rgba::new(0, 168, 255, 65),
                Rgba::new(115, 224, 255, 255),
            ),
            1 => (
                "FG: PAUSED",
                Rgba::new(245, 158, 11, 60),
                Rgba::new(253, 224, 71, 255),
            ),
            _ => (
                "FG: INACTIVE",
                Rgba::new(100, 116, 139, 45),
                Rgba::new(148, 163, 184, 240),
            ),
        };
        let bw = 122.0 * scale;
        let bx = (w as f32) - pad - bw;
        c.fill_rounded_rect(bx, y - 2.0, bw, 16.0 * scale, 5.0 * scale, badge_bg);
        c.stroke_rounded_rect(bx, y - 2.0, bw, 16.0 * scale, 5.0 * scale, badge_fg);
        c.draw_text(font, bx + 7.0 * scale, y, 10.5 * scale, badge_fg, badge_txt);
    }

    if cfg.show_frametime_graph {
        let mut gy = y + 22.0 * scale;
        if cfg.show_fps {
            gy += (18.0 * scale).round() * 1.15;
        }
        let gx = pad;
        let gw = (w as f32) - pad * 2.0;
        let gh = 30.0 * scale;
        c.fill_rounded_rect(gx, gy, gw, gh, 4.0 * scale, Rgba::new(13, 17, 23, 195));
        c.stroke_rounded_rect(gx, gy, gw, gh, 4.0 * scale, Rgba::new(0, 112, 243, 110));
    }

    CachedHudBg {
        key: (
            w,
            h,
            bg_alpha,
            cfg.show_frametime_graph,
            cfg.show_fg_badge,
            fg_state,
        ),
        pixels: c.pixels,
    }
}

fn render_hud_into_canvas_cached(
    font: &Option<FontArc>,
    cfg: &OverlaySettings,
    tel: &TelemetrySnapshot,
    fg: &FrameGenLiveStatus,
    cache: &mut Option<CachedHudBg>,
) -> HudCanvas {
    let (w, h, scale, pad, line_h) = hud_dimensions(cfg);
    let bg_alpha = (cfg.opacity.clamp(0.35, 0.98) * 255.0) as u8;
    let fg_state = if fg.active && !fg.paused {
        2
    } else if fg.active && fg.paused {
        1
    } else {
        0
    };
    let key = (
        w,
        h,
        bg_alpha,
        cfg.show_frametime_graph,
        cfg.show_fg_badge,
        fg_state,
    );

    if cache.as_ref().map_or(true, |b| b.key != key) {
        *cache = Some(build_cached_bg(font, cfg, fg_state));
    }

    let mut c = HudCanvas {
        width: w,
        height: h,
        pixels: cache.as_ref().unwrap().pixels.clone(),
    };

    let f_main = cfg.font_size;
    let f_small = 11.5 * scale;
    let mut y = pad * 0.75 + 22.0 * scale;

    if cfg.show_fps {
        let fps_line = if fg.active && !fg.paused && tel.effective_fps > tel.base_fps + 2.0 {
            format!(
                "FPS {:.0} -> {:.0} ({:.1}ms)",
                tel.base_fps, tel.effective_fps, tel.frametime_ms
            )
        } else {
            format!(
                "FPS {:>4.1} [{}]  {:.1}ms",
                tel.base_fps, tel.fps_source, tel.frametime_ms
            )
        };
        let fps_col = if fg.active && !fg.paused {
            Rgba::new(0, 212, 255, 255)
        } else {
            Rgba::new(235, 245, 255, 255)
        };
        c.draw_text(font, pad, y, f_main, fps_col, &fps_line);
        y += line_h * 1.15;
    }

    if cfg.show_frametime_graph {
        let gx = pad;
        let gy = y;
        let gw = (w as f32) - pad * 2.0;
        let gh = 30.0 * scale;

        let pts = &tel.frametime_history_ms;
        if pts.len() >= 2 {
            let max_ms = pts.iter().copied().fold(34.0f32, f32::max).clamp(20.0, 100.0);
            let n = pts.len();
            for i in 1..n {
                let x0 = gx + 3.0 + ((i - 1) as f32 / (n - 1) as f32) * (gw - 6.0);
                let x1 = gx + 3.0 + (i as f32 / (n - 1) as f32) * (gw - 6.0);
                let y0 = gy + gh - 3.0 - (pts[i - 1] / max_ms).clamp(0.0, 1.0) * (gh - 6.0);
                let y1 = gy + gh - 3.0 - (pts[i] / max_ms).clamp(0.0, 1.0) * (gh - 6.0);
                c.draw_line(x0, y0, x1, y1, Rgba::new(0, 168, 255, 245));
            }
        } else {
            let mid_y = gy + gh * 0.5;
            c.draw_line(gx + 4.0, mid_y, gx + gw - 4.0, mid_y, Rgba::new(0, 168, 255, 140));
        }
        y += 38.0 * scale;
    }

    if cfg.show_gpu_stats {
        let temp_str = tel
            .gpu_temp_c
            .map(|t| format!("{:.0}C", t))
            .unwrap_or_else(|| "--C".to_string());
        let vram_str = if tel.vram_budget_mb > 0 {
            format!("{}/{}M", tel.vram_used_mb, tel.vram_budget_mb)
        } else {
            format!("{}M", tel.vram_used_mb)
        };
        let gpu_line = format!(
            "GPU {:>3.0}% | {} | VRAM {}",
            tel.gpu_usage_pct, temp_str, vram_str
        );
        c.draw_text(
            font,
            pad,
            y,
            f_small,
            Rgba::new(147, 197, 253, 255),
            &gpu_line,
        );
        y += line_h;
    }

    if cfg.show_cpu_ram {
        let used_gb = tel.ram_used_mb as f32 / 1024.0;
        let tot_gb = (tel.ram_total_mb as f32 / 1024.0).max(0.1);
        let cpu_line = format!(
            "CPU {:>3.0}% | RAM {:.1}/{:.1} GB",
            tel.cpu_usage_pct, used_gb, tot_gb
        );
        c.draw_text(
            font,
            pad,
            y,
            f_small,
            Rgba::new(203, 213, 225, 255),
            &cpu_line,
        );
    }

    c
}

#[cfg(test)]
fn render_hud_into_canvas(
    font: &Option<FontArc>,
    cfg: &OverlaySettings,
    tel: &TelemetrySnapshot,
    fg: &FrameGenLiveStatus,
) -> HudCanvas {
    let mut cache = None;
    render_hud_into_canvas_cached(font, cfg, tel, fg, &mut cache)
}

unsafe extern "system" fn rtss_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

pub struct OverlayController {
    running: Arc<AtomicBool>,
    settings: Arc<Mutex<OverlaySettings>>,
    hotkey_changed: Arc<AtomicBool>,
    wake_event: isize,
}

impl OverlayController {
    pub fn start<F>(
        initial_cfg: OverlaySettings,
        telemetry_fn: F,
        fg_status: Arc<Mutex<FrameGenLiveStatus>>,
        on_hotkey_toggle: Arc<dyn Fn(bool) + Send + Sync>,
    ) -> Self
    where
        F: Fn() -> TelemetrySnapshot + Send + Sync + 'static,
    {
        let running = Arc::new(AtomicBool::new(true));
        let settings = Arc::new(Mutex::new(initial_cfg));
        let hotkey_changed = Arc::new(AtomicBool::new(false));
        let wake_event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        let wake_raw = wake_event as isize;

        let run_cl = Arc::clone(&running);
        let cfg_cl = Arc::clone(&settings);
        let hk_cl = Arc::clone(&hotkey_changed);

        thread::Builder::new()
            .name("kbridge-rtss-overlay".to_string())
            .spawn(move || {
                let font = load_overlay_font();
                let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };
                let class_name = to_wide("KBridgeRTSSOverlayV2");
                let wc = WNDCLASSW {
                    style: CS_HREDRAW | CS_VREDRAW,
                    lpfnWndProc: Some(rtss_wnd_proc),
                    hInstance: hinstance,
                    lpszClassName: class_name.as_ptr(),
                    ..unsafe { zeroed() }
                };
                unsafe { RegisterClassW(&wc) };

                let ex_style = WS_EX_TOPMOST
                    | WS_EX_TRANSPARENT
                    | WS_EX_LAYERED
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW;

                let hwnd = unsafe {
                    CreateWindowExW(
                        ex_style,
                        class_name.as_ptr(),
                        to_wide("KBridge RTSS Overlay").as_ptr(),
                        WS_POPUP,
                        16,
                        16,
                        340,
                        160,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        hinstance,
                        std::ptr::null(),
                    )
                };

                if hwnd.is_null() {
                    logger::error("OVERLAY", "CreateWindowExW failed for RTSS overlay.");
                    return;
                }

                unsafe {
                    if SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) == 0 {
                        let _ = SetWindowDisplayAffinity(hwnd, WDA_MONITOR);
                    }
                }

                let mut active_hk = {
                    let s = cfg_cl.lock().map(|g| g.clone()).unwrap_or_default();
                    s.hotkey
                };
                let (mods, vk) = hotkey_params(active_hk);
                unsafe {
                    if RegisterHotKey(hwnd, HOTKEY_ID_TOGGLE, mods, vk) == 0 {
                        logger::warn(
                            "OVERLAY",
                            format!("RegisterHotKey failed for {} (already bound).", active_hk.label()),
                        );
                    } else {
                        logger::info(
                            "OVERLAY",
                            format!("Overlay global hotkey registered: {}", active_hk.label()),
                        );
                    }
                }

                let mut dib: Option<DibSurface> = None;
                let mut bg_cache: Option<CachedHudBg> = None;
                let mut was_visible = false;

                while run_cl.load(Ordering::Relaxed) {
                    unsafe {
                        let mut msg: MSG = zeroed();
                        while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE) != 0 {
                            if msg.message == WM_HOTKEY && msg.wParam as i32 == HOTKEY_ID_TOGGLE {
                                let new_state = if let Ok(mut guard) = cfg_cl.lock() {
                                    guard.enabled = !guard.enabled;
                                    guard.enabled
                                } else {
                                    false
                                };
                                logger::info(
                                    "OVERLAY",
                                    format!(
                                        "Overlay toggled via hotkey -> {}",
                                        if new_state { "ON" } else { "OFF" }
                                    ),
                                );
                                on_hotkey_toggle(new_state);
                            }
                            TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }

                    if hk_cl.swap(false, Ordering::SeqCst) {
                        let next_hk = cfg_cl.lock().map(|g| g.hotkey).unwrap_or(active_hk);
                        if next_hk != active_hk {
                            unsafe {
                                UnregisterHotKey(hwnd, HOTKEY_ID_TOGGLE);
                                let (m, k) = hotkey_params(next_hk);
                                let _ = RegisterHotKey(hwnd, HOTKEY_ID_TOGGLE, m, k);
                            }
                            active_hk = next_hk;
                        }
                    }

                    let cfg = cfg_cl.lock().map(|g| g.clone()).unwrap_or_default();
                    if cfg.enabled {
                        let tel = telemetry_fn();
                        let fg = fg_status.lock().map(|g| g.clone()).unwrap_or_default();
                        let canvas =
                            render_hud_into_canvas_cached(&font, &cfg, &tel, &fg, &mut bg_cache);

                        let cw = canvas.width as i32;
                        let ch = canvas.height as i32;
                        if dib
                            .as_ref()
                            .map_or(true, |d| d.width != cw || d.height != ch)
                        {
                            dib = DibSurface::new(cw, ch);
                        }

                        if let Some(ref mut surface) = dib {
                            canvas.write_premul_bgra(surface.slice_mut());

                            let scr_w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(640);
                            let scr_h = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(480);
                            let margin = 16;
                            let (px, py) = match cfg.position {
                                OverlayCorner::TopLeft => (margin, margin),
                                OverlayCorner::TopRight => (scr_w - cw - margin, margin),
                                OverlayCorner::BottomLeft => (margin, scr_h - ch - margin - 40),
                                OverlayCorner::BottomRight => {
                                    (scr_w - cw - margin, scr_h - ch - margin - 40)
                                }
                            };

                            let pt_dst = POINT { x: px, y: py };
                            let sz = SIZE { cx: cw, cy: ch };
                            let pt_src = POINT { x: 0, y: 0 };
                            let blend = BLENDFUNCTION {
                                BlendOp: AC_SRC_OVER as u8,
                                BlendFlags: 0,
                                SourceConstantAlpha: 255,
                                AlphaFormat: AC_SRC_ALPHA as u8,
                            };

                            unsafe {
                                UpdateLayeredWindow(
                                    hwnd,
                                    std::ptr::null_mut(),
                                    &pt_dst,
                                    &sz,
                                    surface.mem_dc,
                                    &pt_src,
                                    0 as COLORREF,
                                    &blend,
                                    ULW_ALPHA,
                                );
                                if !was_visible {
                                    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                                    was_visible = true;
                                }
                                SetWindowPos(
                                    hwnd,
                                    HWND_TOPMOST,
                                    0,
                                    0,
                                    0,
                                    0,
                                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                                );
                            }
                        }
                    } else if was_visible {
                        unsafe {
                            ShowWindow(hwnd, SW_HIDE);
                        }
                        was_visible = false;
                    }

                    // Sleep efficiently in kernel until hotkey, wake signal, or 500ms refresh
                    let wait_ms = if cfg.enabled { 500 } else { 5_000 };
                    let evt = wake_raw as HANDLE;
                    unsafe {
                        MsgWaitForMultipleObjectsEx(
                            1,
                            &evt,
                            wait_ms,
                            QS_ALLINPUT,
                            MWMO_INPUTAVAILABLE,
                        );
                    }
                }

                unsafe {
                    UnregisterHotKey(hwnd, HOTKEY_ID_TOGGLE);
                    DestroyWindow(hwnd);
                }
            })
            .ok();

        Self {
            running,
            settings,
            hotkey_changed,
            wake_event: wake_raw,
        }
    }

    pub fn update_settings(&self, next: OverlaySettings) {
        if let Ok(mut guard) = self.settings.lock() {
            if guard.hotkey != next.hotkey {
                self.hotkey_changed.store(true, Ordering::SeqCst);
            }
            *guard = next;
        }
        unsafe {
            let _ = SetEvent(self.wake_event as HANDLE);
        }
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        unsafe {
            let _ = SetEvent(self.wake_event as HANDLE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hud_canvas_renders_premultiplied_glass_overlay() {
        let cfg = OverlaySettings::default();
        let mut tel = TelemetrySnapshot::default();
        tel.base_fps = 45.0;
        tel.effective_fps = 90.0;
        tel.frametime_ms = 22.2;
        tel.frametime_history_ms = vec![22.0, 21.8, 22.5, 22.1];
        let mut fg = FrameGenLiveStatus::default();
        fg.active = true;

        let canvas = render_hud_into_canvas(&None, &cfg, &tel, &fg);
        assert!(canvas.width >= 200);
        assert!(canvas.height >= 80);

        let mut bgra = vec![0u8; canvas.width * canvas.height * 4];
        canvas.write_premul_bgra(&mut bgra);
        // Center pixel inside rounded glass card must be non-zero alpha
        let cx = canvas.width / 2;
        let cy = canvas.height / 2;
        let center_alpha = bgra[(cy * canvas.width + cx) * 4 + 3];
        assert!(center_alpha > 100);
    }
}
