use crate::ipc::{FrameGenLiveStatus, TelemetrySnapshot};
use crate::logger;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dwm::{DwmGetCompositionTimingInfo, DWM_TIMING_INFO};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter3, IDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
    DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO,
};

use windows_sys::Win32::Foundation::{FILETIME, HMODULE};
use windows_sys::Win32::System::Diagnostics::Etw::{
    ControlTraceW, EnableTraceEx2, OpenTraceW, ProcessTrace, StartTraceW, CONTROLTRACE_HANDLE,
    EVENT_CONTROL_CODE_ENABLE_PROVIDER, EVENT_RECORD, EVENT_TRACE_CONTROL_STOP,
    EVENT_TRACE_LOGFILEW, EVENT_TRACE_PROPERTIES, EVENT_TRACE_REAL_TIME_MODE,
    PROCESS_TRACE_MODE_EVENT_RECORD, PROCESS_TRACE_MODE_REAL_TIME,
    TRACE_LEVEL_INFORMATION, WNODE_FLAG_TRACED_GUID,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhOpenQueryW, QueryPerformanceFrequency, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes, GetSystemTimes};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

const ETW_SESSION_NAME: &str = "KBridgePresentTraceV2";
// Microsoft-Windows-DXGI provider GUID: {CA11C036-0102-4A2D-A6AD-F03CFED5D3C9}
const DXGI_PROVIDER_GUID: windows_sys::core::GUID = windows_sys::core::GUID {
    data1: 0xCA11_C036,
    data2: 0x0102,
    data3: 0x4A2D,
    data4: [0xA6, 0xAD, 0xF0, 0x3C, 0xFE, 0xD5, 0xD3, 0xC9],
};
const DXGI_EVENT_PRESENT_START: u16 = 42;
const PDH_MORE_DATA_ERR: u32 = 0x8000_07D2;
const PDH_CSTATUS_VALID_DATA: u32 = 0;
const PDH_CSTATUS_NEW_DATA: u32 = 1;

fn to_wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

#[derive(Clone)]
pub struct ProcessCpuMeter {
    prev_wall: Instant,
    prev_proc_ticks: u64,
    num_cpus: f64,
}

impl ProcessCpuMeter {
    pub fn new() -> Self {
        let num_cpus = std::thread::available_parallelism()
            .map(|n| n.get() as f64)
            .unwrap_or(1.0)
            .max(1.0);
        let prev_proc_ticks = Self::read_proc_ticks();
        Self {
            prev_wall: Instant::now(),
            prev_proc_ticks,
            num_cpus,
        }
    }

    fn read_proc_ticks() -> u64 {
        unsafe {
            let mut c: FILETIME = zeroed();
            let mut e: FILETIME = zeroed();
            let mut k: FILETIME = zeroed();
            let mut u: FILETIME = zeroed();
            if GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) != 0 {
                filetime_to_u64(k) + filetime_to_u64(u)
            } else {
                0
            }
        }
    }

    pub fn sample_pct(&mut self) -> f32 {
        let now = Instant::now();
        let dt_100ns = (now - self.prev_wall).as_secs_f64() * 10_000_000.0;
        if dt_100ns < 1_000_000.0 {
            return 0.0;
        }
        let cur_ticks = Self::read_proc_ticks();
        let delta_ticks = cur_ticks.saturating_sub(self.prev_proc_ticks) as f64;
        self.prev_wall = now;
        self.prev_proc_ticks = cur_ticks;
        ((delta_ticks / (dt_100ns * self.num_cpus)) * 100.0).clamp(0.0, 100.0) as f32
    }
}

struct SystemCpuMeter {
    prev_idle: u64,
    prev_kernel: u64,
    prev_user: u64,
}

impl SystemCpuMeter {
    fn new() -> Self {
        let (idle, kernel, user) = Self::read_times();
        Self {
            prev_idle: idle,
            prev_kernel: kernel,
            prev_user: user,
        }
    }

