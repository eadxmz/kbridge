use crate::browser;
use crate::color;
use crate::config::{
    AppConfig, AppProfile, FrameGenEngine, FrameGenLatency, OverlayCorner, OverlayHotkey,
};
use crate::daemon;
use crate::diagnostics::{
    self, export_diagnostics_report, run_full_diagnostics, FullDiagnosticsReport,
};
use crate::inf_mod;
use crate::ipc::{self, DaemonCommand, DaemonStatus};
use crate::logger;
use crate::os_integration::{
    self, EMBEDDED_ICON_32_RGBA, EMBEDDED_ICON_64_RGBA,
};
use crate::os_tweaks;
use crate::patcher;
use crate::rollback;
use crate::signer;
use crate::tray::{TrayAction, TrayController};
use eframe::egui::{
    self, Align, Color32, Context, FontId, Frame, IconData, Layout, Margin, Pos2, Rect,
    RichText, Rounding, ScrollArea, Sense, Stroke, Ui, Vec2, ViewportCommand,
};
use std::collections::VecDeque;
use std::env;
use std::ffi::c_void;
use std::mem::size_of;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

// --- Liquid Glass Black & Blue Theme Palette ---
const BG_OBSIDIAN: Color32 = Color32::from_rgba_premultiplied(7, 9, 14, 232);
const BG_SIDEBAR: Color32 = Color32::from_rgba_premultiplied(9, 12, 19, 238);
const BG_CARD: Color32 = Color32::from_rgba_premultiplied(13, 17, 25, 212);
const BG_CARD_ALT: Color32 = Color32::from_rgba_premultiplied(16, 22, 34, 224);
const ACCENT_CYAN: Color32 = Color32::from_rgb(0, 168, 255);
const ACCENT_COBALT: Color32 = Color32::from_rgb(0, 112, 243);
const ACCENT_GLOW: Color32 = Color32::from_rgba_premultiplied(0, 168, 255, 76);
const BORDER_GLASS: Color32 = Color32::from_rgba_premultiplied(0, 168, 255, 68);
const BORDER_SUBTLE: Color32 = Color32::from_rgba_premultiplied(148, 163, 184, 34);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(235, 244, 255);
const TEXT_MUTED: Color32 = Color32::from_rgb(138, 155, 180);
const STATUS_OK: Color32 = Color32::from_rgb(34, 211, 153);
const STATUS_WARN: Color32 = Color32::from_rgb(251, 191, 36);
const STATUS_ERR: Color32 = Color32::from_rgb(248, 113, 113);

#[derive(Clone, Copy, PartialEq, Eq)]
enum NavTab {
    Dashboard,
    FrameGenPatcher,
    OverlaySettings,
    DiagnosticsLogs,
    Settings,
}

impl NavTab {
    fn label(self) -> &'static str {
        match self {
            Self::Dashboard => "Dashboard",
            Self::FrameGenPatcher => "Frame Gen & Patcher",
            Self::OverlaySettings => "Overlay Settings",
            Self::DiagnosticsLogs => "Diagnostics / Logs",
            Self::Settings => "Settings",
        }
    }

    fn glyph(self) -> &'static str {
        match self {
            Self::Dashboard => "◈",
            Self::FrameGenPatcher => "⚡",
            Self::OverlaySettings => "▣",
            Self::DiagnosticsLogs => "✦",
            Self::Settings => "⚙",
        }
    }
}

#[repr(C)]
struct AccentPolicy {
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
    animation_id: u32,
}

#[repr(C)]
struct WindowCompositionAttribData {
    attrib: u32,
    pv_data: *mut c_void,
    cb_data: usize,
}

#[link(name = "user32")]
extern "system" {
    fn EnumThreadWindows(
        dwThreadId: u32,
        lpfn: unsafe extern "system" fn(
            windows_sys::Win32::Foundation::HWND,
            windows_sys::Win32::Foundation::LPARAM,
        ) -> i32,
        lParam: windows_sys::Win32::Foundation::LPARAM,
    ) -> i32;
}

unsafe extern "system" fn find_top_window_cb(
    hwnd: windows_sys::Win32::Foundation::HWND,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> i32 {
    if windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd) != 0 {
        let out = lparam as *mut isize;
        *out = hwnd as isize;
        return 0;
    }
    1
}

fn apply_native_liquid_glass_chrome() {
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWCP_ROUND, DWMWA_WINDOW_CORNER_PREFERENCE,
    };
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateIcon, SendMessageW, ICON_BIG, ICON_SMALL, WM_SETICON,
    };

    let mut found: isize = 0;
    unsafe {
        EnumThreadWindows(
            GetCurrentThreadId(),
            find_top_window_cb,
            &mut found as *mut isize as isize,
        );
    }
    if found == 0 {
        return;
    }
    let hwnd_sys = found as HWND;
    let hwnd_win = windows::Win32::Foundation::HWND(found as *mut c_void);

    // Windows 11 rounded corners
    unsafe {
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd_win,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const c_void,
            size_of::<i32>() as u32,
        );
    }

    // Windows 10/11 Acrylic Glass behind frameless obsidian window
    unsafe {
        let user32: Vec<u16> = "user32.dll\0".encode_utf16().collect();
        let h_u32 = LoadLibraryW(user32.as_ptr());
        if !h_u32.is_null() {
            if let Some(proc_ptr) =
                GetProcAddress(h_u32, b"SetWindowCompositionAttribute\0".as_ptr())
            {
                type SetWcaFn =
                    unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> i32;
                let set_wca: SetWcaFn = std::mem::transmute(proc_ptr);
                // ABGR tint: alpha=0xCC, blue=0x0E, green=0x09, red=0x07 (#07090E)
                let mut policy = AccentPolicy {
                    accent_state: 4, // ACCENT_ENABLE_ACRYLICBLURBEHIND
                    accent_flags: 2,
                    gradient_color: 0xCC0E_0907,
                    animation_id: 0,
                };
                let mut data = WindowCompositionAttribData {
                    attrib: 19, // WCA_ACCENT_POLICY
                    pv_data: &mut policy as *mut _ as *mut c_void,
                    cb_data: size_of::<AccentPolicy>(),
                };
                let _ = set_wca(hwnd_sys, &mut data);
            }
        }
    }

    // Bind embedded Liquid Glass icon to window taskbar/titlebar
    let w = 32usize;
    let h = 32usize;
    if EMBEDDED_ICON_32_RGBA.len() == w * h * 4 {
        let mut xor_bgra = vec![0u8; w * h * 4];
        let mut and_mask = vec![0u8; (w / 8) * h];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                let r = EMBEDDED_ICON_32_RGBA[i];
                let g = EMBEDDED_ICON_32_RGBA[i + 1];
                let b = EMBEDDED_ICON_32_RGBA[i + 2];
                let a = EMBEDDED_ICON_32_RGBA[i + 3];
                xor_bgra[i] = b;
                xor_bgra[i + 1] = g;
                xor_bgra[i + 2] = r;
                xor_bgra[i + 3] = a;
                if a < 16 {
                    and_mask[y * (w / 8) + (x / 8)] |= 0x80 >> (x % 8);
                }
            }
        }
        unsafe {
            let hmod = GetModuleHandleW(std::ptr::null());
            let hicon = CreateIcon(
                hmod,
                32,
                32,
                1,
                32,
                and_mask.as_ptr(),
                xor_bgra.as_ptr(),
            );
            if !hicon.is_null() {
                SendMessageW(hwnd_sys, WM_SETICON, ICON_BIG as usize, hicon as isize);
                SendMessageW(hwnd_sys, WM_SETICON, ICON_SMALL as usize, hicon as isize);
            }
        }
    }
}

fn load_egui_icon() -> IconData {
    IconData {
        rgba: EMBEDDED_ICON_64_RGBA.to_vec(),
        width: 64,
        height: 64,
    }
}

