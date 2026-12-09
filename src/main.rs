#![cfg_attr(not(test), windows_subsystem = "windows")]

mod browser;
mod color;
mod config;
mod daemon;
mod diagnostics;
mod framegen;
mod inf_mod;
mod ipc;
mod logger;
mod os_integration;
mod os_tweaks;
mod overlay;
mod patcher;
mod rollback;
mod signer;
mod telemetry;
mod tray;
mod ui;

use anyhow::Result;
use color::ColorConfig;
use config::AppConfig;
use framegen::{FrameGenMode, LatencyMode};
use std::env;
use std::io::{self, Write};
use std::path::PathBuf;
use windows_sys::Win32::System::Console::{AllocConsole, AttachConsole, ATTACH_PARENT_PROCESS};

fn ensure_console_attached(alloc_if_missing: bool) {
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 && alloc_if_missing {
            let _ = AllocConsole();
        }
    }
}

fn prompt(msg: &str) -> String {
    print!("{}", msg);
    let _ = io::stdout().flush();
    let mut input = String::new();
    let _ = io::stdin().read_line(&mut input);
    input.trim().to_string()
}

fn pause() {
    println!();
    let _ = prompt("Press Enter to return to the menu...");
}

fn resolve_driver_input_path() -> Option<PathBuf> {
    let default_candidates = [
        r".\win7vista_64_152258",
        r".\win64_152258",
        r".\win64_1540",
        r".\win64_1536",
        r"C:\win7vista_64_152258",
        r"C:\win64_1540",
    ];
    for cand in &default_candidates {
        if std::path::Path::new(cand).exists() {
            let ans = prompt(&format!(
                "Found driver folder '{}'. Use this folder? [Y/n]: ",
                cand
            ));
            if ans.is_empty() || ans.eq_ignore_ascii_case("y") {
                return Some(PathBuf::from(cand));
            }
        }
    }

    let raw = prompt("Enter or drag-and-drop extracted Intel driver folder: ");
    let cleaned = raw.trim_matches('"').trim();
    if cleaned.is_empty() {
        return None;
    }
    let path = PathBuf::from(cleaned);
    if !path.exists() {
        println!("[!] Path does not exist: {}", path.display());
        return None;
    }
    Some(path)
}

fn run_driver_workflow(install_now: bool) -> Result<()> {
    let Some(input_dir) = resolve_driver_input_path() else {
        println!("[!] Cancelled: No valid driver folder provided.");
        return Ok(());
    };

    let out_raw = prompt("Output folder [default: .\\patched_driver]: ");
    let out_dir = if out_raw.is_empty() {
        PathBuf::from("./patched_driver")
    } else {
        PathBuf::from(out_raw.trim_matches('"').trim())
    };

    let ui_ans = prompt("Keep Intel Control Panel UI (GfxUI / GfxUIEx)? [Y/n]: ");
    let keep_ui = ui_ans.is_empty() || ui_ans.eq_ignore_ascii_case("y");

    let pkg = patcher::strip_driver_package(&input_dir, &out_dir, keep_ui)?;
    inf_mod::patch_inf_for_win10_11(&pkg.inf_path, &out_dir, keep_ui, pkg.is_haswell)?;
    signer::sign_and_install_driver(&out_dir, pkg.orig_whql_cat.as_deref(), false, install_now)?;
    color::disable_windows_color_conflicts();
    println!("\n[+] Driver processing complete: {}", out_dir.display());
    Ok(())
}

fn run_framegen_menu() -> Result<()> {
    println!("\n--- KBridge v2.0 ZeroLag-X Frame Gen ---");
    println!("  [1] Pyramid Optical Flow (2x)");
    println!("  [2] Ultra-Lite Lucas-Kanade (2x)");
    println!("  [3] Adaptive Video Smoother (60 fps)");
    let m_choice = prompt("Select engine [1-3, default 1]: ");
    let mode = match m_choice.as_str() {
        "2" => FrameGenMode::UltraLiteLucasKanade,
        "3" => FrameGenMode::AdaptiveVideoSmoother,
        _ => FrameGenMode::PyramidOpticalFlow,
    };

    println!("  [1] ZeroLag-X Extrapolation (0-Frame Hold)");
    println!("  [2] Classic Interpolation (1-Frame Hold)");
    let l_choice = prompt("Select latency mode [1-2, default 1]: ");
    let latency = match l_choice.as_str() {
        "2" => LatencyMode::ClassicInterpolation,
        _ => LatencyMode::ZeroLagExtrapolation,
    };

    framegen::run_hd4400_framegen(mode, latency)
}

