use crate::color::{apply_gamma_ramp_force, read_intel_cui_color_from_registry, ColorConfig};
use crate::config::{AppConfig, FrameGenSettings};
use crate::framegen::run_framegen_pipeline;
use crate::ipc::{
    run_pipe_server, DaemonCommand, DaemonResponse, DaemonStatus, FrameGenLiveStatus,
};
use crate::logger;
use crate::os_tweaks::apply_live_gpu_registry_flags;
use crate::overlay::OverlayController;
use crate::telemetry::{ProcessCpuMeter, TelemetryService};
use anyhow::Result;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows_sys::Win32::Graphics::Gdi::{DEVMODEW, DM_PELSHEIGHT, DM_PELSWIDTH};
use windows_sys::Win32::System::SystemInformation::{
    GetLogicalProcessorInformation, GlobalMemoryStatusEx, RelationProcessorCore, MEMORYSTATUSEX,
    SYSTEM_LOGICAL_PROCESSOR_INFORMATION,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, OpenProcess, SetEvent, SetPriorityClass,
    SetProcessAffinityMask, BELOW_NORMAL_PRIORITY_CLASS, HIGH_PRIORITY_CLASS,
    NORMAL_PRIORITY_CLASS, PROCESS_SET_INFORMATION,
};
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetForegroundWindow, GetWindowThreadProcessId,
    MsgWaitForMultipleObjectsEx, PeekMessageW, TranslateMessage, EVENT_SYSTEM_FOREGROUND, MSG,
    MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT,
};

const ENUM_CURRENT_SETTINGS: u32 = 0xFFFF_FFFF;
const CDS_UPDATEREGISTRY: u32 = 0x0000_0001;
const CDS_RESET: u32 = 0x4000_0000;
const WINEVENT_OUTOFCONTEXT: u32 = 0x0000_0000;
const WINEVENT_SKIPOWNPROCESS: u32 = 0x0000_0002;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x0000_1000;
const TOKEN_ADJUST_PRIVILEGES: u32 = 0x0020;
const TOKEN_QUERY: u32 = 0x0008;
const SE_PRIVILEGE_ENABLED: u32 = 0x0000_0002;

static FOREGROUND_EVENT_FLAG: AtomicBool = AtomicBool::new(false);
static TIMER_05MS_ENABLED: AtomicBool = AtomicBool::new(false);

#[repr(C)]
struct Luid {
    low_part: u32,
    high_part: i32,
}

#[repr(C)]
struct LuidAndAttributes {
    luid: Luid,
    attributes: u32,
}

#[repr(C)]
struct TokenPrivileges {
    privilege_count: u32,
    privileges: [LuidAndAttributes; 1],
}

#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(
        ProcessHandle: *mut c_void,
        DesiredAccess: u32,
        TokenHandle: *mut *mut c_void,
    ) -> i32;
    fn LookupPrivilegeValueW(
        lpSystemName: *const u16,
        lpName: *const u16,
        lpLuid: *mut Luid,
    ) -> i32;
    fn AdjustTokenPrivileges(
        TokenHandle: *mut c_void,
        DisableAllPrivileges: i32,
        NewState: *const TokenPrivileges,
        BufferLength: u32,
        PreviousState: *mut c_void,
        ReturnLength: *mut u32,
    ) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn QueryFullProcessImageNameW(
        hProcess: *mut c_void,
        dwFlags: u32,
        lpExeName: *mut u16,
        lpdwSize: *mut u32,
    ) -> i32;
}

#[link(name = "user32")]
extern "system" {
    fn EnumDisplaySettingsW(
        lpszDeviceName: *const u16,
        iModeNum: u32,
        lpDevMode: *mut DEVMODEW,
    ) -> i32;

    fn ChangeDisplaySettingsExW(
        lpszDeviceName: *const u16,
        lpDevMode: *const DEVMODEW,
        hwnd: HWND,
        dwflags: u32,
        lParam: *const c_void,
    ) -> i32;
}

#[link(name = "ntdll")]
extern "system" {
    fn NtSetTimerResolution(
        DesiredResolution: u32,
        SetResolution: u8,
        CurrentResolution: *mut u32,
    ) -> i32;

    fn NtSetSystemInformation(
        SystemInformationClass: u32,
        SystemInformation: *const c_void,
        SystemInformationLength: u32,
    ) -> i32;
}