struct KBridgeApp {
    tab: NavTab,
    cfg: AppConfig,
    gpu_label: String,
    is_haswell: bool,
    status: Option<DaemonStatus>,
    diag: FullDiagnosticsReport,
    driver_input_dir: String,
    driver_out_dir: String,
    new_profile_exe: String,
    new_profile_name: String,
    create_desktop_lnk: bool,
    toast: Option<(String, bool, Instant)>,
    busy_task: Arc<Mutex<Option<String>>>,
    task_result: Arc<Mutex<Option<(String, bool)>>>,
    live_status_rx: Arc<Mutex<Option<DaemonStatus>>>,
    window_visible: Arc<Mutex<bool>>,
    tray_queue: Arc<Mutex<VecDeque<TrayAction>>>,
    _tray: TrayController,
    chrome_applied: bool,
    brand_tex: Option<egui::TextureHandle>,
    last_diag_refresh: Instant,
    log_filter: String,
}

impl KBridgeApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        Self::configure_style(&cc.egui_ctx);

        let cfg = AppConfig::load_or_init();
        let (_, is_haswell) = os_tweaks::detect_active_intel_gpu_class_key();
        let gpu_label = if is_haswell {
            "Intel HD 4400 Family (Gen 7.5 — Offload Ready)".to_string()
        } else {
            "Intel HD Graphics (Ironlake / Integrated)".to_string()
        };

        let window_visible = Arc::new(Mutex::new(!cfg.ui.start_minimized));
        let tray_queue = Arc::new(Mutex::new(VecDeque::new()));
        let queue_cl = Arc::clone(&tray_queue);
        let ctx_tray = cc.egui_ctx.clone();

        let tray = TrayController::start(move |act| {
            if let Ok(mut q) = queue_cl.lock() {
                q.push_back(act);
            }
            ctx_tray.request_repaint();
        });

        // Auto-start headless daemon if not already running and configured
        if !ipc::is_daemon_running() {
            if let Ok(exe) = env::current_exe() {
                let _ = os_integration::spawn_background_daemon(&exe, &cfg, true);
            }
        }

        let live_status_rx = Arc::new(Mutex::new(None));
        let status_cl = Arc::clone(&live_status_rx);
        let vis_cl = Arc::clone(&window_visible);
        let ctx_poller = cc.egui_ctx.clone();

        // Background non-blocking IPC status poller (pauses automatically when minimized to tray)
        thread::Builder::new()
            .name("kbridge-ui-poller".to_string())
            .spawn(move || loop {
                let visible = vis_cl.lock().map(|g| *g).unwrap_or(true);
                if visible {
                    let st = ipc::query_daemon_status();
                    if let Ok(mut g) = status_cl.lock() {
                        *g = st;
                    }
                    ctx_poller.request_repaint();
                    thread::sleep(Duration::from_millis(500));
                } else {
                    thread::sleep(Duration::from_millis(900));
                }
            })
            .ok();

        let diag = diagnostics::run_full_diagnostics();

        let brand_tex = if EMBEDDED_ICON_64_RGBA.len() == 64 * 64 * 4 {
            let img = egui::ColorImage::from_rgba_unmultiplied([64, 64], EMBEDDED_ICON_64_RGBA);
            Some(
                cc.egui_ctx
                    .load_texture("kbridge_brand", img, egui::TextureOptions::LINEAR),
            )
        } else {
            None
        };

        Self {
            tab: NavTab::Dashboard,
            cfg,
            gpu_label,
            is_haswell,
            status: None,
            diag,
            driver_input_dir: r".\win64_1540".to_string(),
            driver_out_dir: r".\patched_driver".to_string(),
            new_profile_exe: String::new(),
            new_profile_name: String::new(),
            create_desktop_lnk: false,
            toast: None,
            busy_task: Arc::new(Mutex::new(None)),
            task_result: Arc::new(Mutex::new(None)),
            live_status_rx,
            window_visible,
            tray_queue,
            _tray: tray,
            chrome_applied: false,
            brand_tex,
            last_diag_refresh: Instant::now(),
            log_filter: String::new(),
        }
    }

    fn configure_style(ctx: &Context) {
        let mut style = (*ctx.style()).clone();
        style.visuals = egui::Visuals::dark();
        style.visuals.window_fill = BG_OBSIDIAN;
        style.visuals.panel_fill = Color32::TRANSPARENT;
        style.visuals.extreme_bg_color = Color32::from_rgba_premultiplied(5, 7, 11, 220);
        style.visuals.widgets.noninteractive.bg_fill = BG_CARD;
        style.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
        style.visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
        style.visuals.widgets.inactive.bg_fill = Color32::from_rgba_premultiplied(18, 25, 38, 210);
        style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_GLASS);
        style.visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
        style.visuals.widgets.hovered.bg_fill = Color32::from_rgba_premultiplied(0, 112, 243, 60);
        style.visuals.widgets.hovered.bg_stroke = Stroke::new(1.2_f32, ACCENT_CYAN);
        style.visuals.widgets.active.bg_fill = Color32::from_rgba_premultiplied(0, 168, 255, 85);
        style.visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, ACCENT_CYAN);
        style.visuals.selection.bg_fill = Color32::from_rgba_premultiplied(0, 140, 255, 110);
        style.visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT_CYAN);

        let r = Rounding::same(10.0);
        style.visuals.widgets.noninteractive.rounding = r;
        style.visuals.widgets.inactive.rounding = Rounding::same(8.0);
        style.visuals.widgets.hovered.rounding = Rounding::same(8.0);
        style.visuals.widgets.active.rounding = Rounding::same(8.0);
        style.spacing.item_spacing = Vec2::new(10.0, 10.0);
        style.spacing.button_padding = Vec2::new(14.0, 8.0);
        ctx.set_style(style);
    }

    fn show_toast(&mut self, msg: impl Into<String>, ok: bool) {
        self.toast = Some((msg.into(), ok, Instant::now()));
    }

    fn save_and_sync_daemon(&mut self) {
        if let Err(e) = self.cfg.save() {
            self.show_toast(format!("Failed saving config: {}", e), false);
            return;
        }
        let _ = ipc::send_command(&DaemonCommand::ReloadConfig);
    }

    fn run_bg_job<F>(&mut self, label: &str, job: F)
    where
        F: FnOnce() -> anyhow::Result<String> + Send + 'static,
    {
        if self.busy_task.lock().map(|g| g.is_some()).unwrap_or(false) {
            self.show_toast("Another task is currently running...", false);
            return;
        }
        if let Ok(mut b) = self.busy_task.lock() {
            *b = Some(label.to_string());
        }
        let busy_cl = Arc::clone(&self.busy_task);
        let res_cl = Arc::clone(&self.task_result);
        thread::spawn(move || {
            let outcome = match job() {
                Ok(msg) => (msg, true),
                Err(e) => (e.to_string(), false),
            };
            if let Ok(mut r) = res_cl.lock() {
                *r = Some(outcome);
            }
            if let Ok(mut b) = busy_cl.lock() {
                *b = None;
            }
        });
    }

    fn process_tray_actions(&mut self, ctx: &Context) {
        let actions: Vec<TrayAction> = if let Ok(mut q) = self.tray_queue.lock() {
            q.drain(..).collect()
        } else {
            Vec::new()
        };
        for act in actions {
            match act {
                TrayAction::OpenUi => {
                    if let Ok(mut v) = self.window_visible.lock() {
                        *v = true;
                    }
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                TrayAction::ToggleOverlay => {
                    self.cfg.overlay.enabled = !self.cfg.overlay.enabled;
                    self.save_and_sync_daemon();
                }
                TrayAction::ToggleFrameGen => {
                    let fg_on = self
                        .status
                        .as_ref()
                        .map(|s| s.framegen.active)
                        .unwrap_or(false);
                    if fg_on {
                        let _ = ipc::send_command(&DaemonCommand::StopFrameGen);
                    } else {
                        let _ = ipc::send_command(&DaemonCommand::StartFrameGen {
                            engine: self.cfg.framegen.engine,
                            latency: self.cfg.framegen.latency,
                        });
                    }
                }
                TrayAction::RestartDaemon => {
                    if let Ok(exe) = env::current_exe() {
                        let _ = os_integration::spawn_background_daemon(&exe, &self.cfg, true);
                        self.show_toast("Daemon restarted.", true);
                    }
                }
                TrayAction::ExitApp => {
                    let _ = ipc::send_command(&DaemonCommand::Shutdown);
                    self._tray.stop();
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    std::process::exit(0);
                }
            }
        }
    }

    fn glass_card(ui: &mut Ui, accent: bool, add_contents: impl FnOnce(&mut Ui)) {
        let frame = Frame::none()
            .fill(if accent { BG_CARD_ALT } else { BG_CARD })
            .stroke(Stroke::new(
                1.0_f32,
                if accent { BORDER_GLASS } else { BORDER_SUBTLE },
            ))
            .rounding(Rounding::same(12.0))
            .inner_margin(Margin::same(16.0));
        frame.show(ui, |ui| {
            // Paint subtle top liquid-glass highlight sheen across card interior
            let rect = ui.max_rect();
            let top_bar = Rect::from_min_max(
                Pos2::new(rect.left() + 8.0, rect.top() - 14.0),
                Pos2::new(rect.right() - 8.0, rect.top() - 12.0),
            );
            ui.painter().line_segment(
                [top_bar.left_center(), top_bar.right_center()],
                Stroke::new(
                    1.0_f32,
                    Color32::from_rgba_premultiplied(
                        0,
                        168,
                        255,
                        if accent { 95 } else { 32 },
                    ),
                ),
            );
            add_contents(ui);
        });
    }

    fn liquid_toggle(ui: &mut Ui, id_salt: &str, value: &mut bool) -> bool {
        let desired_size = Vec2::new(46.0, 24.0);
        let (rect, response) = ui.allocate_exact_size(desired_size, Sense::click());
        let changed = response.clicked();
        if changed {
            *value = !*value;
        }
        let t = ui.ctx().animate_bool(ui.make_persistent_id(id_salt), *value);

        let painter = ui.painter();
        let bg = if *value {
            Color32::from_rgba_premultiplied(0, 140, 255, 195)
        } else {
            Color32::from_rgba_premultiplied(30, 41, 59, 200)
        };
        let border = if *value { ACCENT_CYAN } else { BORDER_SUBTLE };

        painter.rect(rect, Rounding::same(12.0), bg, Stroke::new(1.0_f32, border));
        let knob_x = egui::lerp((rect.left() + 12.0)..=(rect.right() - 12.0), t);
        let center = Pos2::new(knob_x, rect.center().y);
        if *value {
            painter.circle_filled(center, 11.0, ACCENT_GLOW);
        }
        painter.circle_filled(center, 8.5, Color32::WHITE);
        changed
    }

    fn primary_button(ui: &mut Ui, label: &str) -> bool {
        let btn = egui::Button::new(RichText::new(label).color(Color32::WHITE).strong())
            .fill(ACCENT_COBALT)
            .stroke(Stroke::new(1.0_f32, ACCENT_CYAN))
            .rounding(Rounding::same(8.0));
        ui.add(btn).clicked()
    }

    fn draw_titlebar(&mut self, ctx: &Context, ui: &mut Ui) {
        let bar_rect = ui.max_rect();
        let resp = ui.allocate_rect(
            Rect::from_min_size(bar_rect.min, Vec2::new(bar_rect.width() - 100.0, 42.0)),
            Sense::drag(),
        );
        if resp.drag_started() {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }

        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(bar_rect), |ui| {
            ui.horizontal_centered(|ui| {
                ui.add_space(14.0);
                if let Some(ref tex) = self.brand_tex {
                    ui.image((tex.id(), Vec2::new(22.0, 22.0)));
                }
                ui.add_space(4.0);
                ui.label(
                    RichText::new("KBRIDGE")
                        .size(15.0)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.label(
                    RichText::new("v2.0 LIQUID GLASS")
                        .size(11.0)
                        .color(ACCENT_CYAN),
                );

                ui.add_space(12.0);
                let (d_txt, d_col) = if self.status.as_ref().map(|s| s.running).unwrap_or(false) {
                    ("● DAEMON ONLINE", STATUS_OK)
                } else {
                    ("○ DAEMON OFFLINE", STATUS_WARN)
                };
                Frame::none()
                    .fill(Color32::from_rgba_premultiplied(15, 23, 38, 200))
                    .stroke(Stroke::new(1.0_f32, d_col))
                    .rounding(Rounding::same(12.0))
                    .inner_margin(Margin::symmetric(10.0, 3.0))
                    .show(ui, |ui| {
                        ui.label(RichText::new(d_txt).size(10.5).strong().color(d_col));
                    });

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(10.0);
                    if ui
                        .add(
                            egui::Button::new(RichText::new("×").size(16.0).color(TEXT_PRIMARY))
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::NONE),
                        )
                        .on_hover_text(if self.cfg.ui.minimize_to_tray {
                            "Minimize to System Tray"
                        } else {
                            "Exit KBridge"
                        })
                        .clicked()
                    {
                        if self.cfg.ui.minimize_to_tray {
                            if let Ok(mut v) = self.window_visible.lock() {
                                *v = false;
                            }
                            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
                        } else {
                            self._tray.stop();
                            ctx.send_viewport_cmd(ViewportCommand::Close);
                        }
                    }

                    if ui
                        .add(
                            egui::Button::new(RichText::new("—").size(14.0).color(TEXT_MUTED))
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::NONE),
                        )
                        .clicked()
                    {
                        ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                    }
                });
            });
        });
    }

    fn draw_sidebar(&mut self, ui: &mut Ui) {
        let tabs = [
            NavTab::Dashboard,
            NavTab::FrameGenPatcher,
            NavTab::OverlaySettings,
            NavTab::DiagnosticsLogs,
            NavTab::Settings,
        ];

        ui.vertical(|ui| {
            ui.add_space(6.0);
            for t in tabs {
                let selected = self.tab == t;
                let fill = if selected {
                    Color32::from_rgba_premultiplied(0, 128, 255, 45)
                } else {
                    Color32::TRANSPARENT
                };
                let stroke = if selected {
                    Stroke::new(1.0_f32, ACCENT_CYAN)
                } else {
                    Stroke::NONE
                };
                let text_col = if selected { TEXT_PRIMARY } else { TEXT_MUTED };

                let btn = egui::Button::new(
                    RichText::new(format!("{}  {}", t.glyph(), t.label()))
                        .size(13.5)
                        .color(text_col),
                )
                .min_size(Vec2::new(204.0, 38.0))
                .fill(fill)
                .stroke(stroke)
                .rounding(Rounding::same(9.0));

                if ui.add(btn).clicked() {
                    self.tab = t;
                    if t == NavTab::DiagnosticsLogs {
                        self.diag = run_full_diagnostics();
                    }
                }
            }

            ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                ui.add_space(8.0);
                Self::glass_card(ui, false, |ui| {
                    ui.set_width(172.0);
                    ui.label(
                        RichText::new("ACTIVE ADAPTER")
                            .size(10.0)
                            .color(ACCENT_CYAN)
                            .strong(),
                    );
                    ui.label(RichText::new(&self.gpu_label).size(11.5).color(TEXT_MUTED));
                });
            });
        });
    }

    fn draw_dashboard(&mut self, ui: &mut Ui) {
        let st = self.status.clone().unwrap_or_default();
        let fg_active = st.framegen.active && !st.framegen.paused;
        let ov_active = st.overlay_enabled;

        // Top quick-toggle glass grid
        ui.columns(4, |cols| {
            Self::glass_card(&mut cols[0], fg_active, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new("FRAME GEN (2X)").size(11.0).color(ACCENT_CYAN));
                        ui.label(
                            RichText::new(if fg_active { "ACTIVE" } else { "INACTIVE" })
                                .size(15.0)
                                .strong()
                                .color(if fg_active { STATUS_OK } else { TEXT_MUTED }),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let mut v = fg_active;
                        if Self::liquid_toggle(ui, "dash_fg", &mut v) {
                            if v {
                                let _ = ipc::send_command(&DaemonCommand::StartFrameGen {
                                    engine: self.cfg.framegen.engine,
                                    latency: self.cfg.framegen.latency,
                                });
                            } else {
                                let _ = ipc::send_command(&DaemonCommand::StopFrameGen);
                            }
                        }
                    });
                });
            });

            Self::glass_card(&mut cols[1], ov_active, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new("RTSS OVERLAY").size(11.0).color(ACCENT_CYAN));
                        ui.label(
                            RichText::new(if ov_active { "VISIBLE" } else { "HIDDEN" })
                                .size(15.0)
                                .strong()
                                .color(if ov_active { TEXT_PRIMARY } else { TEXT_MUTED }),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let mut v = self.cfg.overlay.enabled;
                        if Self::liquid_toggle(ui, "dash_ov", &mut v) {
                            self.cfg.overlay.enabled = v;
                            self.save_and_sync_daemon();
                        }
                    });
                });
            });

            Self::glass_card(&mut cols[2], st.running, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new("DAEMON GUARD").size(11.0).color(ACCENT_CYAN));
                        ui.label(
                            RichText::new(if st.running {
                                format!("PID {} ({:.2}% CPU)", st.pid, st.daemon_cpu_pct)
                            } else {
                                "STOPPED".to_string()
                            })
                            .size(13.5)
                            .strong()
                            .color(if st.running { STATUS_OK } else { STATUS_WARN }),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let mut v = st.running;
                        if Self::liquid_toggle(ui, "dash_dm", &mut v) {
                            if v {
                                if let Ok(exe) = env::current_exe() {
                                    let _ = os_integration::spawn_background_daemon(
                                        &exe, &self.cfg, true,
                                    );
                                }
                            } else {
                                let _ = ipc::send_command(&DaemonCommand::Shutdown);
                            }
                        }
                    });
                });
            });

            Self::glass_card(&mut cols[3], self.cfg.daemon.auto_start, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new("AUTO-START").size(11.0).color(ACCENT_CYAN));
                        ui.label(
                            RichText::new(if self.cfg.daemon.auto_start {
                                format!("LAZY ({}s)", self.cfg.daemon.startup_delay_secs)
                            } else {
                                "MANUAL".to_string()
                            })
                            .size(14.0)
                            .strong(),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let mut v = self.cfg.daemon.auto_start;
                        if Self::liquid_toggle(ui, "dash_auto", &mut v) {
                            self.cfg.daemon.auto_start = v;
                            if v {
                                if let Ok(exe) = env::current_exe() {
                                    let _ = os_integration::register_lazy_startup_task(
                                        &exe, &self.cfg,
                                    );
                                }
                            } else {
                                os_integration::unregister_startup_task();
                            }
                            self.save_and_sync_daemon();
                        }
                    });
                });
            });
        });

        ui.add_space(6.0);

        // Telemetry overview cards
        let tel = &st.telemetry;
        ui.columns(3, |cols| {
            Self::glass_card(&mut cols[0], true, |ui| {
                ui.label(RichText::new("FRAME PACING").size(11.0).color(ACCENT_CYAN));
                if fg_active {
                    ui.label(
                        RichText::new(format!(
                            "{:.1} -> {:.1} FPS",
                            tel.base_fps, tel.effective_fps
                        ))
                        .size(22.0)
                        .strong()
                        .color(ACCENT_CYAN),
                    );
                } else {
                    ui.label(
                        RichText::new(format!("{:.1} FPS", tel.base_fps))
                            .size(22.0)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                }
                ui.label(
                    RichText::new(format!(
                        "Frametime: {:.1} ms | 1% Low: {:.1} FPS | Source: {}",
                        tel.frametime_ms, tel.one_percent_low_fps, tel.fps_source
                    ))
                    .size(11.5)
                    .color(TEXT_MUTED),
                );
            });

            Self::glass_card(&mut cols[1], false, |ui| {
                ui.label(RichText::new("GPU & VRAM").size(11.0).color(ACCENT_CYAN));
                let temp_txt = tel
                    .gpu_temp_c
                    .map(|t| format!("{:.0}°C", t))
                    .unwrap_or_else(|| "N/A".to_string());
                ui.label(
                    RichText::new(format!("{:.0}%  |  {}", tel.gpu_usage_pct, temp_txt))
                        .size(22.0)
                        .strong(),
                );
                ui.label(
                    RichText::new(format!(
                        "VRAM: {} / {} MB",
                        tel.vram_used_mb, tel.vram_budget_mb
                    ))
                    .size(11.5)
                    .color(TEXT_MUTED),
                );
            });

            Self::glass_card(&mut cols[2], false, |ui| {
                ui.label(RichText::new("CPU & SYSTEM RAM").size(11.0).color(ACCENT_CYAN));
                ui.label(
                    RichText::new(format!("{:.0}% CPU", tel.cpu_usage_pct))
                        .size(22.0)
                        .strong(),
                );
                ui.label(
                    RichText::new(format!(
                        "RAM: {:.1} / {:.1} GB | Hooked: {}",
                        tel.ram_used_mb as f32 / 1024.0,
                        tel.ram_total_mb as f32 / 1024.0,
                        if st.hooked_process.is_empty() {
                            "Idle Desktop"
                        } else {
                            &st.hooked_process
                        }
                    ))
                    .size(11.5)
                    .color(TEXT_MUTED),
                );
            });
        });

        ui.add_space(6.0);

        // Live Frametime Waveform Graph + Quick GPU Power Profiles
        Self::glass_card(ui, false, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("LIVE FRAMETIME TELEMETRY (ms)")
                        .size(11.5)
                        .strong()
                        .color(ACCENT_CYAN),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some(ref p) = st.active_profile {
                        ui.label(RichText::new(format!("Profile: {}", p)).color(STATUS_OK));
                    }
                });
            });

            let desired = Vec2::new(ui.available_width(), 96.0);
            let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());
            let painter = ui.painter();
            painter.rect(
                rect,
                Rounding::same(8.0),
                Color32::from_rgba_premultiplied(7, 10, 16, 220),
                Stroke::new(1.0_f32, BORDER_SUBTLE),
            );

            // 16.6ms (60fps) reference dashed guide
            let y60 = rect.bottom() - (16.67 / 50.0) * rect.height();
            painter.line_segment(
                [Pos2::new(rect.left() + 6.0, y60), Pos2::new(rect.right() - 6.0, y60)],
                Stroke::new(1.0_f32, Color32::from_rgba_premultiplied(34, 211, 153, 55)),
            );

            if tel.frametime_history_ms.len() >= 2 {
                let n = tel.frametime_history_ms.len();
                let max_ms = tel
                    .frametime_history_ms
                    .iter()
                    .copied()
                    .fold(35.0f32, f32::max)
                    .clamp(25.0, 90.0);
                let mut pts = Vec::with_capacity(n);
                for (i, &ft) in tel.frametime_history_ms.iter().enumerate() {
                    let x = rect.left() + 8.0 + (i as f32 / (n - 1) as f32) * (rect.width() - 16.0);
                    let y = rect.bottom()
                        - 6.0
                        - (ft / max_ms).clamp(0.0, 1.0) * (rect.height() - 12.0);
                    pts.push(Pos2::new(x, y));
                }
                painter.add(egui::Shape::line(pts, Stroke::new(2.0_f32, ACCENT_CYAN)));
            }
        });

        ui.add_space(6.0);

        Self::glass_card(ui, false, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Quick Power & System Controls:").strong());
                if Self::primary_button(ui, "GPU OVERDRIVE (RP0 Max)") {
                    self.cfg.ui.gpu_overdrive = true;
                    self.save_and_sync_daemon();
                    let _ = ipc::send_command(&DaemonCommand::SwitchGpuProfile { overdrive: true });
                    self.show_toast("Switched live GPU profile to OVERDRIVE.", true);
                }
                if ui.button("GPU ECO (Battery/Cool)").clicked() {
                    self.cfg.ui.gpu_overdrive = false;
                    self.save_and_sync_daemon();
                    let _ = ipc::send_command(&DaemonCommand::SwitchGpuProfile { overdrive: false });
                    self.show_toast("Switched live GPU profile to ECO.", true);
                }
                if ui.button("Verify Frame Gen & Integrity").clicked() {
                    self.diag = run_full_diagnostics();
                    self.tab = NavTab::DiagnosticsLogs;
                }
            });
        });
    }

    fn draw_framegen_patcher(&mut self, ui: &mut Ui) {
        let st = self.status.clone().unwrap_or_default();
        let fg = &st.framegen;

        Self::glass_card(ui, true, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("ZEROLAG-X DUAL-GPU FRAME GENERATION")
                        .size(13.0)
                        .strong()
                        .color(ACCENT_CYAN),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if fg.active {
                        if ui.button("Stop Frame Gen").clicked() {
                            let _ = ipc::send_command(&DaemonCommand::StopFrameGen);
                        }
                    } else if Self::primary_button(ui, "Launch Frame Gen") {
                        self.save_and_sync_daemon();
                        let _ = ipc::send_command(&DaemonCommand::StartFrameGen {
                            engine: self.cfg.framegen.engine,
                            latency: self.cfg.framegen.latency,
                        });
                    }
                });
            });

            ui.horizontal(|ui| {
                ui.label("Optical Flow Engine:");
                for eng in [
                    FrameGenEngine::PyramidOpticalFlow,
                    FrameGenEngine::UltraLiteLucasKanade,
                    FrameGenEngine::AdaptiveVideoSmoother,
                ] {
                    if ui
                        .selectable_label(self.cfg.framegen.engine == eng, eng.label())
                        .clicked()
                    {
                        self.cfg.framegen.engine = eng;
                        self.save_and_sync_daemon();
                    }
                }
            });

            ui.horizontal(|ui| {
                ui.label("Latency Technique:");
                for lat in [
                    FrameGenLatency::ZeroLagExtrapolation,
                    FrameGenLatency::ClassicInterpolation,
                ] {
                    if ui
                        .selectable_label(self.cfg.framegen.latency == lat, lat.label())
                        .clicked()
                    {
                        self.cfg.framegen.latency = lat;
                        self.save_and_sync_daemon();
                    }
                }
            });

            ui.horizontal(|ui| {
                if ui
                    .checkbox(
                        &mut self.cfg.framegen.prefer_hd4400_offload,
                        "Prefer Intel HD 4400 Dual-GPU Offload",
                    )
                    .changed()
                {
                    self.save_and_sync_daemon();
                }
                if ui
                    .checkbox(
                        &mut self.cfg.framegen.allow_primary_gpu_fallback,
                        "Allow Primary GPU Fallback",
                    )
                    .changed()
                {
                    self.save_and_sync_daemon();
                }
                if ui
                    .checkbox(
                        &mut self.cfg.framegen.debug_split_line,
                        "Split-Line Verification Guide",
                    )
                    .changed()
                {
                    self.save_and_sync_daemon();
                }
            });

            // Live pipeline verification strip
            Frame::none()
                .fill(Color32::from_rgba_premultiplied(8, 12, 20, 220))
                .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                .rounding(Rounding::same(8.0))
                .inner_margin(Margin::same(10.0))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(if fg.active {
                                format!(
                                    "LIVE: {} | {} | Base {:.1} FPS -> Effective {:.1} FPS | Synth {:.2}ms | Captured {} | Synthetic {} | Dropped {}",
                                    fg.adapter_name,
                                    fg.offload_mode,
                                    fg.base_fps,
                                    fg.effective_fps,
                                    fg.avg_synth_ms,
                                    fg.captured_frames,
                                    fg.synthetic_frames,
                                    fg.dropped_frames
                                )
                            } else {
                                "Pipeline idle. Press Launch Frame Gen (Borderless Windowed game/video recommended). Hotkeys: Ctrl+Alt+F (Pause) | Ctrl+Alt+Q (Stop)."
                                    .to_string()
                            })
                            .size(11.5)
                            .color(if fg.active { STATUS_OK } else { TEXT_MUTED }),
                        );
                    });
                    if let Some(ref err) = fg.last_error {
                        ui.label(
                            RichText::new(format!("Actionable Error: {}", err))
                                .size(11.5)
                                .color(STATUS_ERR),
                        );
                    }
                });
        });

        ui.add_space(6.0);

        ui.columns(2, |cols| {
            // Driver Patcher & OS Tweaks
            Self::glass_card(&mut cols[0], false, |ui| {
                ui.label(
                    RichText::new("DRIVER PATCHER & SYSTEM TWEAKS")
                        .size(12.5)
                        .strong()
                        .color(ACCENT_CYAN),
                );
                ui.horizontal(|ui| {
                    ui.label("Extracted Driver:");
                    ui.text_edit_singleline(&mut self.driver_input_dir);
                });
                ui.horizontal(|ui| {
                    ui.label("Output Folder:");
                    ui.text_edit_singleline(&mut self.driver_out_dir);
                });
                ui.checkbox(
                    &mut self.cfg.ui.keep_intel_ui_on_patch,
                    "Keep Intel Control Panel UI (GfxUI)",
                );
                ui.horizontal(|ui| {
                    if Self::primary_button(ui, "Patch, Sign & Install") {
                        let inp = PathBuf::from(self.driver_input_dir.trim());
                        let out = PathBuf::from(self.driver_out_dir.trim());
                        let keep_ui = self.cfg.ui.keep_intel_ui_on_patch;
                        self.run_bg_job("Patching & Installing Driver...", move || {
                            let pkg = patcher::strip_driver_package(&inp, &out, keep_ui)?;
                            inf_mod::patch_inf_for_win10_11(
                                &pkg.inf_path,
                                &out,
                                keep_ui,
                                pkg.is_haswell,
                            )?;
                            signer::sign_and_install_driver(
                                &out,
                                pkg.orig_whql_cat.as_deref(),
                                false,
                                true,
                            )?;
                            color::disable_windows_color_conflicts();
                            Ok(format!("Driver patched & installed from {}", out.display()))
                        });
                    }
                    if ui.button("Patch & Sign Only").clicked() {
                        let inp = PathBuf::from(self.driver_input_dir.trim());
                        let out = PathBuf::from(self.driver_out_dir.trim());
                        let keep_ui = self.cfg.ui.keep_intel_ui_on_patch;
                        self.run_bg_job("Patching & Signing Package...", move || {
                            let pkg = patcher::strip_driver_package(&inp, &out, keep_ui)?;
                            inf_mod::patch_inf_for_win10_11(
                                &pkg.inf_path,
                                &out,
                                keep_ui,
                                pkg.is_haswell,
                            )?;
                            signer::sign_and_install_driver(
                                &out,
                                pkg.orig_whql_cat.as_deref(),
                                false,
                                false,
                            )?;
                            Ok(format!("Exported signed driver to {}", out.display()))
                        });
                    }
                });

                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Apply Max Win10/11 OS Tweaks").clicked() {
                        self.run_bg_job("Applying Kernel/MMCSS/Power Tweaks...", move || {
                            color::disable_windows_color_conflicts();
                            os_tweaks::apply_live_gpu_registry_flags(true)?;
                            os_tweaks::apply_win10_11_os_tweaks()?;
                            Ok("Applied Max OS, MMCSS, IRQ & GPU registry tweaks.".into())
                        });
                    }
                    if ui.button("Firefox 1440p60 Profile").clicked() {
                        let hw = self.is_haswell;
                        match browser::apply_firefox_1440p60_tweaks(hw) {
                            Ok(()) => self.show_toast("Updated Firefox user.js profile(s).", true),
                            Err(e) => self.show_toast(e.to_string(), false),
                        }
                    }
                });
            });

            // Color LUT & Resolution + Per-Game Profiles
            Self::glass_card(&mut cols[1], false, |ui| {
                ui.label(
                    RichText::new("COLOR LUT & PER-GAME PROFILES")
                        .size(12.5)
                        .strong()
                        .color(ACCENT_CYAN),
                );
                let mut color_changed = false;
                color_changed |= ui
                    .add(egui::Slider::new(&mut self.cfg.color.gamma, 0.70..=1.60).text("Gamma"))
                    .changed();
                color_changed |= ui
                    .add(
                        egui::Slider::new(&mut self.cfg.color.contrast, 0.75..=1.40)
                            .text("Contrast"),
                    )
                    .changed();
                color_changed |= ui
                    .add(
                        egui::Slider::new(&mut self.cfg.color.brightness, -0.25..=0.25)
                            .text("Brightness"),
                    )
                    .changed();
                if color_changed {
                    color::apply_gamma_ramp_force(&self.cfg.color);
                    self.save_and_sync_daemon();
                }

                ui.horizontal_wrapped(|ui| {
                    for (lbl, w, h) in [
                        ("1366x768", 1366, 768),
                        ("1920x1080", 1920, 1080),
                        ("1024x576", 1024, 576),
                        ("960x540", 960, 540),
                    ] {
                        if ui.button(lbl).clicked() {
                            if daemon::set_display_resolution_or_reset(Some(w), Some(h)) {
                                color::apply_gamma_ramp_force(&self.cfg.color);
                                self.show_toast(format!("Applied {}x{}", w, h), true);
                            } else {
                                self.show_toast(
                                    format!("Adapter rejected {}x{}", w, h),
                                    false,
                                );
                            }
                        }
                    }
                });

                ui.separator();
                ui.label(RichText::new("Per-Game / Per-App Profiles").strong());
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.new_profile_exe)
                            .desired_width(120.0)
                            .hint_text("game.exe"),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.new_profile_name)
                            .desired_width(130.0)
                            .hint_text("Profile Name"),
                    );
                    if ui.button("+ Add").clicked() && !self.new_profile_exe.trim().is_empty() {
                        let exe = self.new_profile_exe.trim().to_ascii_lowercase();
                        let name = if self.new_profile_name.trim().is_empty() {
                            exe.clone()
                        } else {
                            self.new_profile_name.trim().to_string()
                        };
                        self.cfg.profiles.push(AppProfile {
                            exe_name: exe,
                            display_name: name,
                            fg_enabled: true,
                            ..Default::default()
                        });
                        self.new_profile_exe.clear();
                        self.new_profile_name.clear();
                        self.save_and_sync_daemon();
                    }
                });

                let mut remove_idx: Option<usize> = None;
                let mut prof_changed = false;
                ScrollArea::vertical().max_height(135.0).show(ui, |ui| {
                    for (i, p) in self.cfg.profiles.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&p.exe_name).strong().color(ACCENT_CYAN));
                            prof_changed |= ui.checkbox(&mut p.fg_enabled, "FG").changed();
                            prof_changed |= ui.checkbox(&mut p.overlay_enabled, "HUD").changed();
                            prof_changed |= ui.checkbox(&mut p.boost_priority, "Boost").changed();
                            if ui.small_button("✕").clicked() {
                                remove_idx = Some(i);
                            }
                        });
                    }
                });
                if let Some(idx) = remove_idx {
                    self.cfg.profiles.remove(idx);
                    prof_changed = true;
                }
                if prof_changed {
                    self.save_and_sync_daemon();
                }
            });
        });
    }

    fn draw_overlay_settings(&mut self, ui: &mut Ui) {
        let mut changed = false;

        ui.columns(2, |cols| {
            Self::glass_card(&mut cols[0], true, |ui| {
                ui.label(
                    RichText::new("RTSS PERFORMANCE OVERLAY SETTINGS")
                        .size(13.0)
                        .strong()
                        .color(ACCENT_CYAN),
                );
                ui.add_space(4.0);

                ui.horizontal(|ui| {
                    ui.label("Enable Real-Time Overlay:");
                    if Self::liquid_toggle(ui, "ov_en", &mut self.cfg.overlay.enabled) {
                        changed = true;
                    }
                });

                ui.horizontal(|ui| {
                    ui.label("Global Toggle Hotkey:");
                    egui::ComboBox::from_id_salt("ov_hk")
                        .selected_text(self.cfg.overlay.hotkey.label())
                        .show_ui(ui, |ui| {
                            for hk in [
                                OverlayHotkey::CtrlShiftO,
                                OverlayHotkey::CtrlAltO,
                                OverlayHotkey::CtrlShiftF,
                                OverlayHotkey::F9,
                                OverlayHotkey::F10,
                            ] {
                                if ui
                                    .selectable_value(&mut self.cfg.overlay.hotkey, hk, hk.label())
                                    .changed()
                                {
                                    changed = true;
                                }
                            }
                        });
                });

                ui.label("Corner Position:");
                ui.horizontal(|ui| {
                    for pos in [
                        OverlayCorner::TopLeft,
                        OverlayCorner::TopRight,
                        OverlayCorner::BottomLeft,
                        OverlayCorner::BottomRight,
                    ] {
                        if ui
                            .selectable_label(self.cfg.overlay.position == pos, pos.label())
                            .clicked()
                        {
                            self.cfg.overlay.position = pos;
                            changed = true;
                        }
                    }
                });

                changed |= ui
                    .add(
                        egui::Slider::new(&mut self.cfg.overlay.opacity, 0.35..=0.98)
                            .text("Glass Opacity"),
                    )
                    .changed();
                changed |= ui
                    .add(
                        egui::Slider::new(&mut self.cfg.overlay.font_size, 11.0..=22.0)
                            .text("Font Size (px)"),
                    )
                    .changed();

                ui.separator();
                ui.label(RichText::new("Telemetry Metrics Displayed:").strong());
                changed |= ui
                    .checkbox(
                        &mut self.cfg.overlay.show_fps,
                        "Base / Generated FPS & Frametime (ms)",
                    )
                    .changed();
                changed |= ui
                    .checkbox(
                        &mut self.cfg.overlay.show_frametime_graph,
                        "Mini Frametime Graph",
                    )
                    .changed();
                changed |= ui
                    .checkbox(
                        &mut self.cfg.overlay.show_gpu_stats,
                        "GPU Usage (%), Temp (°C) & VRAM",
                    )
                    .changed();
                changed |= ui
                    .checkbox(&mut self.cfg.overlay.show_cpu_ram, "CPU Usage (%) & RAM")
                    .changed();
                changed |= ui
                    .checkbox(
                        &mut self.cfg.overlay.show_fg_badge,
                        "kbridge / Frame Gen Status Badge",
                    )
                    .changed();
            });

            Self::glass_card(&mut cols[1], false, |ui| {
                ui.label(
                    RichText::new("LIVE RTSS HUD PREVIEW")
                        .size(12.5)
                        .strong()
                        .color(ACCENT_CYAN),
                );
                ui.label(
                    RichText::new(format!(
                        "Corner: {} | Opacity: {:.0}% | Hotkey: {}",
                        self.cfg.overlay.position.label(),
                        self.cfg.overlay.opacity * 100.0,
                        self.cfg.overlay.hotkey.label()
                    ))
                    .size(11.5)
                    .color(TEXT_MUTED),
                );
                ui.add_space(10.0);

                let tel = self
                    .status
                    .as_ref()
                    .map(|s| s.telemetry.clone())
                    .unwrap_or_default();
                let fg_active = self
                    .status
                    .as_ref()
                    .map(|s| s.framegen.active && !s.framegen.paused)
                    .unwrap_or(false);

                let alpha = (self.cfg.overlay.opacity * 255.0) as u8;
                Frame::none()
                    .fill(Color32::from_rgba_premultiplied(7, 9, 14, alpha))
                    .stroke(Stroke::new(1.0_f32, ACCENT_CYAN))
                    .rounding(Rounding::same(10.0))
                    .inner_margin(Margin::same(14.0))
                    .show(ui, |ui| {
                        ui.set_width(310.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("KBRIDGE")
                                    .font(FontId::monospace(12.0))
                                    .strong()
                                    .color(ACCENT_CYAN),
                            );
                            if self.cfg.overlay.show_fg_badge {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let badge = if fg_active {
                                        "FG: ACTIVE (2x)"
                                    } else {
                                        "FG: INACTIVE"
                                    };
                                    ui.label(
                                        RichText::new(badge)
                                            .font(FontId::monospace(11.0))
                                            .color(if fg_active { STATUS_OK } else { TEXT_MUTED }),
                                    );
                                });
                            }
                        });
                        if self.cfg.overlay.show_fps {
                            ui.label(
                                RichText::new(format!(
                                    "FPS {:.0} -> {:.0} ({:.1}ms)",
                                    tel.base_fps.max(30.0),
                                    if fg_active {
                                        tel.effective_fps.max(60.0)
                                    } else {
                                        tel.base_fps.max(30.0)
                                    },
                                    tel.frametime_ms.max(16.7)
                                ))
                                .font(FontId::monospace(self.cfg.overlay.font_size))
                                .color(TEXT_PRIMARY),
                            );
                        }
                        if self.cfg.overlay.show_frametime_graph {
                            let (r, _) =
                                ui.allocate_exact_size(Vec2::new(280.0, 26.0), Sense::hover());
                            ui.painter().rect(
                                r,
                                Rounding::same(4.0),
                                Color32::from_rgba_premultiplied(13, 17, 23, 210),
                                Stroke::new(1.0_f32, BORDER_GLASS),
                            );
                            ui.painter().line_segment(
                                [
                                    Pos2::new(r.left() + 4.0, r.center().y),
                                    Pos2::new(r.right() - 4.0, r.center().y),
                                ],
                                Stroke::new(1.5_f32, ACCENT_CYAN),
                            );
                        }
                        if self.cfg.overlay.show_gpu_stats {
                            ui.label(
                                RichText::new(format!(
                                    "GPU {:>3.0}% | {} | VRAM {}/{}M",
                                    tel.gpu_usage_pct,
                                    tel.gpu_temp_c
                                        .map(|t| format!("{:.0}C", t))
                                        .unwrap_or_else(|| "--C".into()),
                                    tel.vram_used_mb,
                                    tel.vram_budget_mb
                                ))
                                .font(FontId::monospace(12.0))
                                .color(Color32::from_rgb(147, 197, 253)),
                            );
                        }
                        if self.cfg.overlay.show_cpu_ram {
                            ui.label(
                                RichText::new(format!(
                                    "CPU {:>3.0}% | RAM {:.1}/{:.1} GB",
                                    tel.cpu_usage_pct,
                                    tel.ram_used_mb as f32 / 1024.0,
                                    (tel.ram_total_mb as f32 / 1024.0).max(0.1)
                                ))
                                .font(FontId::monospace(12.0))
                                .color(TEXT_MUTED),
                            );
                        }
                    });
            });
        });

        if changed {
            self.save_and_sync_daemon();
        }
    }

    fn draw_diagnostics_logs(&mut self, ui: &mut Ui) {
        if self.last_diag_refresh.elapsed() > Duration::from_secs(6) {
            self.diag = run_full_diagnostics();
            self.last_diag_refresh = Instant::now();
        }

        ui.horizontal(|ui| {
            if Self::primary_button(ui, "Run Integrity & FrameGen Self-Test") {
                self.diag = run_full_diagnostics();
                self.last_diag_refresh = Instant::now();
                self.show_toast("Diagnostics audit refreshed.", true);
            }
            if ui.button("Export Report").clicked() {
                match export_diagnostics_report(&self.diag) {
                    Ok(p) => self.show_toast(format!("Saved {}", p.display()), true),
                    Err(e) => self.show_toast(e.to_string(), false),
                }
            }
            if ui.button("Clear Logs").clicked() {
                logger::clear_logs();
                self.show_toast("Cleared log buffer.", true);
            }
            ui.add(
                egui::TextEdit::singleline(&mut self.log_filter)
                    .desired_width(180.0)
                    .hint_text("Filter logs..."),
            );
        });

        ui.add_space(4.0);

        ui.columns(3, |cols| {
            Self::glass_card(&mut cols[0], true, |ui| {
                ui.label(RichText::new("DAEMON HEALTH").size(11.5).strong().color(ACCENT_CYAN));
                if let Some(ref d) = self.status {
                    ui.label(RichText::new("Status: RUNNING").color(STATUS_OK).strong());
                    ui.label(format!("PID: {} | Priority: {}", d.pid, d.priority_class));
                    ui.label(format!("Startup Phase: {}", d.startup_phase));
                    ui.label(format!("Daemon CPU: {:.2}% | Uptime: {}s", d.daemon_cpu_pct, d.uptime_secs));
                    ui.label(format!("0.5ms Timer Active: {}", d.timer_05ms_active));
                } else {
                    ui.label(RichText::new("Status: STOPPED").color(STATUS_WARN).strong());
                }
            });

            Self::glass_card(&mut cols[1], false, |ui| {
                let drv = &self.diag.driver;
                ui.label(RichText::new("DRIVER & PATCH INTEGRITY").size(11.5).strong().color(ACCENT_CYAN));
                ui.label(format!(
                    "GPU: {} ({})",
                    drv.driver_desc,
                    if drv.is_haswell { "Haswell" } else { "Ironlake/Gen" }
                ));
                ui.label(format!("Version: {} ({})", drv.driver_version, drv.driver_date));
                ui.label(
                    RichText::new(format!("Reg: {}", drv.gpu_reg_path))
                        .size(10.0)
                        .color(TEXT_MUTED),
                );
                ui.label(format!(
                    "KBridge Flags: {}/{} | MPO Off: {} | MMCSS: {}",
                    drv.active_kbridge_flags,
                    drv.total_expected_flags,
                    drv.dwm_mpo_disabled,
                    drv.mmcss_tuned
                ));
                ui.label(format!(
                    "Patched INF: {} | Catalog: {}",
                    drv.patched_folder_present, drv.patched_catalog_present
                ));
            });

            Self::glass_card(&mut cols[2], false, |ui| {
                let fg = &self.diag.framegen_probe;
                ui.label(RichText::new("FRAME GEN READINESS").size(11.5).strong().color(ACCENT_CYAN));
                ui.label(
                    RichText::new(&fg.readiness_summary)
                        .color(if fg.capture_ready { STATUS_OK } else { STATUS_WARN }),
                );
                ui.label(
                    RichText::new(&fg.hlsl_detail)
                        .size(11.0)
                        .color(if fg.hlsl_compile_ok { TEXT_MUTED } else { STATUS_ERR }),
                );
                for (name, v, d, ok, outs) in &fg.adapters {
                    ui.label(
                        RichText::new(format!(
                            "• {} ({:04X}:{:04X}) FL11={} Outs={}",
                            name, v, d, ok, outs
                        ))
                        .size(11.0)
                        .color(TEXT_MUTED),
                    );
                }
            });
        });

        ui.add_space(6.0);

        Self::glass_card(ui, false, |ui| {
            ui.label(RichText::new("LIVE DIAGNOSTIC LOG STREAM").size(11.5).strong().color(ACCENT_CYAN));
            let disk_lines = logger::read_tail_from_disk(140);
            let needle = self.log_filter.trim().to_ascii_lowercase();
            ScrollArea::vertical()
                .max_height(260.0)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    if disk_lines.is_empty() {
                        for entry in logger::snapshot_entries() {
                            let line = format!(
                                "[{}] [{}] [{}] {}",
                                entry.timestamp,
                                entry.level.as_str(),
                                entry.component,
                                entry.message
                            );
                            if needle.is_empty() || line.to_ascii_lowercase().contains(&needle) {
                                ui.label(RichText::new(line).font(FontId::monospace(11.5)));
                            }
                        }
                    } else {
                        for line in disk_lines {
                            if !needle.is_empty() && !line.to_ascii_lowercase().contains(&needle) {
                                continue;
                            }
                            let col = if line.contains("[ERR ]") {
                                STATUS_ERR
                            } else if line.contains("[WARN]") {
                                STATUS_WARN
                            } else {
                                TEXT_MUTED
                            };
                            ui.label(
                                RichText::new(line)
                                    .font(FontId::monospace(11.5))
                                    .color(col),
                            );
                        }
                    }
                });
        });
    }

    fn draw_settings(&mut self, ui: &mut Ui) {
        let mut changed = false;

        ui.columns(2, |cols| {
            Self::glass_card(&mut cols[0], true, |ui| {
                ui.label(
                    RichText::new("DAEMON STARTUP & CPU BUDGET")
                        .size(12.5)
                        .strong()
                        .color(ACCENT_CYAN),
                );
                ui.add_space(4.0);
                let mut delay_f = self.cfg.daemon.startup_delay_secs as f32;
                if ui
                    .add(
                        egui::Slider::new(&mut delay_f, 3.0..=30.0)
                            .step_by(1.0)
                            .text("Lazy Boot Delay (s)"),
                    )
                    .changed()
                {
                    self.cfg.daemon.startup_delay_secs = delay_f as u64;
                    changed = true;
                }
                changed |= ui
                    .checkbox(
                        &mut self.cfg.daemon.idle_below_normal,
                        "Idle Priority: BELOW_NORMAL (<1% idle CPU)",
                    )
                    .changed();
                changed |= ui
                    .checkbox(
                        &mut self.cfg.daemon.smart_process_boost,
                        "Smart Foreground Boost (Games/Media Only)",
                    )
                    .changed();
                changed |= ui
                    .checkbox(
                        &mut self.cfg.daemon.boost_timer_only_in_game,
                        "Enable 0.5ms Kernel Timer Only During Games/FG",
                    )
                    .changed();
                changed |= ui
                    .checkbox(
                        &mut self.cfg.daemon.lut_lock_enabled,
                        "Enforce Gamma/Contrast LUT Lock",
                    )
                    .changed();
                changed |= ui
                    .checkbox(
                        &mut self.cfg.daemon.standby_purge_enabled,
                        "Standby RAM Purge (after 45s boot grace)",
                    )
                    .changed();
                let mut thresh_f = self.cfg.daemon.standby_purge_threshold_mb as f32;
                if ui
                    .add(
                        egui::Slider::new(&mut thresh_f, 200.0..=1500.0)
                            .step_by(50.0)
                            .text("Standby Threshold (MB)"),
                    )
                    .changed()
                {
                    self.cfg.daemon.standby_purge_threshold_mb = thresh_f as u64;
                    changed = true;
                }
            });

            Self::glass_card(&mut cols[1], false, |ui| {
                ui.label(
                    RichText::new("OS INTEGRATION, TRAY & SAFE ROLLBACK")
                        .size(12.5)
                        .strong()
                        .color(ACCENT_CYAN),
                );
                ui.add_space(4.0);
                changed |= ui
                    .checkbox(
                        &mut self.cfg.ui.minimize_to_tray,
                        "Closing window minimizes KBridge to System Tray",
                    )
                    .changed();
                changed |= ui
                    .checkbox(&mut self.cfg.ui.start_minimized, "Start minimized to tray")
                    .changed();
                ui.checkbox(
                    &mut self.create_desktop_lnk,
                    "Also create Desktop shortcut on Install",
                );

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if Self::primary_button(ui, "Install App & Start Menu Shortcut") {
                        let desk = self.create_desktop_lnk;
                        let cfg_snap = self.cfg.clone();
                        self.run_bg_job("Installing Start Menu Integration...", move || {
                            let lnk = os_integration::install_start_menu_and_app(desk)?;
                            if cfg_snap.daemon.auto_start {
                                let dest_exe = os_integration::install_dir().join("kbridge.exe");
                                let _ =
                                    os_integration::register_lazy_startup_task(&dest_exe, &cfg_snap);
                            }
                            Ok(format!("Added to Start Menu: {}", lnk.display()))
                        });
                    }
                    if ui.button("Uninstall Shortcuts").clicked() {
                        match os_integration::uninstall_start_menu_and_tasks() {
                            Ok(()) => self.show_toast("Removed Start Menu & startup tasks.", true),
                            Err(e) => self.show_toast(e.to_string(), false),
                        }
                    }
                });

                ui.label(
                    RichText::new(format!(
                        "Start Menu: {} | Startup Task: {} | Config: {}",
                        if os_integration::is_start_menu_installed() {
                            "Registered"
                        } else {
                            "Not Installed"
                        },
                        if os_integration::is_startup_task_registered() {
                            "Active"
                        } else {
                            "Manual"
                        },
                        crate::config::config_file_path().display()
                    ))
                    .size(11.0)
                    .color(TEXT_MUTED),
                );

                ui.separator();
                ui.label(
                    RichText::new("SAFE ROLLBACK & RESET")
                        .size(12.0)
                        .strong()
                        .color(STATUS_WARN),
                );
                ui.label(
                    RichText::new(
                        "Reverts GPU registry flags, DWM MPO setting, Windows Color Calibration, power plan, startup tasks, and resets config.json.",
                    )
                    .size(11.5)
                    .color(TEXT_MUTED),
                );
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("One-Click Safe Rollback & Reset Defaults")
                                .color(Color32::WHITE)
                                .strong(),
                        )
                        .fill(Color32::from_rgb(153, 27, 27))
                        .stroke(Stroke::new(1.0_f32, STATUS_ERR)),
                    )
                    .clicked()
                {
                    self.run_bg_job("Rolling back tweaks & resetting defaults...", move || {
                        let summary = rollback::safe_rollback_tweaks_and_settings()?;
                        let _ = ipc::send_command(&DaemonCommand::ReloadConfig);
                        Ok(summary)
                    });
                }
            });
        });

        if changed {
            self.save_and_sync_daemon();
        }
    }
}

