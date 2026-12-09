use crate::ipc;
use crate::logger;
use crate::os_integration::EMBEDDED_ICON_32_RGBA;
use std::mem::zeroed;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CheckMenuItem, CreateIcon, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, DispatchMessageW, GetCursorPos, GetMessageW, LoadIconW,
    PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
    SetMenuDefaultItem, TrackPopupMenu, TranslateMessage, HICON, MF_CHECKED, MF_SEPARATOR,
    MF_STRING, MF_UNCHECKED, MSG, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WM_COMMAND,
    WM_DESTROY, WM_LBUTTONDBLCLK, WM_RBUTTONUP, WM_USER, WNDCLASSW,
};

const WM_TRAY_CALLBACK: u32 = WM_USER + 101;
const ID_TRAY_OPEN: usize = 1001;
const ID_TRAY_TOGGLE_OVERLAY: usize = 1002;
const ID_TRAY_TOGGLE_FG: usize = 1003;
const ID_TRAY_RESTART_DAEMON: usize = 1004;
const ID_TRAY_EXIT: usize = 1005;

#[derive(Clone, Copy, Debug)]
pub enum TrayAction {
    OpenUi,
    ToggleOverlay,
    ToggleFrameGen,
    RestartDaemon,
    ExitApp,
}

fn to_wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn create_tray_hicon(hinstance: *mut core::ffi::c_void) -> HICON {
    // Prefer embedded PE resource icon ID 1
    let pe_icon = unsafe { LoadIconW(hinstance, 1usize as *const u16) };
    if !pe_icon.is_null() {
        return pe_icon;
    }

    // Fallback: create 32x32 Win32 HICON directly from embedded RGBA bytes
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
            return CreateIcon(
                hinstance,
                w as i32,
                h as i32,
                1,
                32,
                and_mask.as_ptr(),
                xor_bgra.as_ptr(),
            );
        }
    }

    std::ptr::null_mut()
}

struct TrayShared {
    handler: Box<dyn Fn(TrayAction) + Send + Sync>,
    wm_taskbar_created: u32,
    hicon_raw: isize,
}

static TRAY_SHARED: std::sync::OnceLock<Mutex<Option<TrayShared>>> = std::sync::OnceLock::new();