const SYSTEM_MEMORY_LIST_INFORMATION: u32 = 80;
const MEMORY_PURGE_STANDBY_LIST: u32 = 4;

const MULTITHREADED_MEDIA_EXES: &[&str] = &[
    "firefox.exe",
    "chrome.exe",
    "msedge.exe",
    "brave.exe",
    "opera.exe",
    "vivaldi.exe",
    "mpv.exe",
    "vlc.exe",
    "mpc-hc64.exe",
    "mpc-hc.exe",
    "mpc-be64.exe",
    "potplayermini64.exe",
    "wmplayer.exe",
    "obs64.exe",
];

const SYSTEM_SHELL_EXES: &[&str] = &[
    "explorer.exe",
    "dwm.exe",
    "csrss.exe",
    "winlogon.exe",
    "svchost.exe",
    "taskmgr.exe",
    "searchhost.exe",
    "searchapp.exe",
    "searchui.exe",
    "shellexperiencehost.exe",
    "startmenuexperiencehost.exe",
    "runtimebroker.exe",
    "applicationframehost.exe",
    "textinputhost.exe",
    "lockapp.exe",
    "conhost.exe",
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "kbridge.exe",
];

unsafe extern "system" fn win_event_callback(
    _h_win_event_hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    FOREGROUND_EVENT_FLAG.store(true, Ordering::SeqCst);
}

fn enable_standby_purge_privilege() {
    let priv_name: Vec<u16> = std::ffi::OsStr::new("SeProfileSingleProcessPrivilege")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let mut h_token: *mut c_void = std::ptr::null_mut();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut h_token,
        ) != 0
        {
            let mut luid = Luid {
                low_part: 0,
                high_part: 0,
            };
            if LookupPrivilegeValueW(std::ptr::null(), priv_name.as_ptr(), &mut luid) != 0 {
                let tp = TokenPrivileges {
                    privilege_count: 1,
                    privileges: [LuidAndAttributes {
                        luid,
                        attributes: SE_PRIVILEGE_ENABLED,
                    }],
                };
                AdjustTokenPrivileges(
                    h_token,
                    0,
                    &tp,
                    size_of::<TokenPrivileges>() as u32,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
            }
            CloseHandle(h_token);
        }
    }
}

pub fn lock_kernel_timer_05ms(enable: bool) {
    let was = TIMER_05MS_ENABLED.swap(enable, Ordering::SeqCst);
    if was == enable {
        return;
    }
    let mut current: u32 = 0;
    unsafe {
        if enable {
            NtSetTimerResolution(5000, 1, &mut current);
        } else {
            NtSetTimerResolution(156250, 0, &mut current);
        }
    }
}

pub fn check_and_purge_standby_list(threshold_mb: u64, last_purge: &mut Instant) {
    if last_purge.elapsed() < Duration::from_secs(60) {
        return;
    }
    unsafe {
        let mut mem: MEMORYSTATUSEX = zeroed();
        mem.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut mem) != 0 {
            let free_mb = mem.ullAvailPhys / (1024 * 1024);
            if free_mb < threshold_mb {
                let cmd: u32 = MEMORY_PURGE_STANDBY_LIST;
                let _ = NtSetSystemInformation(
                    SYSTEM_MEMORY_LIST_INFORMATION,
                    &cmd as *const _ as *const c_void,
                    size_of::<u32>() as u32,
                );
                *last_purge = Instant::now();
                logger::info(
                    "DAEMON",
                    format!(
                        "Standby RAM purged (free {} MB < {} MB threshold).",
                        free_mb, threshold_mb
                    ),
                );
            }
        }
    }
}

pub fn set_display_resolution_or_reset(width: Option<u32>, height: Option<u32>) -> bool {
    unsafe {
        let mut dm: DEVMODEW = zeroed();
        dm.dmSize = size_of::<DEVMODEW>() as u16;
        if EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut dm) == 0 {
            return false;
        }
        if let (Some(w), Some(h)) = (width, height) {
            dm.dmPelsWidth = w;
            dm.dmPelsHeight = h;
            dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT;
        }
        ChangeDisplaySettingsExW(
            std::ptr::null(),
            &dm,
            std::ptr::null_mut(),
            CDS_RESET | CDS_UPDATEREGISTRY,
            std::ptr::null(),
        ) == 0
    }
}

