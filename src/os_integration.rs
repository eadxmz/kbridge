use crate::config::AppConfig;
use crate::logger;
use anyhow::{Context, Result};
use std::env;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;
pub const EMBEDDED_ICO_BYTES: &[u8] = include_bytes!("../assets/kbridge.ico");
pub const EMBEDDED_ICON_64_RGBA: &[u8] = include_bytes!("../assets/icon_64.rgba");
pub const EMBEDDED_ICON_32_RGBA: &[u8] = include_bytes!("../assets/icon_32.rgba");

pub fn install_dir() -> PathBuf {
    if let Ok(local) = env::var("LOCALAPPDATA") {
        PathBuf::from(local).join("Programs").join("KBridge")
    } else {
        logger::app_data_dir()
    }
}

pub fn start_menu_folder() -> Option<PathBuf> {
    env::var("APPDATA")
        .ok()
        .map(|a| PathBuf::from(a).join(r"Microsoft\Windows\Start Menu\Programs\KBridge"))
}

pub fn start_menu_shortcut_path() -> Option<PathBuf> {
    start_menu_folder().map(|d| d.join("KBridge.lnk"))
}

pub fn is_start_menu_installed() -> bool {
    start_menu_shortcut_path().map(|p| p.exists()).unwrap_or(false)
}