fn run_cli_menu() -> Result<()> {
    ensure_console_attached(true);
    let (_, is_haswell) = os_tweaks::detect_active_intel_gpu_class_key();
    let gpu_label = if is_haswell {
        "Haswell HD 4400 Family (Gen 7.5 — Frame Gen Ready)"
    } else {
        "Ironlake / Integrated Intel HD Graphics"
    };

    loop {
        println!("\n======================================================================");
        println!("  KBridge v2.0 CLI — Driver Patcher, Zero-Spike Daemon & ZeroLag-X");
        println!("  Detected GPU: {}", gpu_label);
        println!("======================================================================");
        println!("  [1] Patch, Sign & Install Driver");
        println!("  [2] Patch & Sign Driver Only");
        println!("  [3] Apply ALL Max GPU/OS/Kernel Tweaks + Register Lazy Startup");
        println!("  [4] GPU Mode: OVERDRIVE");
        println!("  [5] GPU Mode: ECO");
        println!("  [6] Apply 1440p60 Firefox Hardware-Decode Profile");
        println!("  [7] Start Background Daemon Now");
        println!("  [8] Launch Frame Gen (ZeroLag-X)");
        println!("  [9] Install Start Menu Shortcut (.lnk)");
        println!("  [R] Safe Rollback & Reset Defaults");
        println!("  [D] Run Diagnostics Audit");
        println!("  [0] Exit");
        let choice = prompt("Select option: ");
        let res: Result<()> = match choice.trim().to_ascii_uppercase().as_str() {
            "1" => run_driver_workflow(true),
            "2" => run_driver_workflow(false),
            "3" => {
                color::disable_windows_color_conflicts();
                os_tweaks::apply_live_gpu_registry_flags(true)?;
                os_tweaks::apply_win10_11_os_tweaks()?;
                let cfg = AppConfig::load_or_init();
                let exe = env::current_exe()?;
                os_integration::register_lazy_startup_task(&exe, &cfg)?;
                os_integration::spawn_background_daemon(&exe, &cfg, true)
            }
            "4" => daemon::switch_gpu_profile(true, &ColorConfig::default()),
            "5" => daemon::switch_gpu_profile(false, &ColorConfig::default()),
            "6" => browser::apply_firefox_1440p60_tweaks(is_haswell),
            "7" => {
                let cfg = AppConfig::load_or_init();
                let exe = env::current_exe()?;
                os_integration::spawn_background_daemon(&exe, &cfg, true)
            }
            "8" => run_framegen_menu(),
            "9" => {
                let p = os_integration::install_start_menu_and_app(false)?;
                println!("[+] Start Menu shortcut created: {}", p.display());
                Ok(())
            }
            "R" => {
                let s = rollback::safe_rollback_tweaks_and_settings()?;
                println!("[+] Rollback complete: {}", s);
                Ok(())
            }
            "D" => {
                let rep = diagnostics::run_full_diagnostics();
                println!("Driver: {} ({})", rep.driver.driver_desc, rep.driver.driver_version);
                println!("Flags: {}/{}", rep.driver.active_kbridge_flags, rep.driver.total_expected_flags);
                println!("FrameGen: {}", rep.framegen_probe.readiness_summary);
                Ok(())
            }
            "0" => break,
            _ => Ok(()),
        };
        if let Err(e) = res {
            println!("[ERROR] {}", e);
        }
        pause();
    }
    Ok(())
}

fn parse_daemon_cli(args: &[String]) -> (Option<ColorConfig>, bool) {
    let mut has_override = false;
    let mut cfg = AppConfig::load_or_init().color;
    let mut no_delay = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--no-delay" => no_delay = true,
            "--gamma" if i + 1 < args.len() => {
                if let Ok(v) = args[i + 1].parse() {
                    cfg.gamma = v;
                    has_override = true;
                }
                i += 1;
            }
            "--brightness" if i + 1 < args.len() => {
                if let Ok(v) = args[i + 1].parse() {
                    cfg.brightness = v;
                    has_override = true;
                }
                i += 1;
            }
            "--contrast" if i + 1 < args.len() => {
                if let Ok(v) = args[i + 1].parse() {
                    cfg.contrast = v;
                    has_override = true;
                }
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    (if has_override { Some(cfg) } else { None }, no_delay)
}

fn main() -> Result<()> {
    let args: Vec<String> = env::args().collect();

    if args.iter().any(|a| a == "--daemon") {
        let (color_override, no_delay) = parse_daemon_cli(&args);
        daemon::run_daemon_loop(color_override, no_delay);
        return Ok(());
    }

    if args.iter().any(|a| a == "--install") {
        ensure_console_attached(false);
        let cfg = AppConfig::load_or_init();
        let desktop = args.iter().any(|a| a == "--desktop");
        let lnk = os_integration::install_start_menu_and_app(desktop)?;
        let installed_exe = os_integration::install_dir().join("kbridge.exe");
        if cfg.daemon.auto_start {
            os_integration::register_lazy_startup_task(&installed_exe, &cfg)?;
        }
        println!("[+] KBridge installed to Start Menu: {}", lnk.display());
        return Ok(());
    }

    if args.iter().any(|a| a == "--uninstall") {
        ensure_console_attached(false);
        let _ = ipc::send_command(&ipc::DaemonCommand::Shutdown);
        os_integration::uninstall_start_menu_and_tasks()?;
        println!("[+] Uninstalled KBridge shortcuts and startup tasks.");
        return Ok(());
    }

    if args.iter().any(|a| a == "--cli") {
        return run_cli_menu();
    }

    if args.iter().any(|a| a == "--help" || a == "-h") {
        ensure_console_attached(true);
        println!("KBridge v2.0 Usage:");
        println!("  kbridge.exe             Launch Liquid Glass UI + System Tray");
        println!("  kbridge.exe --daemon    Run zero-spike headless guard + RTSS overlay");
        println!("  kbridge.exe --install   Install to LocalAppData & create Start Menu shortcut");
        println!("  kbridge.exe --uninstall Remove Start Menu shortcut & scheduled task");
        println!("  kbridge.exe --cli       Open legacy console menu");
        return Ok(());
    }

    ui::run_liquid_glass_ui()
}