pub fn switch_gpu_profile(overdrive: bool, color_cfg: &ColorConfig) -> Result<()> {
    apply_live_gpu_registry_flags(overdrive)?;
    set_display_resolution_or_reset(None, None);
    thread::sleep(Duration::from_millis(150));
    apply_gamma_ramp_force(color_cfg);
    logger::info(
        "DAEMON",
        format!(
            "Switched GPU profile -> {}",
            if overdrive { "OVERDRIVE" } else { "ECO" }
        ),
    );
    Ok(())
}

/// Computes exact `(all_logical_mask, one_thread_per_physical_core_mask)` from Windows topology
/// so 2C/2T non-HT CPUs are never pinned down to a single core.
pub fn compute_cpu_affinity_masks() -> (usize, usize) {
    let mut len: u32 = 0;
    unsafe {
        GetLogicalProcessorInformation(std::ptr::null_mut(), &mut len);
    }
    if len > 0 {
        let count = len as usize / size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>();
        let mut buf: Vec<SYSTEM_LOGICAL_PROCESSOR_INFORMATION> =
            vec![unsafe { zeroed() }; count];
        let ok = unsafe { GetLogicalProcessorInformation(buf.as_mut_ptr(), &mut len) };
        if ok != 0 {
            let actual = len as usize / size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>();
            let mut all_mask = 0usize;
            let mut physical_mask = 0usize;
            for item in &buf[..actual] {
                if item.Relationship == RelationProcessorCore {
                    all_mask |= item.ProcessorMask;
                    let lowest_bit = item.ProcessorMask & item.ProcessorMask.wrapping_neg();
                    physical_mask |= lowest_bit;
                }
            }
            if all_mask != 0 && physical_mask != 0 {
                return (all_mask, physical_mask);
            }
        }
    }

    let logical = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(usize::BITS as usize);
    let all_mask = if logical >= usize::BITS as usize {
        usize::MAX
    } else {
        (1usize << logical) - 1
    };
    (all_mask, all_mask)
}

fn query_exe_name_for_pid(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let h_proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h_proc.is_null() {
            return None;
        }
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h_proc, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(h_proc);
        if ok == 0 || len == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        Some(full.rsplit('\\').next().unwrap_or("").to_ascii_lowercase())
    }
}

fn inspect_and_boost_foreground(
    cfg: &AppConfig,
    all_cores_mask: usize,
    physical_core_mask: usize,
) -> (String, Option<String>, bool) {
    let hwnd: HWND = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return (String::new(), None, false);
    }
    let mut pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid == 0 || pid == std::process::id() {
        return (String::new(), None, false);
    }

    let exe_name = query_exe_name_for_pid(pid).unwrap_or_default();
    if exe_name.is_empty() || SYSTEM_SHELL_EXES.contains(&exe_name.as_str()) {
        return (exe_name, None, false);
    }

    let profile = cfg.find_profile_for_exe(&exe_name);
    let is_media = MULTITHREADED_MEDIA_EXES.contains(&exe_name.as_str());
    let should_boost = profile.map(|p| p.boost_priority).unwrap_or(is_media);

    if cfg.daemon.smart_process_boost && should_boost {
        unsafe {
            let h_proc = OpenProcess(PROCESS_SET_INFORMATION, 0, pid);
            if !h_proc.is_null() {
                let _ = SetPriorityClass(h_proc, HIGH_PRIORITY_CLASS);
                let target_mask = if is_media {
                    all_cores_mask
                } else {
                    physical_core_mask
                };
                let _ = SetProcessAffinityMask(h_proc, target_mask);
                CloseHandle(h_proc);
            }
        }
    }

    if let Some(prof) = profile {
        if let Some(g) = prof.gamma_override {
            let mut c = cfg.color;
            c.gamma = g;
            apply_gamma_ramp_force(&c);
        }
    }

    (
        exe_name,
        profile.map(|p| p.display_name.clone()),
        should_boost,
    )
}

struct FrameGenHandle {
    stop_flag: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl FrameGenHandle {
    fn spawn(settings: FrameGenSettings, shared: Arc<Mutex<FrameGenLiveStatus>>) -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_cl = Arc::clone(&stop_flag);
        let join = thread::Builder::new()
            .name("kbridge-framegen".to_string())
            .spawn(move || {
                if let Err(e) = run_framegen_pipeline(settings, stop_cl, Some(shared.clone())) {
                    logger::error("FRAMEGEN", format!("Pipeline failed: {}", e));
                    if let Ok(mut guard) = shared.lock() {
                        guard.active = false;
                        guard.last_error = Some(e.to_string());
                    }
                }
            })
            .ok();
        Self { stop_flag, join }
    }