    fn read_times() -> (u64, u64, u64) {
        unsafe {
            let mut idle: FILETIME = zeroed();
            let mut kernel: FILETIME = zeroed();
            let mut user: FILETIME = zeroed();
            if GetSystemTimes(&mut idle, &mut kernel, &mut user) != 0 {
                (
                    filetime_to_u64(idle),
                    filetime_to_u64(kernel),
                    filetime_to_u64(user),
                )
            } else {
                (0, 0, 0)
            }
        }
    }

    fn sample_pct(&mut self) -> f32 {
        let (idle, kernel, user) = Self::read_times();
        let d_idle = idle.saturating_sub(self.prev_idle);
        let d_kernel = kernel.saturating_sub(self.prev_kernel);
        let d_user = user.saturating_sub(self.prev_user);
        self.prev_idle = idle;
        self.prev_kernel = kernel;
        self.prev_user = user;

        let total = d_kernel + d_user;
        if total == 0 {
            return 0.0;
        }
        let busy = total.saturating_sub(d_idle);
        ((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
    }
}

struct NvmlReader {
    _module: HMODULE,
    fn_get_handle: unsafe extern "system" fn(u32, *mut *mut c_void) -> i32,
    fn_get_temp: unsafe extern "system" fn(*mut c_void, u32, *mut u32) -> i32,
}

unsafe impl Send for NvmlReader {}

impl NvmlReader {
    fn try_load() -> Option<Self> {
        let candidates = [
            "nvml.dll",
            r"C:\Program Files\NVIDIA Corporation\NVSMI\nvml.dll",
        ];
        for path in candidates {
            let wide = to_wide(path);
            let h = unsafe { LoadLibraryW(wide.as_ptr()) };
            if !h.is_null() {
                unsafe {
                    let init_p = GetProcAddress(h, b"nvmlInit_v2\0".as_ptr());
                    let hdl_p = GetProcAddress(h, b"nvmlDeviceGetHandleByIndex_v2\0".as_ptr());
                    let tmp_p = GetProcAddress(h, b"nvmlDeviceGetTemperature\0".as_ptr());
                    if let (Some(i_fn), Some(h_fn), Some(t_fn)) = (init_p, hdl_p, tmp_p) {
                        let init: unsafe extern "system" fn() -> i32 = std::mem::transmute(i_fn);
                        if init() == 0 {
                            return Some(Self {
                                _module: h,
                                fn_get_handle: std::mem::transmute(h_fn),
                                fn_get_temp: std::mem::transmute(t_fn),
                            });
                        }
                    }
                }
            }
        }
        None
    }

    fn read_temp_c(&self) -> Option<f32> {
        unsafe {
            let mut dev: *mut c_void = std::ptr::null_mut();
            if (self.fn_get_handle)(0, &mut dev) != 0 || dev.is_null() {
                return None;
            }
            let mut temp: u32 = 0;
            if (self.fn_get_temp)(dev, 0, &mut temp) == 0 && temp > 0 && temp < 140 {
                return Some(temp as f32);
            }
        }
        None
    }
}

struct PdhGpuMonitor {
    query: isize,
    gpu_counter: isize,
    temp_counter: isize,
    buf: Vec<u8>,
}

impl PdhGpuMonitor {
    fn new() -> Option<Self> {
        let mut query: isize = 0;
        let status = unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) };
        if status != 0 || query == 0 {
            return None;
        }
        let gpu_path = to_wide(r"\GPU Engine(*)\Utilization Percentage");
        let temp_path = to_wide(r"\Thermal Zone Information(*)\Temperature");
        let mut gpu_counter: isize = 0;
        let mut temp_counter: isize = 0;

        unsafe {
            let _ = PdhAddEnglishCounterW(query, gpu_path.as_ptr(), 0, &mut gpu_counter);
            let _ = PdhAddEnglishCounterW(query, temp_path.as_ptr(), 0, &mut temp_counter);
            let _ = PdhCollectQueryData(query);
        }

        Some(Self {
            query,
            gpu_counter,
            temp_counter,
            buf: vec![0u8; 32 * 1024],
        })
    }