fn add_tray_icon(hwnd: HWND, hicon: HICON) {
    let mut nid: NOTIFYICONDATAW = unsafe { zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY_CALLBACK;
    nid.hIcon = hicon;

    let tip = to_wide("KBridge v2.0 — Liquid Glass & ZeroLag-X");
    let copy_len = tip.len().min(nid.szTip.len());
    nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);

    unsafe {
        Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn show_tray_context_menu(hwnd: HWND) {
    let (ov_on, fg_on) = match ipc::query_daemon_status() {
        Some(st) => (st.overlay_enabled, st.framegen.active && !st.framegen.paused),
        None => (false, false),
    };

    unsafe {
        let hmenu = CreatePopupMenu();
        if hmenu.is_null() {
            return;
        }

        AppendMenuW(hmenu, MF_STRING, ID_TRAY_OPEN, to_wide("Open KBridge UI").as_ptr());
        SetMenuDefaultItem(hmenu, ID_TRAY_OPEN as u32, 0);
        AppendMenuW(hmenu, MF_SEPARATOR, 0, std::ptr::null());

        AppendMenuW(
            hmenu,
            MF_STRING,
            ID_TRAY_TOGGLE_OVERLAY,
            to_wide("Toggle RTSS Overlay").as_ptr(),
        );
        CheckMenuItem(
            hmenu,
            ID_TRAY_TOGGLE_OVERLAY as u32,
            if ov_on { MF_CHECKED } else { MF_UNCHECKED },
        );

        AppendMenuW(
            hmenu,
            MF_STRING,
            ID_TRAY_TOGGLE_FG,
            to_wide("Toggle Frame Generation").as_ptr(),
        );
        CheckMenuItem(
            hmenu,
            ID_TRAY_TOGGLE_FG as u32,
            if fg_on { MF_CHECKED } else { MF_UNCHECKED },
        );

        AppendMenuW(hmenu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(
            hmenu,
            MF_STRING,
            ID_TRAY_RESTART_DAEMON,
            to_wide("Restart Daemon").as_ptr(),
        );
        AppendMenuW(hmenu, MF_STRING, ID_TRAY_EXIT, to_wide("Exit KBridge").as_ptr());

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        TrackPopupMenu(
            hmenu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            hwnd,
            std::ptr::null(),
        );
        DestroyMenu(hmenu);
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(lock) = TRAY_SHARED.get() {
        if let Ok(guard) = lock.lock() {
            if let Some(ref shared) = *guard {
                if msg == shared.wm_taskbar_created && shared.wm_taskbar_created != 0 {
                    add_tray_icon(hwnd, shared.hicon_raw as HICON);
                    return 0;
                }
            }
        }
    }

    match msg {
        WM_TRAY_CALLBACK => {
            let event = (lparam as u32) & 0xFFFF;
            if event == WM_LBUTTONDBLCLK {
                dispatch_action(TrayAction::OpenUi);
            } else if event == WM_RBUTTONUP {
                show_tray_context_menu(hwnd);
            }
            0
        }
        WM_COMMAND => {
            let cmd = wparam & 0xFFFF;
            match cmd {
                ID_TRAY_OPEN => dispatch_action(TrayAction::OpenUi),
                ID_TRAY_TOGGLE_OVERLAY => dispatch_action(TrayAction::ToggleOverlay),
                ID_TRAY_TOGGLE_FG => dispatch_action(TrayAction::ToggleFrameGen),
                ID_TRAY_RESTART_DAEMON => dispatch_action(TrayAction::RestartDaemon),
                ID_TRAY_EXIT => dispatch_action(TrayAction::ExitApp),
                _ => {}
            }
            0
        }
        WM_DESTROY => {
            let mut nid: NOTIFYICONDATAW = zeroed();
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = 1;
            Shell_NotifyIconW(NIM_DELETE, &nid);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn dispatch_action(action: TrayAction) {
    if let Some(lock) = TRAY_SHARED.get() {
        if let Ok(guard) = lock.lock() {
            if let Some(ref shared) = *guard {
                (shared.handler)(action);
            }
        }
    }
}

pub struct TrayController {
    hwnd_raw: Arc<Mutex<isize>>,
    running: Arc<AtomicBool>,
}

impl TrayController {
    pub fn start<F>(on_action: F) -> Self
    where
        F: Fn(TrayAction) + Send + Sync + 'static,
    {
        let hwnd_raw = Arc::new(Mutex::new(0isize));
        let hwnd_cl = Arc::clone(&hwnd_raw);
        let running = Arc::new(AtomicBool::new(true));

        let shared_lock = TRAY_SHARED.get_or_init(|| Mutex::new(None));
        if let Ok(mut g) = shared_lock.lock() {
            *g = Some(TrayShared {
                handler: Box::new(on_action),
                wm_taskbar_created: unsafe {
                    RegisterWindowMessageW(to_wide("TaskbarCreated").as_ptr())
                },
                hicon_raw: 0,
            });
        }

        let _ = thread::Builder::new()
            .name("kbridge-tray".to_string())
            .spawn(move || {
                let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };
                let class_name = to_wide("KBridgeTrayWindowV2");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(tray_wnd_proc),
                    hInstance: hinstance,
                    lpszClassName: class_name.as_ptr(),
                    ..unsafe { zeroed() }
                };
                unsafe { RegisterClassW(&wc) };

                let hwnd = unsafe {
                    CreateWindowExW(
                        0,
                        class_name.as_ptr(),
                        to_wide("KBridge Tray").as_ptr(),
                        0,
                        0,
                        0,
                        0,
                        0,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        hinstance,
                        std::ptr::null(),
                    )
                };

                if hwnd.is_null() {
                    logger::warn("TRAY", "Failed creating hidden tray window.");
                    return;
                }

                if let Ok(mut g) = hwnd_cl.lock() {
                    *g = hwnd as isize;
                }

                let hicon = create_tray_hicon(hinstance);
                if let Some(lock) = TRAY_SHARED.get() {
                    if let Ok(mut g) = lock.lock() {
                        if let Some(ref mut s) = *g {
                            s.hicon_raw = hicon as isize;
                        }
                    }
                }
                add_tray_icon(hwnd, hicon);

                unsafe {
                    let mut msg: MSG = zeroed();
                    while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    if !hicon.is_null() {
                        let _ = DestroyIcon(hicon);
                    }
                }
            });

        Self { hwnd_raw, running }
    }

    pub fn stop(&self) {
        if self.running.swap(false, Ordering::SeqCst) {
            if let Ok(g) = self.hwnd_raw.lock() {
                if *g != 0 {
                    unsafe {
                        PostMessageW(*g as HWND, windows_sys::Win32::UI::WindowsAndMessaging::WM_CLOSE, 0, 0);
                    }
                }
            }
        }
    }
}