impl eframe::App for KBridgeApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // Transparent clear so Windows DWM Acrylic glass blends smoothly underneath
        [0.0, 0.0, 0.0, 0.0]
    }

    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        if !self.chrome_applied {
            apply_native_liquid_glass_chrome();
            self.chrome_applied = true;
        }

        self.process_tray_actions(ctx);

        if let Ok(g) = self.live_status_rx.lock() {
            if g.is_some() {
                self.status = g.clone();
            }
        }
        let taken_result = self.task_result.lock().ok().and_then(|mut g| g.take());
        if let Some((msg, ok)) = taken_result {
            if ok && msg.contains("Reset config.json") {
                self.cfg = AppConfig::load_or_init();
            }
            self.show_toast(msg, ok);
            self.diag = run_full_diagnostics();
        }

        let visible = self.window_visible.lock().map(|g| *g).unwrap_or(true);
        if visible {
            ctx.request_repaint_after(Duration::from_millis(500));
        }

        // Outer glass shell frame
        let outer = Frame::none()
            .fill(BG_OBSIDIAN)
            .stroke(Stroke::new(1.0_f32, BORDER_GLASS))
            .rounding(Rounding::same(12.0));

        egui::CentralPanel::default().frame(outer).show(ctx, |ui| {
            egui::TopBottomPanel::top("kbridge_titlebar")
                .exact_height(44.0)
                .frame(
                    Frame::none()
                        .fill(BG_SIDEBAR)
                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE)),
                )
                .show_inside(ui, |ui| self.draw_titlebar(ctx, ui));

            egui::SidePanel::left("kbridge_sidebar")
                .exact_width(224.0)
                .resizable(false)
                .frame(
                    Frame::none()
                        .fill(BG_SIDEBAR)
                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                        .inner_margin(Margin::same(10.0)),
                )
                .show_inside(ui, |ui| self.draw_sidebar(ui));

            egui::CentralPanel::default()
                .frame(Frame::none().inner_margin(Margin::same(16.0)))
                .show_inside(ui, |ui| {
                    if let Some(busy) = self.busy_task.lock().ok().and_then(|g| g.clone()) {
                        Frame::none()
                            .fill(Color32::from_rgba_premultiplied(0, 112, 243, 45))
                            .stroke(Stroke::new(1.0_f32, ACCENT_CYAN))
                            .rounding(Rounding::same(8.0))
                            .inner_margin(Margin::same(8.0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(RichText::new(busy).color(TEXT_PRIMARY));
                                });
                            });
                        ui.add_space(6.0);
                    } else if let Some((ref msg, ok, ts)) = self.toast {
                        if ts.elapsed() < Duration::from_secs(8) {
                            let col = if ok { STATUS_OK } else { STATUS_ERR };
                            Frame::none()
                                .fill(Color32::from_rgba_premultiplied(13, 17, 25, 225))
                                .stroke(Stroke::new(1.0_f32, col))
                                .rounding(Rounding::same(8.0))
                                .inner_margin(Margin::same(8.0))
                                .show(ui, |ui| {
                                    ui.label(RichText::new(msg).color(col));
                                });
                            ui.add_space(6.0);
                        }
                    }

                    ScrollArea::vertical().show(ui, |ui| match self.tab {
                        NavTab::Dashboard => self.draw_dashboard(ui),
                        NavTab::FrameGenPatcher => self.draw_framegen_patcher(ui),
                        NavTab::OverlaySettings => self.draw_overlay_settings(ui),
                        NavTab::DiagnosticsLogs => self.draw_diagnostics_logs(ui),
                        NavTab::Settings => self.draw_settings(ui),
                    });
                });
        });
    }
}

pub fn run_liquid_glass_ui() -> anyhow::Result<()> {
    logger::init_logger();
    let cfg = AppConfig::load_or_init();
    let viewport = egui::ViewportBuilder::default()
        .with_title("KBridge v2.0")
        .with_inner_size([1140.0, 720.0])
        .with_min_inner_size([920.0, 600.0])
        .with_decorations(false)
        .with_transparent(true)
        .with_visible(!cfg.ui.start_minimized)
        .with_icon(load_egui_icon());

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "KBridge v2.0",
        options,
        Box::new(|cc| Ok(Box::new(KBridgeApp::new(cc)))),
    )
    .map_err(|e| anyhow::anyhow!("UI startup error: {}", e))
}