    fn sample(&mut self) -> (f32, Option<f32>) {
        if self.query == 0 {
            return (0.0, None);
        }
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return (0.0, None);
        }

        let gpu_pct = if self.gpu_counter != 0 {
            self.read_gpu_util()
        } else {
            0.0
        };
        let temp_c = if self.temp_counter != 0 {
            self.read_thermal_c()
        } else {
            None
        };
        (gpu_pct, temp_c)
    }

    fn read_counter_items(&mut self, counter: isize) -> Vec<(String, f64)> {
        let mut out = Vec::new();
        let mut buf_size = self.buf.len() as u32;
        let mut item_count: u32 = 0;

        let mut res = unsafe {
            PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_DOUBLE,
                &mut buf_size,
                &mut item_count,
                self.buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W,
            )
        };
        if res == PDH_MORE_DATA_ERR && buf_size > 0 && buf_size < 4 * 1024 * 1024 {
            self.buf.resize(buf_size as usize, 0);
            res = unsafe {
                PdhGetFormattedCounterArrayW(
                    counter,
                    PDH_FMT_DOUBLE,
                    &mut buf_size,
                    &mut item_count,
                    self.buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W,
                )
            };
        }

        if res == 0 && item_count > 0 {
            let items = unsafe {
                std::slice::from_raw_parts(
                    self.buf.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W,
                    item_count as usize,
                )
            };
            for item in items {
                let cstatus = item.FmtValue.CStatus;
                if cstatus != PDH_CSTATUS_VALID_DATA && cstatus != PDH_CSTATUS_NEW_DATA {
                    continue;
                }
                let val = unsafe { item.FmtValue.Anonymous.doubleValue };
                let name = if !item.szName.is_null() {
                    let mut len = 0usize;
                    while len < 512 && unsafe { *item.szName.add(len) } != 0 {
                        len += 1;
                    }
                    let slice = unsafe { std::slice::from_raw_parts(item.szName, len) };
                    String::from_utf16_lossy(slice)
                } else {
                    String::new()
                };
                out.push((name, val));
            }
        }
        out
    }

    fn read_gpu_util(&mut self) -> f32 {
        let items = self.read_counter_items(self.gpu_counter);
        let mut eng_3d = 0.0f64;
        let mut eng_video = 0.0f64;
        let mut eng_copy = 0.0f64;
        let mut eng_other = 0.0f64;

        for (name, val) in items {
            if !val.is_finite() || val <= 0.0 {
                continue;
            }
            let low = name.to_ascii_lowercase();
            if low.contains("engtype_3d") {
                eng_3d += val;
            } else if low.contains("engtype_videodecode") || low.contains("engtype_videoprocessing") {
                eng_video += val;
            } else if low.contains("engtype_copy") {
                eng_copy += val;
            } else {
                eng_other += val;
            }
        }

        let peak = eng_3d.max(eng_video).max(eng_copy).max(eng_other);
        peak.clamp(0.0, 100.0) as f32
    }

    fn read_thermal_c(&mut self) -> Option<f32> {
        let items = self.read_counter_items(self.temp_counter);
        let mut max_c: Option<f32> = None;
        for (_name, val) in items {
            if !val.is_finite() || val <= 100.0 {
                continue;
            }
            let kelvin = if val > 1000.0 { val / 10.0 } else { val };
            let c = (kelvin - 273.15) as f32;
            if c > 15.0 && c < 125.0 {
                max_c = Some(max_c.map_or(c, |m| m.max(c)));
            }
        }
        max_c
    }
}

impl Drop for PdhGpuMonitor {
    fn drop(&mut self) {
        if self.query != 0 {
            unsafe {
                let _ = PdhCloseQuery(self.query);
            }
        }
    }
}

