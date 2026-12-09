# KBridge v2.0 — Liquid Glass Driver Patcher, Zero-Spike Daemon, `ZeroLag-X` Frame Gen & RTSS Overlay

All-in-one native Rust graphics suite for Intel HD Graphics (`Ironlake 15.22.58.2993` & `Haswell HD 4400 Family 15.36/15.40`) and dual-GPU offload laptops on Windows 10/11.

## What's New in v2.0

1. **Zero-Spike Anti-Stutter Daemon (`< 2%` boot CPU, `< 1%` idle CPU)**
   - **Root causes eliminated:** Removed synchronous boot-time `schtasks /Change` spawns, replaced `Priority 0` realtime logon execution with staggered `8s` delayed startup (`Priority 7` + `BELOW_NORMAL_PRIORITY_CLASS`), replaced `EVENT_OBJECT_FOCUS` boot storms with `EVENT_SYSTEM_FOREGROUND` only, replaced 200ms `PeekMessageW` polling with kernel `MsgWaitForMultipleObjectsEx`, fixed physical-core mask calculation via `GetLogicalProcessorInformation`, and guarded Standby RAM purges behind a 45s post-boot grace period.
   - **Dynamic 0.5 ms Timer:** Only locks 0.5 ms kernel timer resolution while Frame Gen or a tracked game/media profile is active.
2. **Built-In RTSS-Style Performance Overlay**
   - Translucent Liquid Glass HUD (`UpdateLayeredWindow` + `WDA_EXCLUDEFROMCAPTURE` + `ab_glyph` anti-aliased monospace rendering).
   - Displays **Base vs Generated/Effective FPS**, **Frametime (ms) + sparkline graph**, **GPU % / Temp / VRAM**, **CPU % / RAM**, and **FG Status Badge** (`FG: ACTIVE (2x)` / `FG: PAUSED` / `FG: INACTIVE`).
   - Global toggle hotkey (`Ctrl + Shift + O`, customizable), 4-corner placement, opacity, and font size controls.
3. **Reliable Frame Generation + Built-In Verification Diagnostics**
   - Fixed `app.manifest` (`PerMonitorV2` DPI awareness) + `IDXGIOutputDuplication::GetDesc` sizing so capture textures match physical screen resolution at 125%/150% DPI scaling.
   - Removed `WS_EX_LAYERED` from the `DXGI_SWAP_EFFECT_FLIP_DISCARD` presentation window, ignored pointer-only `AcquireNextFrame` updates, added `PS_DownsampleR` for single-channel `R16_FLOAT` pyramid downsampling, fixed Classic Interpolation warp signs, and added `DXGI_ERROR_ACCESS_LOST` recovery.
   - Built-in **Diagnostics / Logs** panel audits driver registry flags, verifies live HLSL shader compilation (`D3DCompile`), enumerates DXGI adapters/outputs, and reports live captured/synthetic/presented/dropped frame counts.
4. **Liquid Glass Black & Blue UI + OS Integration**
   - Frameless hardware-accelerated `eframe`/`egui` GUI with Windows Acrylic backdrop (`#07090E` obsidian + `#00A8FF` electric cyan), custom embedded multi-resolution icon, **System Tray** minimization (`Open UI`, `Toggle Overlay`, `Toggle Frame Gen`, `Restart Daemon`, `Exit`), **Per-Game/App Profiles**, **Safe Rollback**, and **Start Menu `.lnk` integration**.

## Building & Testing

```powershell
# Run unit tests (including live HLSL D3DCompile verification)
cargo test

# Build optimized release binary with embedded icon & PerMonitorV2 admin manifest
cargo build --release
```

## Installing & Running

- **GUI Mode (Default):** Run `target\release\kbridge.exe`
- **Start Menu & Auto-Start Installation:** Run `.\scripts\install_kbridge.ps1` (or click **Install App & Start Menu Shortcut** in **Settings**)
- **Headless Daemon Mode:** `kbridge.exe --daemon`
- **Legacy CLI Menu:** `kbridge.exe --cli`