pub fn is_startup_task_registered() -> bool {
    let out = Command::new("schtasks")
        .args(["/Query", "/TN", "KBridgeDaemonV2"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    out.map(|o| o.status.success()).unwrap_or(false)
}

pub fn register_lazy_startup_task(exe_path: &Path, cfg: &AppConfig) -> Result<()> {
    // Clean up legacy v0.6.1 Priority-0 task that caused boot-time CPU saturation
    let _ = Command::new("schtasks")
        .args(["/Delete", "/TN", "KBridgeOptDaemon", "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    let delay_secs = cfg.daemon.startup_delay_secs.clamp(3, 30);
    let ps_script = format!(
        r#"
        $ErrorActionPreference = 'Stop'
        $action = New-ScheduledTaskAction -Execute '{0}' -Argument '--daemon --gamma {1} --contrast {2}'
        $trigger = New-ScheduledTaskTrigger -AtLogOn
        $trigger.Delay = 'PT{3}S'
        $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero) -Priority 7 -Hidden
        $principal = New-ScheduledTaskPrincipal -GroupId 'S-1-5-32-544' -RunLevel Highest
        Register-ScheduledTask -TaskName 'KBridgeDaemonV2' -Action $action -Trigger $trigger -Settings $settings -Principal $principal -Force | Out-Null
        "#,
        exe_path.display().to_string().replace('\'', "''"),
        cfg.color.gamma,
        cfg.color.contrast,
        delay_secs
    );

    let out = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &ps_script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        logger::warn(
            "OS",
            format!("Register-ScheduledTask fallback to schtasks: {}", stderr.trim()),
        );
        let st = Command::new("schtasks")
            .args([
                "/Create",
                "/F",
                "/RL",
                "HIGHEST",
                "/SC",
                "ONLOGON",
                "/DELAY",
                &format!("0000:{:02}", delay_secs),
                "/TN",
                "KBridgeDaemonV2",
                "/TR",
                &format!(
                    "\"{}\" --daemon --gamma {} --contrast {}",
                    exe_path.display(),
                    cfg.color.gamma,
                    cfg.color.contrast
                ),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .status()?;
        if !st.success() {
            anyhow::bail!("Failed to register KBridgeDaemonV2 scheduled startup task.");
        }
    }

    logger::info(
        "OS",
        format!(
            "Registered staggered lazy startup task KBridgeDaemonV2 (delay={}s, Priority=7).",
            delay_secs
        ),
    );
    Ok(())
}

pub fn unregister_startup_task() {
    for name in ["KBridgeDaemonV2", "KBridgeOptDaemon"] {
        let _ = Command::new("schtasks")
            .args(["/Delete", "/TN", name, "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    logger::info("OS", "Removed startup scheduled task(s).");
}

pub fn spawn_background_daemon(exe_path: &Path, cfg: &AppConfig, no_delay: bool) -> Result<()> {
    let my_pid = std::process::id();
    // Gracefully ask existing daemon to stop first
    if crate::ipc::is_daemon_running() {
        let _ = crate::ipc::send_command(&crate::ipc::DaemonCommand::Shutdown);
        std::thread::sleep(std::time::Duration::from_millis(250));
    }

    // Ensure no lingering stale daemon instance from previous version remains
    let _ = Command::new("taskkill")
        .args([
            "/F",
            "/FI",
            &format!("PID ne {}", my_pid),
            "/IM",
            "kbridge.exe",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    let mut args = vec![
        "--daemon".to_string(),
        "--gamma".to_string(),
        cfg.color.gamma.to_string(),
        "--contrast".to_string(),
        cfg.color.contrast.to_string(),
    ];
    if no_delay {
        args.push("--no-delay".to_string());
    }

    Command::new(exe_path)
        .args(&args)
        .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
        .spawn()
        .context("Failed to spawn KBridge background daemon")?;

    logger::info("OS", "Spawned KBridge background daemon.");
    Ok(())
}

fn create_windows_shortcut(
    lnk_path: &Path,
    target_exe: &Path,
    args: &str,
    icon_path: &Path,
    working_dir: &Path,
    description: &str,
) -> Result<()> {
    if let Some(parent) = lnk_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let esc = |p: &Path| p.display().to_string().replace('\'', "''");
    let ps_script = format!(
        r#"
        $ErrorActionPreference = 'Stop'
        $ws = New-Object -ComObject WScript.Shell
        $sc = $ws.CreateShortcut('{0}')
        $sc.TargetPath = '{1}'
        $sc.Arguments = '{2}'
        $sc.WorkingDirectory = '{3}'
        $sc.IconLocation = '{4},0'
        $sc.Description = '{5}'
        $sc.Save()
        "#,
        esc(lnk_path),
        esc(target_exe),
        args.replace('\'', "''"),
        esc(working_dir),
        esc(icon_path),
        description.replace('\'', "''"),
    );

    let out = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &ps_script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("Failed creating shortcut {}: {}", lnk_path.display(), err.trim());
    }
    Ok(())
}

/// Installs kbridge.exe + kbridge.ico into %LocalAppData%\Programs\KBridge and registers Start Menu shortcuts.
pub fn install_start_menu_and_app(create_desktop_shortcut: bool) -> Result<PathBuf> {
    let dest_dir = install_dir();
    fs::create_dir_all(&dest_dir)?;

    let cur_exe = env::current_exe()?;
    let dest_exe = dest_dir.join("kbridge.exe");
    let dest_ico = dest_dir.join("kbridge.ico");

    if cur_exe.canonicalize().ok() != dest_exe.canonicalize().ok() {
        fs::copy(&cur_exe, &dest_exe)
            .with_context(|| format!("Could not copy executable to {}", dest_exe.display()))?;
    }
    fs::write(&dest_ico, EMBEDDED_ICO_BYTES)?;

    let sm_dir = start_menu_folder().context("APPDATA environment variable unavailable")?;
    let sm_lnk = sm_dir.join("KBridge.lnk");
    create_windows_shortcut(
        &sm_lnk,
        &dest_exe,
        "",
        &dest_ico,
        &dest_dir,
        "KBridge v2.0 — Driver Patcher, ZeroLag-X Frame Gen & RTSS Overlay",
    )?;

    let sm_uninstall = sm_dir.join("Uninstall KBridge.lnk");
    create_windows_shortcut(
        &sm_uninstall,
        &dest_exe,
        "--uninstall",
        &dest_ico,
        &dest_dir,
        "Remove KBridge Start Menu & Background Task Integration",
    )?;

    if create_desktop_shortcut {
        if let Ok(profile) = env::var("USERPROFILE") {
            let desk_lnk = PathBuf::from(profile).join("Desktop").join("KBridge.lnk");
            let _ = create_windows_shortcut(
                &desk_lnk,
                &dest_exe,
                "",
                &dest_ico,
                &dest_dir,
                "KBridge v2.0 Graphics Suite",
            );
        }
    }

    logger::info(
        "OS",
        format!(
            "Installed KBridge to {} and created Start Menu shortcut {}",
            dest_dir.display(),
            sm_lnk.display()
        ),
    );
    Ok(sm_lnk)
}

pub fn uninstall_start_menu_and_tasks() -> Result<()> {
    unregister_startup_task();
    if let Some(sm_dir) = start_menu_folder() {
        if sm_dir.exists() {
            let _ = fs::remove_dir_all(&sm_dir);
        }
    }
    if let Ok(profile) = env::var("USERPROFILE") {
        let desk_lnk = PathBuf::from(profile).join("Desktop").join("KBridge.lnk");
        if desk_lnk.exists() {
            let _ = fs::remove_file(desk_lnk);
        }
    }
    logger::info("OS", "Removed Start Menu shortcuts and startup tasks.");
    Ok(())
}