    fn is_alive(&self) -> bool {
        self.join
            .as_ref()
            .map(|j| !j.is_finished())
            .unwrap_or(false)
    }

    fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

pub fn run_daemon_loop(cli_color_override: Option<ColorConfig>, no_delay: bool) {
    logger::init_logger();

    // Immediately drop process priority to BELOW_NORMAL to avoid stealing boot CPU
    let mut cfg = AppConfig::load_or_init();
    if let Some(c) = cli_color_override {
        cfg.color = c;
    }

    let priority_str = if cfg.daemon.idle_below_normal {
        unsafe {
            let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
        }
        "BELOW_NORMAL"
    } else {
        unsafe {
            let _ = SetPriorityClass(GetCurrentProcess(), NORMAL_PRIORITY_CLASS);
        }
        "NORMAL"
    };

    let startup_delay = if no_delay {
        0
    } else {
        cfg.daemon.startup_delay_secs.min(30)
    };

    logger::info(
        "DAEMON",
        format!(
            "Daemon started (PID={}, priority={}, lazy_delay={}s).",
            std::process::id(),
            priority_str,
            startup_delay
        ),
    );

    let start_instant = Instant::now();
    let cfg_shared = Arc::new(Mutex::new(cfg.clone()));
    let fg_status = Arc::new(Mutex::new(FrameGenLiveStatus::default()));
    let fg_handle: Arc<Mutex<Option<FrameGenHandle>>> = Arc::new(Mutex::new(None));
    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let wake_event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) } as isize;
    let startup_phase = Arc::new(Mutex::new("Lazy-Boot-Wait".to_string()));
    let hooked_process = Arc::new(Mutex::new(String::new()));
    let active_profile = Arc::new(Mutex::new(None::<String>));
    let cpu_meter = Arc::new(Mutex::new(ProcessCpuMeter::new()));
    let last_cpu_pct = Arc::new(Mutex::new(0.0f32));

    let telemetry: Arc<Mutex<Option<TelemetryService>>> = Arc::new(Mutex::new(None));
    let overlay: Arc<Mutex<Option<OverlayController>>> = Arc::new(Mutex::new(None));

    // Helper closures for lazy start of telemetry + overlay
    let ensure_telemetry_started = {
        let tel_arc = Arc::clone(&telemetry);
        let fg_arc = Arc::clone(&fg_status);
        move || -> Option<crate::ipc::TelemetrySnapshot> {
            let mut guard = tel_arc.lock().ok()?;
            if guard.is_none() {
                *guard = Some(TelemetryService::start(Arc::clone(&fg_arc)));
            }
            guard.as_ref().map(|t| t.snapshot())
        }
    };

    let ensure_overlay_started = {
        let ov_arc = Arc::clone(&overlay);
        let cfg_arc = Arc::clone(&cfg_shared);
        let fg_arc = Arc::clone(&fg_status);
        let tel_arc = Arc::clone(&telemetry);
        move || {
            if let Ok(mut ov_guard) = ov_arc.lock() {
                if ov_guard.is_none() {
                    if let Ok(mut t_guard) = tel_arc.lock() {
                        if t_guard.is_none() {
                            *t_guard = Some(TelemetryService::start(Arc::clone(&fg_arc)));
                        }
                    }
                    let ov_cfg = cfg_arc
                        .lock()
                        .map(|g| g.overlay.clone())
                        .unwrap_or_default();
                    let tel_reader = Arc::clone(&tel_arc);
                    let cfg_toggle = Arc::clone(&cfg_arc);
                    let ctrl = OverlayController::start(
                        ov_cfg,
                        move || {
                            tel_reader
                                .lock()
                                .ok()
                                .and_then(|g| g.as_ref().map(|t| t.snapshot()))
                                .unwrap_or_default()
                        },
                        Arc::clone(&fg_arc),
                        Arc::new(move |new_state| {
                            if let Ok(mut g) = cfg_toggle.lock() {
                                g.overlay.enabled = new_state;
                                let _ = g.save();
                            }
                        }),
                    );
                    *ov_guard = Some(ctrl);
                }
            }
        }
    };

    // Start Named Pipe IPC server thread (kernel-blocked ConnectNamedPipe -> 0% CPU when idle)
    {
        let cfg_ipc = Arc::clone(&cfg_shared);
        let fg_stat_ipc = Arc::clone(&fg_status);
        let fg_hdl_ipc = Arc::clone(&fg_handle);
        let shut_ipc = Arc::clone(&shutdown_flag);
        let phase_ipc = Arc::clone(&startup_phase);
        let hook_ipc = Arc::clone(&hooked_process);
        let prof_ipc = Arc::clone(&active_profile);
        let ov_ipc = Arc::clone(&overlay);
        let cpu_m_ipc = Arc::clone(&cpu_meter);
        let last_cpu_ipc = Arc::clone(&last_cpu_pct);
        let ensure_tel = ensure_telemetry_started.clone();
        let ensure_ov = ensure_overlay_started.clone();

        let _ = thread::Builder::new()
            .name("kbridge-ipc".to_string())
            .spawn(move || {
                run_pipe_server(move |cmd| match cmd {
                    DaemonCommand::Ping => DaemonResponse::Ack {
                        ok: true,
                        message: "pong".to_string(),
                    },
                    DaemonCommand::GetStatus => {
                        let tel_snap = ensure_tel().unwrap_or_default();
                        let fg_snap = fg_stat_ipc.lock().map(|g| g.clone()).unwrap_or_default();
                        let ov_en = cfg_ipc
                            .lock()
                            .map(|g| g.overlay.enabled)
                            .unwrap_or(false);
                        let cpu_pct = if let Ok(mut m) = cpu_m_ipc.lock() {
                            let s = m.sample_pct();
                            if s > 0.0 || last_cpu_ipc.lock().map(|v| *v == 0.0).unwrap_or(true) {
                                if let Ok(mut lc) = last_cpu_ipc.lock() {
                                    *lc = s;
                                }
                            }
                            last_cpu_ipc.lock().map(|v| *v).unwrap_or(s)
                        } else {
                            0.0
                        };

                        DaemonResponse::Status(DaemonStatus {
                            running: true,
                            pid: std::process::id(),
                            version: env!("CARGO_PKG_VERSION").to_string(),
                            priority_class: priority_str.to_string(),
                            startup_phase: phase_ipc
                                .lock()
                                .map(|g| g.clone())
                                .unwrap_or_default(),
                            uptime_secs: start_instant.elapsed().as_secs(),
                            daemon_cpu_pct: cpu_pct,
                            hooked_process: hook_ipc
                                .lock()
                                .map(|g| g.clone())
                                .unwrap_or_default(),
                            active_profile: prof_ipc.lock().ok().and_then(|g| g.clone()),
                            overlay_enabled: ov_en,
                            timer_05ms_active: TIMER_05MS_ENABLED.load(Ordering::Relaxed),
                            framegen: fg_snap,
                            telemetry: tel_snap,
                        })
                    }
                    DaemonCommand::ReloadConfig => {
                        let fresh = AppConfig::load_or_init();
                        let ov_cfg = fresh.overlay.clone();
                        let color = fresh.color;
                        if let Ok(mut g) = cfg_ipc.lock() {
                            *g = fresh;
                        }
                        if ov_cfg.enabled {
                            ensure_ov();
                        }
                        if let Ok(ov_g) = ov_ipc.lock() {
                            if let Some(ref ctrl) = *ov_g {
                                ctrl.update_settings(ov_cfg);
                            }
                        }
                        apply_gamma_ramp_force(&color);
                        unsafe {
                            let _ = SetEvent(wake_event as HANDLE);
                        }
                        DaemonResponse::Ack {
                            ok: true,
                            message: "Configuration reloaded".to_string(),
                        }
                    }
                    DaemonCommand::ToggleOverlay => {
                        ensure_ov();
                        let new_state = if let Ok(mut g) = cfg_ipc.lock() {
                            g.overlay.enabled = !g.overlay.enabled;
                            let _ = g.save();
                            if let Ok(ov_g) = ov_ipc.lock() {
                                if let Some(ref ctrl) = *ov_g {
                                    ctrl.update_settings(g.overlay.clone());
                                }
                            }
                            g.overlay.enabled
                        } else {
                            false
                        };
                        DaemonResponse::Ack {
                            ok: true,
                            message: format!("Overlay {}", if new_state { "ON" } else { "OFF" }),
                        }
                    }
                    DaemonCommand::SetOverlayEnabled(enabled) => {
                        if enabled {
                            ensure_ov();
                        }
                        if let Ok(mut g) = cfg_ipc.lock() {
                            g.overlay.enabled = enabled;
                            let _ = g.save();
                            if let Ok(ov_g) = ov_ipc.lock() {
                                if let Some(ref ctrl) = *ov_g {
                                    ctrl.update_settings(g.overlay.clone());
                                }
                            }
                        }
                        DaemonResponse::Ack {
                            ok: true,
                            message: format!("Overlay set to {}", enabled),
                        }
                    }
                    DaemonCommand::StartFrameGen { engine, latency } => {
                        let mut fg_cfg = cfg_ipc
                            .lock()
                            .map(|g| g.framegen.clone())
                            .unwrap_or_default();
                        fg_cfg.enabled = true;
                        fg_cfg.engine = engine;
                        fg_cfg.latency = latency;

                        if let Ok(mut g) = fg_hdl_ipc.lock() {
                            if let Some(ref mut h) = *g {
                                if h.is_alive() {
                                    h.stop();
                                }
                            }
                            *g = Some(FrameGenHandle::spawn(fg_cfg, Arc::clone(&fg_stat_ipc)));
                        }
                        DaemonResponse::Ack {
                            ok: true,
                            message: format!("Frame Gen starting ({:?})", engine),
                        }
                    }
                    DaemonCommand::StopFrameGen => {
                        if let Ok(mut g) = fg_hdl_ipc.lock() {
                            if let Some(ref mut h) = *g {
                                h.stop();
                            }
                            *g = None;
                        }
                        DaemonResponse::Ack {
                            ok: true,
                            message: "Frame Gen stopped".to_string(),
                        }
                    }
                    DaemonCommand::ApplyColor => {
                        if let Ok(g) = cfg_ipc.lock() {
                            apply_gamma_ramp_force(&g.color);
                        }
                        DaemonResponse::Ack {
                            ok: true,
                            message: "Color LUT applied".to_string(),
                        }
                    }
                    DaemonCommand::SwitchGpuProfile { overdrive } => {
                        let color = cfg_ipc.lock().map(|g| g.color).unwrap_or_default();
                        match switch_gpu_profile(overdrive, &color) {
                            Ok(()) => DaemonResponse::Ack {
                                ok: true,
                                message: if overdrive {
                                    "OVERDRIVE active".into()
                                } else {
                                    "ECO active".into()
                                },
                            },
                            Err(e) => DaemonResponse::Ack {
                                ok: false,
                                message: e.to_string(),
                            },
                        }
                    }
                    DaemonCommand::Shutdown => {
                        shut_ipc.store(true, Ordering::SeqCst);
                        unsafe {
                            let _ = SetEvent(wake_event as HANDLE);
                        }
                        DaemonResponse::Ack {
                            ok: true,
                            message: "Daemon shutting down".to_string(),
                        }
                    }
                });
            });
    }

    // Phase 0 -> Phase 1: Staggered startup wait (non-busy kernel sleep, interruptible by IPC)
    if startup_delay > 0 {
        unsafe {
            windows_sys::Win32::System::Threading::WaitForSingleObject(
                wake_event as HANDLE,
                (startup_delay * 1000) as u32,
            );
        }
    }

    if !shutdown_flag.load(Ordering::Relaxed) {
        if let Ok(mut p) = startup_phase.lock() {
            *p = "Active-Idle".to_string();
        }
        let cfg_snap = cfg_shared.lock().map(|g| g.clone()).unwrap_or_default();
        if cfg_snap.daemon.standby_purge_enabled {
            enable_standby_purge_privilege();
        }
        if cfg_snap.daemon.lut_lock_enabled {
            let init_color = read_intel_cui_color_from_registry().unwrap_or(cfg_snap.color);
            apply_gamma_ramp_force(&init_color);
        }
        if cfg_snap.overlay.enabled {
            ensure_overlay_started();
        }
        if !cfg_snap.daemon.boost_timer_only_in_game {
            lock_kernel_timer_05ms(true);
        }
        logger::info("DAEMON", "Lazy initialization complete; entering 0% idle event wait.");
    }

    let (all_cores_mask, physical_core_mask) = compute_cpu_affinity_masks();

    // Hook ONLY EVENT_SYSTEM_FOREGROUND (never EVENT_OBJECT_FOCUS) to eliminate focus storms
    let hook_fg = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            std::ptr::null_mut(),
            Some(win_event_callback),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };

    let mut last_purge = Instant::now();
    let mut last_fg_hwnd: isize = 0;
    let mut follow_up_lut_due: Option<Instant> = None;

    while !shutdown_flag.load(Ordering::Relaxed) {
        unsafe {
            let mut msg: MSG = zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        let cfg_snap = cfg_shared.lock().map(|g| g.clone()).unwrap_or_default();

        let cur_hwnd = unsafe { GetForegroundWindow() } as isize;
        let fg_changed = cur_hwnd != 0 && cur_hwnd != last_fg_hwnd;
        if fg_changed || FOREGROUND_EVENT_FLAG.swap(false, Ordering::SeqCst) {
            if fg_changed {
                last_fg_hwnd = cur_hwnd;
                let (exe, prof_name, boosted) =
                    inspect_and_boost_foreground(&cfg_snap, all_cores_mask, physical_core_mask);

                if let Ok(mut hp) = hooked_process.lock() {
                    *hp = exe;
                }
                if let Ok(mut ap) = active_profile.lock() {
                    *ap = prof_name;
                }

                if cfg_snap.daemon.boost_timer_only_in_game {
                    let fg_running = fg_handle
                        .lock()
                        .ok()
                        .and_then(|g| g.as_ref().map(|h| h.is_alive()))
                        .unwrap_or(false);
                    lock_kernel_timer_05ms(boosted || fg_running);
                }
            }

            if cfg_snap.daemon.lut_lock_enabled {
                let active_color = read_intel_cui_color_from_registry().unwrap_or(cfg_snap.color);
                apply_gamma_ramp_force(&active_color);
                follow_up_lut_due = Some(Instant::now() + Duration::from_millis(500));
            }
        } else if let Some(due) = follow_up_lut_due {
            if Instant::now() >= due {
                if cfg_snap.daemon.lut_lock_enabled {
                    let active_color =
                        read_intel_cui_color_from_registry().unwrap_or(cfg_snap.color);
                    apply_gamma_ramp_force(&active_color);
                }
                follow_up_lut_due = None;
            }
        }

        // Enforce 45s post-boot grace period before ever touching Windows standby page cache
        if cfg_snap.daemon.standby_purge_enabled
            && start_instant.elapsed() >= Duration::from_secs(45)
        {
            check_and_purge_standby_list(
                cfg_snap.daemon.standby_purge_threshold_mb,
                &mut last_purge,
            );
        }

        // Compute kernel wait timeout so idle CPU stays near 0.0%
        let wait_ms: u32 = if let Some(due) = follow_up_lut_due {
            due.saturating_duration_since(Instant::now())
                .as_millis()
                .clamp(50, 500) as u32
        } else if cfg_snap.daemon.standby_purge_enabled {
            60_000
        } else {
            0xFFFF_FFFF // INFINITE until WinEvent or IPC wake
        };

        let evt = wake_event as HANDLE;
        unsafe {
            MsgWaitForMultipleObjectsEx(1, &evt, wait_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }

    // Clean shutdown
    if let Ok(mut g) = fg_handle.lock() {
        if let Some(ref mut h) = *g {
            h.stop();
        }
    }
    if let Ok(g) = overlay.lock() {
        if let Some(ref ctrl) = *g {
            ctrl.stop();
        }
    }
    if let Ok(g) = telemetry.lock() {
        if let Some(ref t) = *g {
            t.stop();
        }
    }
    lock_kernel_timer_05ms(false);

    unsafe {
        if !hook_fg.is_null() {
            UnhookWinEvent(hook_fg);
        }
        CloseHandle(wake_event as HANDLE);
    }
    logger::info("DAEMON", "Daemon exited cleanly.");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_core_mask_is_valid_subset_of_logical_cores() {
        let (all_mask, phys_mask) = compute_cpu_affinity_masks();
        assert_ne!(all_mask, 0);
        assert_ne!(phys_mask, 0);
        assert_eq!(phys_mask & all_mask, phys_mask);
        assert!(SYSTEM_SHELL_EXES.contains(&"explorer.exe"));
        assert!(SYSTEM_SHELL_EXES.contains(&"kbridge.exe"));
    }
}
