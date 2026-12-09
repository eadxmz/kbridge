use crate::config::{FrameGenEngine, FrameGenLatency};
use serde::{Deserialize, Serialize};
use std::os::windows::ffi::OsStrExt;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE,
    PIPE_TYPE_MESSAGE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

pub const PIPE_NAME: &str = r"\\.\pipe\KBridgeDaemonV2";
const ERROR_PIPE_CONNECTED: u32 = 535;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum DaemonCommand {
    Ping,
    GetStatus,
    ReloadConfig,
    ToggleOverlay,
    SetOverlayEnabled(bool),
    StartFrameGen {
        engine: FrameGenEngine,
        latency: FrameGenLatency,
    },
    StopFrameGen,
    ApplyColor,
    SwitchGpuProfile {
        overdrive: bool,
    },
    Shutdown,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FrameGenLiveStatus {
    pub active: bool,
    pub paused: bool,
    pub engine_label: String,
    pub latency_label: String,
    pub adapter_name: String,
    pub offload_mode: String,
    pub capture_resolution: String,
    pub base_fps: f32,
    pub effective_fps: f32,
    pub avg_capture_ms: f32,
    pub avg_synth_ms: f32,
    pub captured_frames: u64,
    pub synthetic_frames: u64,
    pub presented_frames: u64,
    pub dropped_frames: u64,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TelemetrySnapshot {
    pub base_fps: f32,
    pub effective_fps: f32,
    pub frametime_ms: f32,
    pub one_percent_low_fps: f32,
    pub fps_source: String,
    pub cpu_usage_pct: f32,
    pub ram_used_mb: u64,
    pub ram_total_mb: u64,
    pub gpu_usage_pct: f32,
    pub gpu_temp_c: Option<f32>,
    pub vram_used_mb: u64,
    pub vram_budget_mb: u64,
    pub frametime_history_ms: Vec<f32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub running: bool,
    pub pid: u32,
    pub version: String,
    pub priority_class: String,
    pub startup_phase: String,
    pub uptime_secs: u64,
    pub daemon_cpu_pct: f32,
    pub hooked_process: String,
    pub active_profile: Option<String>,
    pub overlay_enabled: bool,
    pub timer_05ms_active: bool,
    pub framegen: FrameGenLiveStatus,
    pub telemetry: TelemetrySnapshot,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum DaemonResponse {
    Ack { ok: bool, message: String },
    Status(DaemonStatus),
}

fn to_wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub fn send_command(cmd: &DaemonCommand) -> Option<DaemonResponse> {
    let pipe_wide = to_wide(PIPE_NAME);
    let h = unsafe {
        CreateFileW(
            pipe_wide.as_ptr(),
            FILE_GENERIC_READ | FILE_GENERIC_WRITE,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        return None;
    }

    let payload = serde_json::to_vec(cmd).ok()?;
    let mut written: u32 = 0;
    let ok = unsafe {
        WriteFile(
            h,
            payload.as_ptr(),
            payload.len() as u32,
            &mut written,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        unsafe { CloseHandle(h) };
        return None;
    }

    let mut buf = vec![0u8; 32768];
    let mut read: u32 = 0;
    let read_ok = unsafe {
        ReadFile(
            h,
            buf.as_mut_ptr(),
            buf.len() as u32,
            &mut read,
            std::ptr::null_mut(),
        )
    };
    unsafe { CloseHandle(h) };

    if read_ok == 0 || read == 0 {
        return None;
    }
    serde_json::from_slice::<DaemonResponse>(&buf[..read as usize]).ok()
}

pub fn is_daemon_running() -> bool {
    matches!(
        send_command(&DaemonCommand::Ping),
        Some(DaemonResponse::Ack { ok: true, .. })
    )
}

pub fn query_daemon_status() -> Option<DaemonStatus> {
    match send_command(&DaemonCommand::GetStatus) {
        Some(DaemonResponse::Status(s)) => Some(s),
        _ => None,
    }
}

pub fn run_pipe_server<F>(handler: F)
where
    F: Fn(DaemonCommand) -> DaemonResponse + Send + Sync + 'static,
{
    let pipe_wide = to_wide(PIPE_NAME);
    loop {
        let h: HANDLE = unsafe {
            CreateNamedPipeW(
                pipe_wide.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                32768,
                8192,
                0,
                std::ptr::null(),
            )
        };
        if h == INVALID_HANDLE_VALUE || h.is_null() {
            std::thread::sleep(std::time::Duration::from_millis(500));
            continue;
        }

        let connected = unsafe { ConnectNamedPipe(h, std::ptr::null_mut()) };
        if connected == 0 {
            let err = unsafe { GetLastError() };
            if err != ERROR_PIPE_CONNECTED {
                unsafe { CloseHandle(h) };
                std::thread::sleep(std::time::Duration::from_millis(100));
                continue;
            }
        }

        let mut buf = vec![0u8; 8192];
        let mut read: u32 = 0;
        let read_ok = unsafe {
            ReadFile(
                h,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut read,
                std::ptr::null_mut(),
            )
        };

        if read_ok != 0 && read > 0 {
            if let Ok(cmd) = serde_json::from_slice::<DaemonCommand>(&buf[..read as usize]) {
                let is_shutdown = matches!(cmd, DaemonCommand::Shutdown);
                let resp = handler(cmd);
                if let Ok(out) = serde_json::to_vec(&resp) {
                    let mut written: u32 = 0;
                    unsafe {
                        WriteFile(
                            h,
                            out.as_ptr(),
                            out.len() as u32,
                            &mut written,
                            std::ptr::null_mut(),
                        );
                        FlushFileBuffers(h);
                    }
                }
                unsafe {
                    DisconnectNamedPipe(h);
                    CloseHandle(h);
                }
                if is_shutdown {
                    break;
                }
                continue;
            }
        }

        unsafe {
            DisconnectNamedPipe(h);
            CloseHandle(h);
        }
    }
}