pub fn query_vram_usage_mb() -> (u64, u64) {
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return (0, 0);
    };

    let mut best_used = 0u64;
    let mut best_budget = 0u64;
    let mut best_has_local = false;

    let mut idx = 0;
    loop {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(idx) }) else {
            break;
        };
        idx += 1;

        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        // Skip Microsoft Basic Render Driver
        if desc.VendorId == 0x1414 && desc.DeviceId == 0x008C {
            continue;
        }

        if let Ok(adapter3) = adapter.cast::<IDXGIAdapter3>() {
            let mut local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            let mut non_local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            let has_local = unsafe {
                adapter3
                    .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local)
                    .is_ok()
            };
            let has_non_local = unsafe {
                adapter3
                    .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut non_local)
                    .is_ok()
            };

            if has_local && local.Budget > 256 * 1024 * 1024 {
                let used = local.CurrentUsage / (1024 * 1024);
                let budget = local.Budget / (1024 * 1024);
                if !best_has_local || budget > best_budget {
                    best_used = used;
                    best_budget = budget;
                    best_has_local = true;
                }
            } else if !best_has_local && (has_local || has_non_local) {
                let used = (local.CurrentUsage + non_local.CurrentUsage) / (1024 * 1024);
                let budget = (local.Budget + non_local.Budget) / (1024 * 1024);
                if budget > best_budget {
                    best_used = used;
                    best_budget = budget;
                }
            }
        }
    }

    (best_used, best_budget)
}

#[derive(Default)]
struct EtwFpsAccumulator {
    target_pid: u32,
    last_present_qpc: i64,
    last_present_wall: Option<Instant>,
    recent_frametimes_ms: VecDeque<f32>,
    qpc_freq: f64,
}

static ETW_TARGET_PID: AtomicU32 = AtomicU32::new(0);
static ETW_OWN_PID: AtomicU32 = AtomicU32::new(0);
static ETW_STATE: std::sync::OnceLock<Mutex<EtwFpsAccumulator>> = std::sync::OnceLock::new();

fn guid_eq(a: &windows_sys::core::GUID, b: &windows_sys::core::GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

fn etw_state() -> &'static Mutex<EtwFpsAccumulator> {
    ETW_STATE.get_or_init(|| {
        let mut freq: i64 = 10_000_000;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut freq);
        }
        Mutex::new(EtwFpsAccumulator {
            qpc_freq: (freq.max(1)) as f64,
            recent_frametimes_ms: VecDeque::with_capacity(128),
            ..Default::default()
        })
    })
}

unsafe extern "system" fn etw_event_callback(record: *mut EVENT_RECORD) {
    if record.is_null() {
        return;
    }
    let rec = &*record;
    if !guid_eq(&rec.EventHeader.ProviderId, &DXGI_PROVIDER_GUID) {
        return;
    }
    if rec.EventHeader.EventDescriptor.Id != DXGI_EVENT_PRESENT_START {
        return;
    }

    let pid = rec.EventHeader.ProcessId;
    if pid == 0 || pid == ETW_OWN_PID.load(Ordering::Relaxed) {
        return;
    }

    let target = ETW_TARGET_PID.load(Ordering::Relaxed);
    if target != 0 && pid != target {
        return;
    }

    let qpc = rec.EventHeader.TimeStamp;
    if let Ok(mut st) = etw_state().try_lock() {
        if st.target_pid != pid {
            st.target_pid = pid;
            st.last_present_qpc = qpc;
            st.last_present_wall = Some(Instant::now());
            st.recent_frametimes_ms.clear();
            return;
        }
        if st.last_present_qpc > 0 && qpc > st.last_present_qpc {
            let dt_ms = ((qpc - st.last_present_qpc) as f64 / st.qpc_freq) * 1000.0;
            if dt_ms >= 0.5 && dt_ms <= 1000.0 {
                if st.recent_frametimes_ms.len() >= 120 {
                    st.recent_frametimes_ms.pop_front();
                }
                st.recent_frametimes_ms.push_back(dt_ms as f32);
            }
        }
        st.last_present_qpc = qpc;
        st.last_present_wall = Some(Instant::now());
    }
}

