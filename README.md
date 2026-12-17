# GTA VI Custom Radio

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Windows%20x64-0078D6.svg)](#build-from-source)
[![Language](https://img.shields.io/badge/Rust-2021-orange.svg)](Cargo.toml)
[![CI](https://img.shields.io/badge/CI-GitHub%20Actions-2088FF.svg)](.github/workflows/ci.yml)

[English](README.md) | [简体中文](README.zh-CN.md)

A **100% clean-room, open-source, MIT-licensed** native custom radio and universal track-skipping mod for **GTA VI (`game_scarlett_master.exe`, v1.0.2.1)** written in Rust.

Stream your own local music stations directly through GTA VI's native vehicle/on-foot audio mixer with **native HUD station/song/artist metadata**, **native Scaleform custom cover artwork**, **live playlist bank switching**, and **universal track skipping** across both custom stations and all **20 stock music stations**—with **zero extra overlays**, **zero `audio.rpf` edits**, and **zero DX12 `Present` hooks**.

## Community

Join the QQ group **1125453889** for discussion and feedback. Search for the group number or scan the QR code below.

<img src="docs/qq-group.jpg" alt="QQ group 1125453889 QR code" width="260">

---

## Features

- **All-in-One Desktop App (`gta6-radio-manager.exe`)**:
  - Visual **Vice Studio Dark** desktop utility for one-click **Install / Update / Safe Uninstall**, automatic drive scanning & folder browsing (zero manual path typing, remembers your folder in `%APPDATA%\GTA6CustomRadio\`), playlist & cover art editing, live track tag search, and **real-time press-to-bind gamepad & keyboard shortcut capture**—no scripts or manual TOML editing required.
- **Dual-Mode Deployment (Zero-Edit Mods or Universal Proxy)**:
  - **Launcher Mods Mode (Recommended)** (`gta6_custom_radio.dll`): Drops straight into any launcher's `mods\` folder (such as Vodka / Larp) with **zero edits to the game root directory**.
  - **Game Root Proxy Mode** (`libHttpClient.GDK.dll`): Transparent **129-export** proxy DLL compatible with third-party launchers and standalone launches. Automatically creates a single-shot `libHttpClient.GDK.orig.dll` backup with **FIPS 180-4 SHA-256 verification** on install and byte-for-byte restore on uninstall.
- **All 22 Stock Stations Preserved + Hidden Station Unlocked + Unlimited Custom Banks**:
  - Leaves all **22 stock public stations** untouched and unlocks the native hidden station ***THE VAULT*** with its original artwork and audio intact.
  - Dynamically syncs **0–2 active custom radio slots** per bank (`SLOT_COUNT = 2`) as you add or delete stations, with live in-game bank switching (`Next Bank` / `Prev Bank`) for unlimited `[[stations]]` playlists.
- **7 Audio Formats & Lock-Free 48 kHz Native DSP Injection**:
  - Decodes `.mp3`, `.flac`, `.wav`, `.ogg`, `.m4a`, `.aac`, and `.opus` via `symphonia` + pure-Rust `opus-decoder` with `HermiteResampler` targeting `48 kHz` stereo PCM and `20 ms` micro-fades.
  - Injects audio directly into RAGE `audMixerSubmix` (`Radio_M_*` / `Radio_S_*`), preserving vehicle cabin reverb, 3D vehicle-exit attenuation, on-foot earbuds, and dialogue auto-ducking.
- **Native HUD Metadata, Typography & Scaleform Custom Cover Art**:
  - Displays live **station name**, **song title**, **artist** (with multi-artist `, ` normalization), and `2.5 s` transient status tags (`[Shuf]`/`[随机]`, `[Seq]`/`[顺序]`, `[Rep1]`/`[单曲循环]`, `[Paused]`, `[Reload]`/`[已重载]`) directly inside GTA VI's native radio bar via lock-free 32-slot UTF-8 ring buffers.
  - Automatically applies GTA VI's native condensed `$font7` typography (`~fo|FontName=$font7~...~fo~`) to Latin text under CJK locales to match stock radio typography.
  - Loads `.png`, `.jpg`, `.jpeg`, `.bmp`, and `.webp` station artwork (auto-detecting `icon.*`, with a Rockstar-style monochrome fallback), normalizes to `256×256` RGBA, and uploads natively into GTA VI's Scaleform TTDB pipeline (`CreateGrcTexture` / `ResolveTtdbTexture`)—**zero DX12 `Present` or swapchain hooks**.
- **Universal Track Skipping (Custom + 20 Stock Music Stations)**:
  - **Custom Stations**: Next track, Previous track (256-entry shuffle history), Pause/Resume, and Mode Cycle (`shuffle` / `sequential` / `repeat_one`).
  - **20 Stock Music Stations**: Native Next Track (`AddTimeOffset`) and clean Current-Track Restart (`SeekToTrackTime(0.0)`) on Previous Track.
  - **2 Talk Stations (*WKTT*, *The Wipe*)**: Automatically excluded from skipping so talk shows are never disrupted.
- **Live ~1s Hot-Reload & Lean Resource Footprint**:
  - Edits to `custom_radio.toml` (UTF-8, BOM-safe) hot-reload automatically within ~1 second while the game is running.
  - Mod / Proxy DLL: **`3.00 MB`** (`3,142,144` bytes, `< 4 MB` budget)
  - System RAM: `< 30 MB` | Cover Texture Cache: `< 8 MB` (`512 KB` typical) | Gameplay CPU: `< 0.5%`

---

## Quick Start (Install, Configure & Uninstall)

### 1. Download & Launch the Manager

Download the latest release archive containing:
- `gta6-radio-manager.exe` (all-in-one Installer / Uninstaller & Station Manager)
- `gta6_custom_radio.dll` (the native Mod / Proxy DLL)

Extract both files to any convenient folder on your PC and double-click **`gta6-radio-manager.exe`**.

### 2. One-Click Install (`安装与卸载` Tab)

On first launch, the manager opens directly to the **安装与卸载 (Install & Uninstall)** tab:

1. **Choose an Installation Mode**:
   - **Mode A — Launcher `mods/` Folder (Recommended)**: Zero edits to your game root directory. Works with launchers that auto-load native `.dll` plugins from a `mods\` folder.
   - **Mode B — Game Root Proxy (`libHttpClient.GDK.dll`)**: Works with any launcher or standalone launch. Validates `game_scarlett_master.exe` + stock `libHttpClient.GDK.dll`, creates a **single-shot backup** `libHttpClient.GDK.orig.dll` (never overwritten on updates), and records its SHA-256 in `CustomRadio\install_receipt.toml`.
2. **Select Your Target Directory (No Manual Typing)**: The manager automatically scans local drives for launcher `mods` folders and GTA VI game roots so you can pick a detected candidate in one click, or click **选择目录... (Browse...)** to select any folder via the native Windows dialog. Your choice is saved automatically in `%APPDATA%\GTA6CustomRadio\manager_prefs.toml`.
3. **Click `一键安装 / 更新 Mod` (Install / Update Mod)**: Close the game first, then click the gold button. This deploys the DLL, initializes `custom_radio.toml` only if absent (never overwriting existing playlists), and records the SHA-256 installation receipt.

### 3. Configure Stations, Covers & Shortcuts

- Switch to **电台频道 (Stations)** to add stations, select local music folders, set custom cover images (`.png` / `.jpg` / `.bmp` / `.webp`), search scanned track tags, and adjust per-station playback mode and volume.
- Switch to **快捷键与设置 (Controls & Settings)** to customize master volume, log level, global media keys, and live press-to-bind gamepad chords or keyboard/media shortcuts (click any pill and press the real controller/keyboard combo to record).
- Click the green **`保存并热重载` (Save & Hot-Reload)** button in the top-right corner. If GTA VI is already running, changes apply automatically within ~1 second!

### 4. Safe One-Click Uninstall

Close the game, open the **安装与卸载 (Install & Uninstall)** tab, and click **`安全卸载 Mod`** → **`确认立即卸载`**:
- **Launcher Mods Mode**: Removes `gta6_custom_radio.dll` cleanly without touching your game root directory.
- **Game Root Proxy Mode**: Verifies `libHttpClient.GDK.orig.dll` against its recorded SHA-256, restores stock `libHttpClient.GDK.dll`, re-verifies the restored SHA-256 byte-for-byte, and only then removes `.orig.dll`.
- Your `custom_radio.toml` and `CustomRadio\` playlists are **preserved by default** (toggle the cleanup switch only if you want them deleted too).

> **Manual Installation (Optional)**:
> - **Mods Mode**: Copy `gta6_custom_radio.dll` and [`config/custom_radio.example.toml`](config/custom_radio.example.toml) (renamed to `custom_radio.toml`) into `<LauncherModsDir>\`.
> - **Proxy Mode**: Back up `<GameRoot>\libHttpClient.GDK.dll` to `<GameRoot>\libHttpClient.GDK.orig.dll`, then copy `gta6_custom_radio.dll` as `<GameRoot>\libHttpClient.GDK.dll` alongside `custom_radio.toml`.

---

## Configuration & File Layout

The runtime resolves `custom_radio.toml` in priority order:
1. `<dll_dir>\custom_radio.toml`
2. `%APPDATA%\GTA6CustomRadio\custom_radio.toml`
3. `<game_root>\custom_radio.toml`

Diagnostics are written to `<root>\CustomRadio\custom_radio.log` (`error | warn | info | debug`).

See [`config/custom_radio.example.toml`](config/custom_radio.example.toml) for a full annotated template:
```toml
enabled = true
log_level = "info"
master_volume = 1.0
default_mode = "shuffle"

[[stations]]
id = "night_drive"
name = "Night Drive FM"
folder = "CustomRadio/NightDrive"   # Relative to config dir, or any absolute path
icon = ""                           # Optional .png/.jpg/.bmp/.webp; auto-detects icon.*
mode = "shuffle"
volume = 1.0
enabled = true
```

---

## Default Controls

Hold **D-Pad Left** (radio wheel hold) + action button on controller to avoid both weapon-wheel (`LB`/`L1`) and next-station (`RB`/`R1`) conflicts:

| Action | Xbox / GameInput | DualSense | Keyboard / Media Key |
| :--- | :--- | :--- | :--- |
| **Next Track** *(Custom + 20 Stock Music)* | `DpadLeft + B` | `D-Pad Left + Circle` | `Ctrl + ]` / `MediaNext` |
| **Prev Track** *(Custom History / Stock Restart)* | `DpadLeft + X` | `D-Pad Left + Square` | `Ctrl + [` / `MediaPrev` |
| **Pause / Resume** *(Custom)* | `DpadLeft + Y` | `D-Pad Left + Triangle` | `Ctrl + \` / `MediaPlayPause` |
| **Cycle Mode** *(Shuffle / Seq / Repeat One)* | `DpadLeft + RT` | `D-Pad Left + R2` | `Ctrl + Shift + L` |
| **Next Station Bank** | `DpadLeft + B + Y` | `D-Pad Left + Circle + Triangle` | `Ctrl + Alt + ]` |
| **Prev Station Bank** | `DpadLeft + X + Y` | `D-Pad Left + Square + Triangle` | `Ctrl + Alt + [` |
| **Hot Reload Config** | `DpadLeft + LT` | `D-Pad Left + L2` | `Ctrl + Shift + R` |
| **Toggle Master Radio** | *(Unbound)* | *(Unbound)* | `Ctrl + Shift + M` |

Full remapping reference, token aliases, and `LB+Dpad*` notes: [`docs/controls.md`](docs/controls.md).

---

## Clean-Room & MIT Guarantee

- **100% Clean-Room & MIT-Licensed**: Every line of code in this repository is original Rust source under the [MIT License](LICENSE). Zero code or assets were copied or decompiled from closed-source third-party mods.
- **No Copyrighted Assets**: No audio files, game binaries, or proprietary textures are bundled.
- **Safe & Non-Destructive**: Never modifies `audio.rpf`, never alters the 22 stock public stations, never writes custom IDs into save files, and never hooks D3D12 `Present` or Streamline swapchains.
- **Safe Fallback**: If an unexpected game build is detected during ASLR signature scanning, hooks abort cleanly and the proxy acts as a transparent passthrough without crashing.

---

## Build from Source

**Prerequisites**: Windows 10/11 x64, [Rust stable](https://rustup.rs/) (`x86_64-pc-windows-msvc`), and Visual Studio Build Tools (MSVC linker & Windows SDK).

```powershell
# 1. Verify formatting, lints, and full offline test suite (101 tests)
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 2. (Optional) Run signature uniqueness tests against your own local game executable
$env:GTA6_GAME_EXE = "C:\Path\To\GTA6\game_scarlett_master.exe"
cargo test -p game-hooks

# 3. Build optimized LTO release binaries
cargo build --release --workspace
```

Release outputs:
- `target\release\proxy_libhttpclient.dll` — `3,142,144` bytes (`3.00 MB`, renameable to `gta6_custom_radio.dll` or `libHttpClient.GDK.dll`)
- `target\release\gta6-radio-manager.exe` — `4,179,968` bytes (`3.99 MB`, all-in-one GUI installer, uninstaller & station manager)

---

## Documentation

- [Architecture & Technical Deep Dive](docs/architecture.md)
- [Controls, Remapping & `LB+Dpad*` Notes](docs/controls.md)
- [Annotated Example Configuration](config/custom_radio.example.toml)
