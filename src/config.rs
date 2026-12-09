use crate::color::ColorConfig;
use crate::logger;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrameGenEngine {
    PyramidOpticalFlow,
    UltraLiteLucasKanade,
    AdaptiveVideoSmoother,
}

impl Default for FrameGenEngine {
    fn default() -> Self {
        Self::PyramidOpticalFlow
    }
}

impl FrameGenEngine {
    pub fn label(self) -> &'static str {
        match self {
            Self::PyramidOpticalFlow => "Pyramid Optical Flow (2x)",
            Self::UltraLiteLucasKanade => "Ultra-Lite Lucas-Kanade (2x)",
            Self::AdaptiveVideoSmoother => "Adaptive Video Smoother (60fps)",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrameGenLatency {
    ZeroLagExtrapolation,
    ClassicInterpolation,
}

impl Default for FrameGenLatency {
    fn default() -> Self {
        Self::ZeroLagExtrapolation
    }
}

impl FrameGenLatency {
    pub fn label(self) -> &'static str {
        match self {
            Self::ZeroLagExtrapolation => "ZeroLag-X Extrapolation (0-Hold)",
            Self::ClassicInterpolation => "Classic Interpolation (1-Hold)",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OverlayCorner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Default for OverlayCorner {
    fn default() -> Self {
        Self::TopLeft
    }
}

impl OverlayCorner {
    pub fn label(self) -> &'static str {
        match self {
            Self::TopLeft => "Top-Left",
            Self::TopRight => "Top-Right",
            Self::BottomLeft => "Bottom-Left",
            Self::BottomRight => "Bottom-Right",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OverlayHotkey {
    CtrlShiftO,
    CtrlAltO,
    CtrlShiftF,
    F9,
    F10,
}

impl Default for OverlayHotkey {
    fn default() -> Self {
        Self::CtrlShiftO
    }
}

impl OverlayHotkey {
    pub fn label(self) -> &'static str {
        match self {
            Self::CtrlShiftO => "Ctrl + Shift + O",
            Self::CtrlAltO => "Ctrl + Alt + O",
            Self::CtrlShiftF => "Ctrl + Shift + F",
            Self::F9 => "F9",
            Self::F10 => "F10",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct DaemonSettings {
    pub auto_start: bool,
    pub startup_delay_secs: u64,
    pub idle_below_normal: bool,
    pub standby_purge_enabled: bool,
    pub standby_purge_threshold_mb: u64,
    pub smart_process_boost: bool,
    pub boost_timer_only_in_game: bool,
    pub lut_lock_enabled: bool,
}

impl Default for DaemonSettings {
    fn default() -> Self {
        Self {
            auto_start: true,
            startup_delay_secs: 8,
            idle_below_normal: true,
            standby_purge_enabled: true,
            standby_purge_threshold_mb: 400,
            smart_process_boost: true,
            boost_timer_only_in_game: true,
            lut_lock_enabled: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct FrameGenSettings {
    pub enabled: bool,
    pub engine: FrameGenEngine,
    pub latency: FrameGenLatency,
    pub prefer_hd4400_offload: bool,
    pub allow_primary_gpu_fallback: bool,
    pub hud_threshold: f32,
    pub scene_cut_thresh: f32,
    pub debug_split_line: bool,
}

impl Default for FrameGenSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            engine: FrameGenEngine::PyramidOpticalFlow,
            latency: FrameGenLatency::ZeroLagExtrapolation,
            prefer_hd4400_offload: true,
            allow_primary_gpu_fallback: true,
            hud_threshold: 0.015,
            scene_cut_thresh: 0.28,
            debug_split_line: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlaySettings {
    pub enabled: bool,
    pub position: OverlayCorner,
    pub opacity: f32,
    pub font_size: f32,
    pub show_fps: bool,
    pub show_frametime_graph: bool,
    pub show_gpu_stats: bool,
    pub show_cpu_ram: bool,
    pub show_fg_badge: bool,
    pub hotkey: OverlayHotkey,
}

impl Default for OverlaySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            position: OverlayCorner::TopLeft,
            opacity: 0.86,
            font_size: 13.5,
            show_fps: true,
            show_frametime_graph: true,
            show_gpu_stats: true,
            show_cpu_ram: true,
            show_fg_badge: true,
            hotkey: OverlayHotkey::CtrlShiftO,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct UiSettings {
    pub minimize_to_tray: bool,
    pub start_minimized: bool,
    pub gpu_overdrive: bool,
    pub keep_intel_ui_on_patch: bool,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            minimize_to_tray: true,
            start_minimized: false,
            gpu_overdrive: true,
            keep_intel_ui_on_patch: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppProfile {
    pub exe_name: String,
    pub display_name: String,
    pub fg_enabled: bool,
    pub fg_engine: FrameGenEngine,
    pub fg_latency: FrameGenLatency,
    pub overlay_enabled: bool,
    pub gpu_overdrive: bool,
    pub boost_priority: bool,
    pub gamma_override: Option<f32>,
}

impl Default for AppProfile {
    fn default() -> Self {
        Self {
            exe_name: String::new(),
            display_name: String::new(),
            fg_enabled: false,
            fg_engine: FrameGenEngine::PyramidOpticalFlow,
            fg_latency: FrameGenLatency::ZeroLagExtrapolation,
            overlay_enabled: true,
            gpu_overdrive: true,
            boost_priority: true,
            gamma_override: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub version: u32,
    pub color: ColorConfig,
    pub daemon: DaemonSettings,
    pub framegen: FrameGenSettings,
    pub overlay: OverlaySettings,
    pub ui: UiSettings,
    pub profiles: Vec<AppProfile>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: 2,
            color: ColorConfig {
                gamma: 1.08,
                brightness: 0.0,
                contrast: 1.05,
                r_gain: 1.0,
                g_gain: 1.0,
                b_gain: 1.0,
            },
            daemon: DaemonSettings::default(),
            framegen: FrameGenSettings::default(),
            overlay: OverlaySettings::default(),
            ui: UiSettings::default(),
            profiles: default_profiles(),
        }
    }
}

fn default_profiles() -> Vec<AppProfile> {
    vec![
        AppProfile {
            exe_name: "firefox.exe".to_string(),
            display_name: "Mozilla Firefox (1440p60)".to_string(),
            fg_enabled: false,
            fg_engine: FrameGenEngine::AdaptiveVideoSmoother,
            fg_latency: FrameGenLatency::ClassicInterpolation,
            overlay_enabled: false,
            gpu_overdrive: true,
            boost_priority: true,
            gamma_override: None,
        },
        AppProfile {
            exe_name: "mpv.exe".to_string(),
            display_name: "mpv Video Player (Anime 60fps)".to_string(),
            fg_enabled: false,
            fg_engine: FrameGenEngine::AdaptiveVideoSmoother,
            fg_latency: FrameGenLatency::ClassicInterpolation,
            overlay_enabled: true,
            gpu_overdrive: false,
            boost_priority: true,
            gamma_override: None,
        },
        AppProfile {
            exe_name: "vlc.exe".to_string(),
            display_name: "VLC Media Player".to_string(),
            fg_enabled: false,
            fg_engine: FrameGenEngine::AdaptiveVideoSmoother,
            fg_latency: FrameGenLatency::ClassicInterpolation,
            overlay_enabled: true,
            gpu_overdrive: false,
            boost_priority: true,
            gamma_override: None,
        },
    ]
}

pub fn config_file_path() -> PathBuf {
    logger::app_data_dir().join("config.json")
}

#[derive(Deserialize)]
struct LegacyTomlColor {
    gamma: Option<f32>,
    brightness: Option<f32>,
    contrast: Option<f32>,
    r_gain: Option<f32>,
    g_gain: Option<f32>,
    b_gain: Option<f32>,
}

#[derive(Deserialize)]
struct LegacyTomlDaemon {
    standby_purge_threshold_mb: Option<u64>,
}

#[derive(Deserialize)]
struct LegacyTomlConfig {
    color: Option<LegacyTomlColor>,
    daemon: Option<LegacyTomlDaemon>,
}

impl AppConfig {
    pub fn load_or_init() -> Self {
        let path = config_file_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(cfg) = serde_json::from_str::<AppConfig>(&raw) {
                return cfg;
            }
            logger::warn("CONFIG", "config.json parse failed; recreating defaults.");
        }

        let mut cfg = AppConfig::default();

        // Import legacy ./config.toml if present next to the working dir / exe
        let toml_candidates = [
            PathBuf::from("config.toml"),
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.join("config.toml")))
                .unwrap_or_else(|| PathBuf::from("config.toml")),
        ];
        for cand in &toml_candidates {
            if let Ok(toml_str) = fs::read_to_string(cand) {
                if let Ok(legacy) = toml::from_str::<LegacyTomlConfig>(&toml_str) {
                    if let Some(c) = legacy.color {
                        if let Some(v) = c.gamma {
                            cfg.color.gamma = v;
                        }
                        if let Some(v) = c.brightness {
                            cfg.color.brightness = v;
                        }
                        if let Some(v) = c.contrast {
                            cfg.color.contrast = v;
                        }
                        if let Some(v) = c.r_gain {
                            cfg.color.r_gain = v;
                        }
                        if let Some(v) = c.g_gain {
                            cfg.color.g_gain = v;
                        }
                        if let Some(v) = c.b_gain {
                            cfg.color.b_gain = v;
                        }
                    }
                    if let Some(d) = legacy.daemon {
                        if let Some(v) = d.standby_purge_threshold_mb {
                            cfg.daemon.standby_purge_threshold_mb = v;
                        }
                    }
                    logger::info(
                        "CONFIG",
                        format!("Migrated legacy config from {}", cand.display()),
                    );
                    break;
                }
            }
        }

        let _ = cfg.save();
        cfg
    }

    pub fn save(&self) -> Result<()> {
        let path = config_file_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, &json)?;
        let _ = fs::rename(&tmp, &path).or_else(|_| fs::write(&path, &json));
        Ok(())
    }

    pub fn find_profile_for_exe(&self, exe_name: &str) -> Option<&AppProfile> {
        let needle = exe_name.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return None;
        }
        self.profiles
            .iter()
            .find(|p| p.exe_name.trim().to_ascii_lowercase() == needle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trip_and_profile_lookup() {
        let mut cfg = AppConfig::default();
        cfg.overlay.opacity = 0.72;
        cfg.daemon.startup_delay_secs = 12;
        cfg.profiles.push(AppProfile {
            exe_name: "GameClient.exe".into(),
            display_name: "Test Game".into(),
            fg_enabled: true,
            ..Default::default()
        });

        let json = serde_json::to_string_pretty(&cfg).unwrap();
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.overlay.opacity, 0.72);
        assert_eq!(parsed.daemon.startup_delay_secs, 12);
        let found = parsed.find_profile_for_exe("gameclient.exe").unwrap();
        assert!(found.fg_enabled);
        assert_eq!(found.display_name, "Test Game");
    }
}