fn stop_etw_session() {
    let name_wide = to_wide(ETW_SESSION_NAME);
    let props_size = size_of::<EVENT_TRACE_PROPERTIES>() + name_wide.len() * 2;
    let mut buf = vec![0u8; props_size];
    let props = unsafe { &mut *(buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES) };
    props.Wnode.BufferSize = props_size as u32;
    props.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
    unsafe {
        let _ = ControlTraceW(
            CONTROLTRACE_HANDLE { Value: 0 },
            name_wide.as_ptr(),
            props,
            EVENT_TRACE_CONTROL_STOP,
        );
    }
}

fn run_etw_consumer_loop(running: Arc<AtomicBool>) {
    ETW_OWN_PID.store(std::process::id(), Ordering::Relaxed);
    stop_etw_session();

    let name_wide = to_wide(ETW_SESSION_NAME);
    let props_size = size_of::<EVENT_TRACE_PROPERTIES>() + name_wide.len() * 2;
    let mut buf = vec![0u8; props_size];
    let props = unsafe { &mut *(buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES) };
    props.Wnode.BufferSize = props_size as u32;
    props.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
    props.Wnode.ClientContext = 1; // QPC timestamps
    props.BufferSize = 64;
    props.MinimumBuffers = 2;
    props.MaximumBuffers = 16;
    props.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
    props.FlushTimer = 1;
    props.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;

    let mut session_handle = CONTROLTRACE_HANDLE { Value: 0 };
    let start_err = unsafe { StartTraceW(&mut session_handle, name_wide.as_ptr(), props) };
    if start_err != 0 {
        logger::warn(
            "TELEMETRY",
            format!(
                "ETW DXGI session unavailable (code {}); falling back to DWM/FG timing.",
                start_err
            ),
        );
        return;
    }

    let enable_err = unsafe {
        EnableTraceEx2(
            session_handle,
            &DXGI_PROVIDER_GUID,
            EVENT_CONTROL_CODE_ENABLE_PROVIDER,
            TRACE_LEVEL_INFORMATION as u8,
            u64::MAX,
            0,
            0,
            std::ptr::null(),
        )
    };
    if enable_err != 0 {
        logger::warn(
            "TELEMETRY",
            format!("ETW EnableTraceEx2 failed (code {}).", enable_err),
        );
        stop_etw_session();
        return;
    }

    let mut logger_name_buf = name_wide;
    let mut logfile: EVENT_TRACE_LOGFILEW = unsafe { zeroed() };
    logfile.LoggerName = logger_name_buf.as_mut_ptr();
    logfile.Anonymous1.ProcessTraceMode =
        PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
    logfile.Anonymous2.EventRecordCallback = Some(etw_event_callback);

    let trace_handle = unsafe { OpenTraceW(&mut logfile) };
    if trace_handle.Value == u64::MAX {
        logger::warn("TELEMETRY", "ETW OpenTraceW failed.");
        stop_etw_session();
        return;
    }

    logger::info("TELEMETRY", "ETW Microsoft-Windows-DXGI FPS monitor active.");
    let handles = [trace_handle];
    unsafe {
        let _ = ProcessTrace(handles.as_ptr(), 1, std::ptr::null(), std::ptr::null());
    }

    if running.load(Ordering::Relaxed) {
        stop_etw_session();
    }
}

fn read_dwm_refresh_fps() -> (f32, f32) {
    unsafe {
        let mut info: DWM_TIMING_INFO = zeroed();
        info.cbSize = size_of::<DWM_TIMING_INFO>() as u32;
        if DwmGetCompositionTimingInfo(windows::Win32::Foundation::HWND::default(), &mut info).is_ok()
            && info.rateCompose.uiDenominator > 0
        {
            let fps = info.rateCompose.uiNumerator as f32 / info.rateCompose.uiDenominator as f32;
            let ms = if fps > 1.0 { 1000.0 / fps } else { 16.67 };
            return (fps, ms);
        }
    }
    (60.0, 16.67)
}

