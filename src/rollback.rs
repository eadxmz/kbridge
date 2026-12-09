use crate::color::restore_windows_color_defaults;
use crate::config::AppConfig;
use crate::daemon::switch_gpu_profile;
use crate::logger;
use crate::os_tweaks::detect_active_intel_gpu_class_key;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use winreg::enums::*;
use winreg::RegKey;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RegistrySnapshot {
    pub captured_at: String,
    pub gpu_class_path: String,
    pub gpu_dwords: BTreeMap<String, Option<u32>>,
    pub dwm_overlay_test_mode: Option<u32>,
    pub dwm_overlay_min_fps: Option<u32>,
    pub game_dvr_enabled: Option<u32>,
    pub enable_transparency: Option<u32>,
    pub sys_responsiveness: Option<u32>,
}

pub fn snapshot_path() -> PathBuf {
    logger::app_data_dir().join("backup_snapshot.json")
}

const GPU_AUDIT_KEYS: &[&str] = &[
    "DisableDynamicClocking",
    "ForceRenderPState",
    "RC6Enable",
    "PowerGatingEnabled",
    "EnableMidGfxPowerSaving",
    "ACUserPreferencePolicy",
    "DCUserPreferencePolicy",
    "TurboBoostEnable",
    "DisplayPowerSavingTechnology",
    "Disable_PSR",
    "PsrDisable",
    "FeatureTestControl",
    "IncreaseFixedSegment",
    "ForceGTTCacheable",
    "DisableTiledMemory",
    "EnableDynamicMemoryAllocation",
    "GttSize",
    "TotalStaticVRAM",
    "Disable_OverlayDSQualityEnhancement",
    "DisableVideoPostProcessing",
    "SmoothVideo",
    "TotalColorCorrection",
    "MediaDecodePriority",
    "ForceDXVA2",
    "AdaptiveVsyncEnable",
    "AsyncFlips",
    "FlipQueueSize",
    "D3D_FlipInterval",
    "EnableVP9HybridDecode",
    "ShaderCache",
    "EnableHardwareScheduling",
];

fn read_opt_u32(key: &RegKey, name: &str) -> Option<u32> {
    key.get_value::<u32, _>(name).ok()
}

/// Captures current registry values once before KBridge applies driver/OS tweaks.
pub fn ensure_pre_patch_snapshot() -> Result<()> {
    let path = snapshot_path();
    if path.exists() {
        return Ok(());
    }

    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (gpu_path, _) = detect_active_intel_gpu_class_key();

    let mut gpu_dwords = BTreeMap::new();
    if let Ok(gpu_key) = hklm.open_subkey(&gpu_path) {
        for &name in GPU_AUDIT_KEYS {
            gpu_dwords.insert(name.to_string(), read_opt_u32(&gpu_key, name));
        }
    }

    let dwm = hklm.open_subkey(r"SOFTWARE\Microsoft\Windows\Dwm").ok();
    let game_cfg = hkcu.open_subkey(r"System\GameConfigStore").ok();
    let personalize = hkcu
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .ok();
    let sys_prof = hklm
        .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Multimedia\SystemProfile")
        .ok();

    let snap = RegistrySnapshot {
        captured_at: format!("{:?}", std::time::SystemTime::now()),
        gpu_class_path: gpu_path,
        gpu_dwords,
        dwm_overlay_test_mode: dwm.as_ref().and_then(|k| read_opt_u32(k, "OverlayTestMode")),
        dwm_overlay_min_fps: dwm.as_ref().and_then(|k| read_opt_u32(k, "OverlayMinFPS")),
        game_dvr_enabled: game_cfg.as_ref().and_then(|k| read_opt_u32(k, "GameDVR_Enabled")),
        enable_transparency: personalize
            .as_ref()
            .and_then(|k| read_opt_u32(k, "EnableTransparency")),
        sys_responsiveness: sys_prof
            .as_ref()
            .and_then(|k| read_opt_u32(k, "SystemResponsiveness")),
    };

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, serde_json::to_string_pretty(&snap)?)?;
    logger::info(
        "ROLLBACK",
        format!("Saved pre-patch registry snapshot to {}", path.display()),
    );
    Ok(())
}

/// Restores saved registry tweaks / stock defaults without harming the active display driver.
pub fn safe_rollback_tweaks_and_settings() -> Result<String> {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let mut actions = Vec::new();

    if let Ok(raw) = fs::read_to_string(snapshot_path()) {
        if let Ok(snap) = serde_json::from_str::<RegistrySnapshot>(&raw) {
            if let Ok((gpu_key, _)) = hklm.create_subkey(&snap.gpu_class_path) {
                for (name, old_val) in &snap.gpu_dwords {
                    match old_val {
                        Some(v) => {
                            let _ = gpu_key.set_value(name, v);
                        }
                        None => {
                            let _ = gpu_key.delete_value(name);
                        }
                    }
                }
                actions.push("Restored GPU class registry flags from snapshot");
            }
            if let Ok((dwm, _)) = hklm.create_subkey(r"SOFTWARE\Microsoft\Windows\Dwm") {
                match snap.dwm_overlay_test_mode {
                    Some(v) => {
                        let _ = dwm.set_value("OverlayTestMode", &v);
                    }
                    None => {
                        let _ = dwm.delete_value("OverlayTestMode");
                    }
                }
                match snap.dwm_overlay_min_fps {
                    Some(v) => {
                        let _ = dwm.set_value("OverlayMinFPS", &v);
                    }
                    None => {
                        let _ = dwm.delete_value("OverlayMinFPS");
                    }
                }
                actions.push("Restored DWM MPO settings");
            }
            if let Ok((game_cfg, _)) = hkcu.create_subkey(r"System\GameConfigStore") {
                if let Some(v) = snap.game_dvr_enabled {
                    let _ = game_cfg.set_value("GameDVR_Enabled", &v);
                }
            }
            if let Ok((pers, _)) =
                hkcu.create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
            {
                let val = snap.enable_transparency.unwrap_or(1);
                let _ = pers.set_value("EnableTransparency", &val);
            }
        }
    } else {
        // Fallback: switch GPU to Eco stock profile & enable transparency
        let _ = switch_gpu_profile(false, &Default::default());
        if let Ok((dwm, _)) = hklm.create_subkey(r"SOFTWARE\Microsoft\Windows\Dwm") {
            let _ = dwm.delete_value("OverlayTestMode");
        }
        if let Ok((pers, _)) =
            hkcu.create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        {
            let _ = pers.set_value("EnableTransparency", &1u32);
        }
        actions.push("Reverted GPU profile to ECO & restored DWM defaults");
    }

    // Re-enable Windows Color Calibration, Balanced Power Plan, Dynamic Tick, and SysMain
    restore_windows_color_defaults();
    let _ = Command::new("powercfg")
        .args(["/SETACTIVE", "381b4222-f694-41f0-9685-ff5bb260df2e"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let _ = Command::new("bcdedit")
        .args(["/deletevalue", "disabledynamictick"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let _ = Command::new("sc")
        .args(["config", "SysMain", "start=", "auto"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    // Remove startup tasks
    for task in ["KBridgeOptDaemon", "KBridgeDaemonV2"] {
        let _ = Command::new("schtasks")
            .args(["/Delete", "/TN", task, "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    actions.push("Restored Color Calibration, Balanced Power Plan, and removed startup tasks");

    let cfg = AppConfig::default();
    cfg.save()?;
    actions.push("Reset config.json to clean defaults");

    let summary = actions.join("; ");
    logger::info("ROLLBACK", &summary);
    Ok(summary)
}
