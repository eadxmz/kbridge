<#
.SYNOPSIS
  KBridge v2.0 Installer & Start Menu Integration Script
.DESCRIPTION
  Installs kbridge.exe and its custom Liquid Glass icon into
  %LocalAppData%\Programs\KBridge, creates Start Menu (.lnk) shortcuts,
  removes the legacy CPU-spiking KBridgeOptDaemon task if present,
  and optionally registers the staggered lazy startup task (KBridgeDaemonV2).
#>

param(
    [string]$ExePath = "",
    [switch]$CreateDesktopShortcut,
    [switch]$SkipStartupTask,
    [switch]$LaunchAfterInstall
)

$ErrorActionPreference = "Stop"

$scriptRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoRoot = Split-Path -Parent $scriptRoot

if ([string]::IsNullOrWhiteSpace($ExePath)) {
    $candidates = @(
        (Join-Path $repoRoot "target\release\kbridge.exe"),
        (Join-Path $repoRoot "target\x86_64-pc-windows-gnullvm\release\kbridge.exe"),
        (Join-Path $repoRoot "target\x86_64-pc-windows-gnu\release\kbridge.exe"),
        (Join-Path $repoRoot "kbridge.exe"),
        (Join-Path $scriptRoot "kbridge.exe")
    )
    foreach ($cand in $candidates) {
        if (Test-Path $cand) {
            $ExePath = $cand
            break
        }
    }
}

if ([string]::IsNullOrWhiteSpace($ExePath) -or -not (Test-Path $ExePath)) {
    throw "Could not find kbridge.exe. Pass -ExePath <path-to-kbridge.exe> or build release first."
}

$installDir = Join-Path $env:LOCALAPPDATA "Programs\KBridge"
New-Item -ItemType Directory -Force -Path $installDir | Out-Null

$destExe = Join-Path $installDir "kbridge.exe"
Copy-Item -Force $ExePath $destExe

$icoSrc = Join-Path $repoRoot "assets\kbridge.ico"
$destIco = Join-Path $installDir "kbridge.ico"
if (Test-Path $icoSrc) {
    Copy-Item -Force $icoSrc $destIco
} else {
    $destIco = $destExe
}

$startMenuDir = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\KBridge"
New-Item -ItemType Directory -Force -Path $startMenuDir | Out-Null

$ws = New-Object -ComObject WScript.Shell

function New-KBridgeShortcut {
    param([string]$LnkPath, [string]$Target, [string]$Args, [string]$Icon, [string]$Desc)
    $sc = $ws.CreateShortcut($LnkPath)
    $sc.TargetPath = $Target
    $sc.Arguments = $Args
    $sc.WorkingDirectory = $installDir
    $sc.IconLocation = "$Icon,0"
    $sc.Description = $Desc
    $sc.Save()
}

New-KBridgeShortcut `
    -LnkPath (Join-Path $startMenuDir "KBridge.lnk") `
    -Target $destExe `
    -Args "" `
    -Icon $destIco `
    -Desc "KBridge v2.0 — Liquid Glass UI, ZeroLag-X Frame Gen & RTSS Overlay"

New-KBridgeShortcut `
    -LnkPath (Join-Path $startMenuDir "Uninstall KBridge.lnk") `
    -Target $destExe `
    -Args "--uninstall" `
    -Icon $destIco `
    -Desc "Remove KBridge Start Menu shortcuts and background startup tasks"

if ($CreateDesktopShortcut) {
    $deskLnk = Join-Path ([Environment]::GetFolderPath("Desktop")) "KBridge.lnk"
    New-KBridgeShortcut `
        -LnkPath $deskLnk `
        -Target $destExe `
        -Args "" `
        -Icon $destIco `
        -Desc "KBridge v2.0 Graphics Suite"
}

# Clean up legacy Priority-0 logon task that caused boot CPU spikes
schtasks /Delete /TN "KBridgeOptDaemon" /F 2>$null | Out-Null

if (-not $SkipStartupTask) {
    $action = New-ScheduledTaskAction -Execute $destExe -Argument "--daemon"
    $trigger = New-ScheduledTaskTrigger -AtLogOn
    $trigger.Delay = "PT8S"
    $settings = New-ScheduledTaskSettingsSet `
        -AllowStartIfOnBatteries `
        -DontStopIfGoingOnBatteries `
        -ExecutionTimeLimit ([TimeSpan]::Zero) `
        -Priority 7 `
        -Hidden
    $principal = New-ScheduledTaskPrincipal -GroupId "S-1-5-32-544" -RunLevel Highest
    Register-ScheduledTask -TaskName "KBridgeDaemonV2" -Action $action -Trigger $trigger -Settings $settings -Principal $principal -Force | Out-Null
    Write-Host "[+] Registered delayed startup daemon task (KBridgeDaemonV2, 8s boot settle, Priority 7)."
}

Write-Host "[+] Installed KBridge v2.0 to: $installDir"
Write-Host "[+] Start Menu shortcut: $(Join-Path $startMenuDir 'KBridge.lnk')"

if ($LaunchAfterInstall) {
    Start-Process -FilePath $destExe
}