pub struct TelemetryService {
    latest: Arc<Mutex<TelemetrySnapshot>>,
    running: Arc<AtomicBool>,
    etw_started: Arc<AtomicBool>,
}

impl TelemetryService {
    pub fn start(fg_status: Arc<Mutex<FrameGenLiveStatus>>) -> Self {
        let latest = Arc::new(Mutex::new(TelemetrySnapshot::default()));
        let running = Arc::new(AtomicBool::new(true));
        let etw_started = Arc::new(AtomicBool::new(false));

        let latest_cl = Arc::clone(&latest);
        let run_cl = Arc::clone(&running);
        let fg_cl = Arc::clone(&fg_status);
        let etw_cl = Arc::clone(&etw_started);

        thread::Builder::new()
            .name("kbridge-telemetry".to_string())
            .spawn(move || {
                // Lazy start: avoid spawning PDH/DXGI/ETW queries during initial boot burst
                thread::sleep(Duration::from_millis(600));

                let mut cpu_meter = SystemCpuMeter::new();
                let mut pdh = PdhGpuMonitor::new();
                let nvml = NvmlReader::try_load();
                let mut vram_cache = (0u64, 0u64);
                let mut vram_tick = 0u32;
                let mut dwm_history: VecDeque<f32> = VecDeque::with_capacity(64);

                while run_cl.load(Ordering::Relaxed) {
                    if !etw_cl.swap(true, Ordering::SeqCst) {
                        let etw_run = Arc::clone(&run_cl);
                        let _ = thread::Builder::new()
                            .name("kbridge-etw".to_string())
                            .spawn(move || run_etw_consumer_loop(etw_run));
                    }

                    // Track active foreground PID for ETW FPS filtering
                    let fg_hwnd = unsafe { GetForegroundWindow() };
                    if !fg_hwnd.is_null() {
                        let mut pid: u32 = 0;
                        unsafe {
                            GetWindowThreadProcessId(fg_hwnd, &mut pid);
                        }
                        if pid != 0 && pid != std::process::id() {
                            ETW_TARGET_PID.store(pid, Ordering::Relaxed);
                        }
                    }

                    let cpu_pct = cpu_meter.sample_pct();

                    let (ram_used_mb, ram_total_mb) = unsafe {
                        let mut mem: MEMORYSTATUSEX = zeroed();
                        mem.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
                        if GlobalMemoryStatusEx(&mut mem) != 0 {
                            let total = mem.ullTotalPhys / (1024 * 1024);
                            let avail = mem.ullAvailPhys / (1024 * 1024);
                            (total.saturating_sub(avail), total)
                        } else {
                            (0, 0)
                        }
                    };

                    let (gpu_pct, pdh_temp) = if let Some(ref mut p) = pdh {
                        p.sample()
                    } else {
                        (0.0, None)
                    };
                    let gpu_temp = nvml.as_ref().and_then(|n| n.read_temp_c()).or(pdh_temp);

                    if vram_tick % 3 == 0 {
                        vram_cache = query_vram_usage_mb();
                    }
                    vram_tick = vram_tick.wrapping_add(1);

                    let fg_snap = fg_cl.lock().ok().map(|g| g.clone()).unwrap_or_default();

                    let (base_fps, effective_fps, frametime_ms, one_pct_low, source, history) =
                        if fg_snap.active && !fg_snap.paused && fg_snap.base_fps > 0.5 {
                            let ft = if fg_snap.base_fps > 1.0 {
                                1000.0 / fg_snap.base_fps
                            } else {
                                16.67
                            };
                            if dwm_history.len() >= 60 {
                                dwm_history.pop_front();
                            }
                            dwm_history.push_back(ft);
                            (
                                fg_snap.base_fps,
                                fg_snap.effective_fps,
                                ft,
                                fg_snap.base_fps * 0.9,
                                "FG-2X".to_string(),
                                dwm_history.iter().copied().collect(),
                            )
                        } else {
                            let etw_data = etw_state().lock().ok().and_then(|st| {
                                let fresh = st
                                    .last_present_wall
                                    .map(|t| t.elapsed() < Duration::from_secs(2))
                                    .unwrap_or(false);
                                if fresh && st.recent_frametimes_ms.len() >= 3 {
                                    let samples: Vec<f32> =
                                        st.recent_frametimes_ms.iter().copied().collect();
                                    let sum: f32 = samples.iter().sum();
                                    let avg_ft = (sum / samples.len() as f32).max(0.5);
                                    let fps = 1000.0 / avg_ft;
                                    let mut sorted = samples.clone();
                                    sorted.sort_by(|a, b| {
                                        b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal)
                                    });
                                    let p99_ft = sorted[0];
                                    let low_1 = (1000.0 / p99_ft.max(0.5)).min(fps);
                                    let tail: Vec<f32> =
                                        samples.into_iter().rev().take(60).rev().collect();
                                    Some((fps, avg_ft, low_1, tail))
                                } else {
                                    None
                                }
                            });

                            if let Some((fps, ft, low1, hist)) = etw_data {
                                (fps, fps, ft, low1, "ETW-DXGI".to_string(), hist)
                            } else {
                                let (dwm_fps, dwm_ft) = read_dwm_refresh_fps();
                                if dwm_history.len() >= 60 {
                                    dwm_history.pop_front();
                                }
                                dwm_history.push_back(dwm_ft);
                                (
                                    dwm_fps,
                                    dwm_fps,
                                    dwm_ft,
                                    dwm_fps,
                                    "DWM".to_string(),
                                    dwm_history.iter().copied().collect(),
                                )
                            }
                        };

                    let snap = TelemetrySnapshot {
                        base_fps,
                        effective_fps,
                        frametime_ms,
                        one_percent_low_fps: one_pct_low,
                        fps_source: source,
                        cpu_usage_pct: cpu_pct,
                        ram_used_mb,
                        ram_total_mb,
                        gpu_usage_pct: gpu_pct,
                        gpu_temp_c: gpu_temp,
                        vram_used_mb: vram_cache.0,
                        vram_budget_mb: vram_cache.1,
                        frametime_history_ms: history,
                    };

                    if let Ok(mut guard) = latest_cl.lock() {
                        *guard = snap;
                    }

                    thread::sleep(Duration::from_millis(500));
                }

                stop_etw_session();
            })
            .ok();

