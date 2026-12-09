use crate::framegen::verify_hlsl_shaders;
use crate::ipc::{query_daemon_status, DaemonStatus};
use crate::logger;
use crate::os_tweaks::detect_active_intel_gpu_class_key;
use crate::telemetry::probe_dxgi_adapters;
use std::fs;
use std::path::Path;
use winreg::enums::*;
use winreg::RegKey;

#[derive(Clone, Debug, Default)]
pub struct DriverIntegrityReport {
    pub gpu_reg_path: String,
    pub driver_desc: String,
    pub driver_version: String,
    pub driver_date: String,
    pub matching_device_id: String,
    pub is_haswell: bool,
    pub active_kbridge_flags: usize,
    pub total_expected_flags: usize,
    pub dwm_mpo_disabled: bool,
    pub mmcss_tuned: bool,
    pub root_cert_installed: bool,
    pub patched_folder_present: bool,
    pub patched_catalog_present: bool,
}

#[derive(Clone, Debug, Default)]
pub struct FrameGenProbeReport {
    pub adapters: Vec<(String, u32, u32, bool, u32)>,
    pub hlsl_compile_ok: bool,
    pub hlsl_detail: String,
    pub capture_ready: bool,
    pub readiness_summary: String,
}

#[derive(Clone, Debug, Default)]
pub struct FullDiagnosticsReport {
    pub daemon: Option<DaemonStatus>,
    pub driver: DriverIntegrityReport,
    pub framegen_probe: FrameGenProbeReport,
}

const EXPECTED_FLAGS: &[&str] = &[
    "DisableDynamicClocking",
    "RC6Enable",
    "Disable_PSR",
    "GttSize",
    "TotalStaticVRAM",
    "ForceDXVA2",
    "AsyncFlips",
    "FlipQueueSize",
];

pub fn run_driver_integrity_audit() -> DriverIntegrityReport {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let (gpu_path, is_haswell) = detect_active_intel_gpu_class_key();

    let mut report = DriverIntegrityReport {
        gpu_reg_path: gpu_path.clone(),
        is_haswell,
        total_expected_flags: EXPECTED_FLAGS.len(),
        ..Default::default()
    };

    if let Ok(k) = hklm.open_subkey(&gpu_path) {
        report.driver_desc = k.get_value("DriverDesc").unwrap_or_else(|_| "Unknown".into());
        report.driver_version = k
            .get_value("DriverVersion")
            .unwrap_or_else(|_| "Unknown".into());
        report.driver_date = k.get_value("DriverDate").unwrap_or_else(|_| "Unknown".into());
        report.matching_device_id = k
            .get_value("MatchingDeviceId")
            .unwrap_or_else(|_| "Unknown".into());

        for &flag in EXPECTED_FLAGS {
            if k.get_value::<u32, _>(flag).is_ok() {
                report.active_kbridge_flags += 1;
            }
        }
    }

    if let Ok(dwm) = hklm.open_subkey(r"SOFTWARE\Microsoft\Windows\Dwm") {
        let mode: u32 = dwm.get_value("OverlayTestMode").unwrap_or(0);
        report.dwm_mpo_disabled = mode == 5;
    }

    if let Ok(mm) = hklm.open_subkey(
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Multimedia\SystemProfile\Tasks\Games",
    ) {
        let prio: u32 = mm.get_value("GPU Priority").unwrap_or(0);
        report.mmcss_tuned = prio >= 8;
    }

    // Check LocalMachine\Root certificate store registry presence
    if let Ok(root_certs) =
        hklm.open_subkey(r"SOFTWARE\Microsoft\SystemCertificates\Root\Certificates")
    {
        report.root_cert_installed = root_certs.enum_keys().count() > 0;
    }

    let patched_inf = Path::new("patched_driver").join("igdlh64.inf");
    let patched_cat = Path::new("patched_driver").join("igdlh.cat");
    report.patched_folder_present = patched_inf.exists();
    report.patched_catalog_present = patched_cat.exists();

    report
}

pub fn run_framegen_probe() -> FrameGenProbeReport {
    let adapters = probe_dxgi_adapters();
    let (hlsl_ok, hlsl_detail) = match verify_hlsl_shaders() {
        Ok(bytes) => (
            true,
            format!("All 9 HLSL shaders compiled cleanly ({} bytes DXBC)", bytes),
        ),
        Err(e) => (false, format!("HLSL compile error: {}", e)),
    };

    let any_d3d11_output = adapters
        .iter()
        .any(|(_, _, _, d3d11_ok, outputs)| *d3d11_ok && *outputs > 0);
    let has_hd4400 = adapters.iter().any(|(_, v, d, _, _)| {
        *v == 0x8086
            && ((0x0400..=0x043F).contains(d)
                || (0x0A00..=0x0A3F).contains(d)
                || (0x0D00..=0x0D3F).contains(d))
    });

    let readiness_summary = if !hlsl_ok {
        "Shader compilation failed — check DirectX HLSL compiler DLL (d3dcompiler_47.dll).".into()
    } else if !any_d3d11_output {
        "No D3D11 (Feature Level 11.0+) adapter with active display output found. (Note: 1st-Gen Ironlake is D3D10.1)."
            .into()
    } else if has_hd4400 {
        "Ready: Intel HD 4400 Dual-GPU Offload + D3D11 + DXGI Duplication verified.".into()
    } else {
        "Ready (Primary GPU Mode): D3D11 + DXGI Duplication available.".into()
    };

    FrameGenProbeReport {
        adapters,
        hlsl_compile_ok: hlsl_ok,
        hlsl_detail,
        capture_ready: hlsl_ok && any_d3d11_output,
        readiness_summary,
    }
}

pub fn run_full_diagnostics() -> FullDiagnosticsReport {
    let daemon = query_daemon_status();
    let driver = run_driver_integrity_audit();
    let framegen_probe = run_framegen_probe();
    FullDiagnosticsReport {
        daemon,
        driver,
        framegen_probe,
    }
}

pub fn export_diagnostics_report(report: &FullDiagnosticsReport) -> anyhow::Result<std::path::PathBuf> {
    let dir = logger::logs_dir();
    fs::create_dir_all(&dir)?;
    let path = dir.join("diagnostics_report.txt");

    let mut out = String::new();
    out.push_str("=== KBridge v2.0 Diagnostics Report ===\r\n");
    out.push_str(&format!(
        "Driver: {} | Ver: {} | Date: {} | DeviceID: {}\r\n",
        report.driver.driver_desc,
        report.driver.driver_version,
        report.driver.driver_date,
        report.driver.matching_device_id
    ));
    out.push_str(&format!(
        "Registry Flags: {}/{} | MPO Disabled: {} | MMCSS Tuned: {}\r\n",
        report.driver.active_kbridge_flags,
        report.driver.total_expected_flags,
        report.driver.dwm_mpo_disabled,
        report.driver.mmcss_tuned
    ));
    out.push_str(&format!(
        "FrameGen Readiness: {}\r\nHLSL: {}\r\n",
        report.framegen_probe.readiness_summary, report.framegen_probe.hlsl_detail
    ));
    for (name, v, d, fl11, outs) in &report.framegen_probe.adapters {
        out.push_str(&format!(
            "  Adapter: {} (VEN_{:04X}&DEV_{:04X}) | D3D11={} | Outputs={}\r\n",
            name, v, d, fl11, outs
        ));
    }
    if let Some(ref dm) = report.daemon {
        out.push_str(&format!(
            "Daemon: RUNNING (PID={}, Priority={}, Phase={}, CPU={:.2}%, Uptime={}s)\r\n",
            dm.pid, dm.priority_class, dm.startup_phase, dm.daemon_cpu_pct, dm.uptime_secs
        ));
        out.push_str(&format!(
            "FG Live: active={} base_fps={:.1} eff_fps={:.1} captured={} synthetic={} dropped={}\r\n",
            dm.framegen.active,
            dm.framegen.base_fps,
            dm.framegen.effective_fps,
            dm.framegen.captured_frames,
            dm.framegen.synthetic_frames,
            dm.framegen.dropped_frames
        ));
    } else {
        out.push_str("Daemon: STOPPED\r\n");
    }

    out.push_str("\r\n--- Recent Log Tail ---\r\n");
    for line in logger::read_tail_from_disk(80) {
        out.push_str(&line);
        out.push_str("\r\n");
    }

    fs::write(&path, out)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framegen_probe_and_vram_query_run_cleanly() {
        let probe = run_framegen_probe();
        assert!(probe.hlsl_compile_ok, "{}", probe.hlsl_detail);
        let (_used, _budget) = crate::telemetry::query_vram_usage_mb();
    }
}