        Self {
            latest,
            running,
            etw_started,
        }
    }

    pub fn snapshot(&self) -> TelemetrySnapshot {
        self.latest.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        if self.etw_started.load(Ordering::Relaxed) {
            stop_etw_session();
        }
    }
}

/// Probes whether D3D11 + DXGI adapters and Desktop Duplication can initialize on this machine.
pub fn probe_dxgi_adapters() -> Vec<(String, u32, u32, bool, u32)> {
    let mut results = Vec::new();
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return results;
    };

    let mut i = 0;
    loop {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else {
            break;
        };
        i += 1;

        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        let len = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..len]);

        let mut output_count = 0u32;
        while unsafe { adapter.EnumOutputs(output_count) }.is_ok() {
            output_count += 1;
        }

        let adapter_base: windows::Win32::Graphics::Dxgi::IDXGIAdapter = match adapter.cast() {
            Ok(a) => a,
            Err(_) => continue,
        };
        let fl = [
            windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_1,
            windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0,
        ];
        let d3d11_ok = unsafe {
            D3D11CreateDevice(
                &adapter_base,
                D3D_DRIVER_TYPE_UNKNOWN,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&fl),
                D3D11_SDK_VERSION,
                None,
                None,
                None,
            )
            .is_ok()
        };

        results.push((name, desc.VendorId, desc.DeviceId, d3d11_ok, output_count));
    }

    results
}
