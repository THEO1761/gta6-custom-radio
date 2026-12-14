# GTA VI Custom Radio

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Windows%20x64-0078D6.svg)](#build-from-source)
[![Language](https://img.shields.io/badge/Rust-2021-orange.svg)](Cargo.toml)
[![CI](https://img.shields.io/badge/CI-GitHub%20Actions-2088FF.svg)](.github/workflows/ci.yml)

[English](README.md) | [简体中文](README.zh-CN.md)

A **100% clean-room, open-source, MIT-licensed** native custom radio and universal track-skipping mod for **GTA VI (`game_scarlett_master.exe`, v1.0.2.1)** written in Rust.

Stream your own local music stations through GTA VI's native vehicle/on-foot audio pipeline with native HUD metadata, live playlist bank switching, and track skipping across both custom stations and all **20 stock music stations**—with **zero extra overlays**, **zero `audio.rpf` edits**, and **zero DX12 `Present` hooks**.

---

## Features

- **Dual-Mode Distribution (Zero-Edit Mods or Universal Proxy)**:
  - **Launcher Mods Mode** (`gta6_custom_radio.dll`): Drop straight into Vodka / Larp `mods\` with **zero edits to the game root directory**.
  - **Game Root Proxy Mode** (`libHttpClient.GDK.dll`): Transparent **129-export** proxy DLL compatible with LarpCity, Darner, ReVIctory, VIctory, and standalone launches.
- **Unlimited Custom Stations via Live Bank Switching**:
  - Maps user playlists onto GTA VI's 2 repurposed secret/unlockable radio slots per bank (`SLOT_COUNT = 2`), leaving all **22 stock public stations** untouched.
  - Switch banks live in-game (`Next Bank` / `Prev Bank`) to cycle through as many `[[stations]]` playlists as you want.
- **7 Audio Formats & Lock-Free 48 kHz Native DSP Injection**:
  - Decodes `.mp3`, `.flac`, `.wav`, `.ogg`, `.m4a`, `.aac`, and `.opus` via `symphonia` + pure-Rust `opus-decoder` with `HermiteResampler` targeting `48 kHz` stereo PCM and `20 ms` micro-fades.
  - Injects audio directly into RAGE `audMixerSubmix` (`Radio_M_*` / `Radio_S_*`), preserving vehicle cabin reverb, 3D vehicle-exit attenuation, on-foot earbuds, and dialogue auto-ducking.
- **Universal Track Skipping (Custom + 20 Stock Music Stations)**:
  - **Custom Stations**: Next track, Previous track (256-entry shuffle history), Pause/Resume, and Mode Cycle (`shuffle` / `sequential` / `repeat_one`).
  - **20 Stock Music Stations**: Native Next Track (`AddTimeOffset`) and clean Current-Track Restart (`SeekToTrackTime(0.0)`) on Previous Track.
  - **2 Talk Stations (*WKTT*, *The Wipe*)**: Automatically excluded from skipping so talk shows are never disrupted.
- **Native HUD Integration & Cover Staging**:
  - Overrides custom station names live in native `fwLocalisedString::GetString` (`slot.name_hash`) via lock-free 32-slot UTF-8 ring buffers with automatic Windows CJK UI language detection and Latin fallback.
  - Stages track title, artist, and `2.5 s` transient status tags (`[Shuf]`/`[随机]`, `[Seq]`/`[顺序]`, `[Rep1]`/`[单曲循环]`, `[Paused]`, `[Reload]`/`[已重载]`) in `HudMetadataHook` (ready once per-track GXT2 hashes are mapped).
  - Loads and normalizes station artwork (`.png`, `.jpg`, `.jpeg`, `.bmp`, `.webp`, auto-detecting `icon.*`) to `256×256` RGBA with a Rockstar-style monochrome fallback (staged in `< 8 MB` RAM pending a future Scarlett TXD bridge; zero DX12 `Present` hooks).
- **Live ~1s Hot-Reload & Companion Desktop GUI**:
  - Edits to `custom_radio.toml` (UTF-8, BOM-safe) hot-reload automatically within ~1 second without restarting the game.
  - Includes **`gta6-radio-manager.exe`**, a standalone `egui` visual manager for configuring playlists, previews, shortcuts, and one-click deployment.
- **Lean Resource Footprint**:
  - Proxy/Mod DLL: **`2.96 MB`** (`3,101,696` bytes, `< 4 MB` budget)
  - System RAM: `< 30 MB` | Cover Cache: `< 8 MB` (`512 KB` typical) | Gameplay CPU: `< 0.5%`

---

## Installation

You can install via the safe PowerShell scripts in [`tools/`](tools/install.ps1) (compatible with **Windows PowerShell 5.1+**), via the **`gta6-radio-manager.exe`** GUI, or manually.

### Mode A: Launcher Mods Folder (Recommended — Zero Game Root Edits)

Ideal for Vodka / Larp launchers that automatically load native `.dll` plugins from a `mods\` folder.

**Automated (PowerShell):**
```powershell
powershell -ExecutionPolicy Bypass -File .\tools\install.ps1 -ModsDir "D:\GTA6\lau\GAMER520\vodka-v0.5.5\mods"
```
*(Pass `-DllPath <path>` if deploying a pre-built release DLL from outside `target\release\`.)*

This installs:
- `<ModsDir>\gta6_custom_radio.dll`
- `<ModsDir>\custom_radio.toml` *(seeded from [`config/custom_radio.example.toml`](config/custom_radio.example.toml) only if absent)*
- `<ModsDir>\CustomRadio\install_receipt.json`

**Uninstall (Mods Mode):**
```powershell
powershell -ExecutionPolicy Bypass -File .\tools\uninstall.ps1 -ModsDir "D:\GTA6\lau\GAMER520\vodka-v0.5.5\mods"
```
*(Your `custom_radio.toml` and `CustomRadio\` playlists are preserved by default. Add `-RemoveConfig` to delete them as well.)*

### Mode B: Game Root Proxy (`libHttpClient.GDK.dll`)

Works across **LarpCity, Darner, ReVIctory, VIctory**, and standalone launches by transparently forwarding all **129 named exports** to the backed-up stock DLL.

**Automated (PowerShell):**
```powershell
powershell -ExecutionPolicy Bypass -File .\tools\install.ps1 -GameDir "D:\GTA6\GTA6.Xbox.v1.0.2.1-CYBERLEEK"
```

Safety guarantees of [`tools/install.ps1`](tools/install.ps1):
1. Verifies both `game_scarlett_master.exe` and stock `libHttpClient.GDK.dll` exist in `-GameDir`.
2. Creates a **single-shot backup** `libHttpClient.GDK.orig.dll` and records its SHA-256 + timestamp in `CustomRadio\install_receipt.json`.
3. **Never overwrites an existing `libHttpClient.GDK.orig.dll`** on upgrades or re-runs, preserving the original backup and SHA-256 receipt.
4. Seeds `custom_radio.toml` and `CustomRadio\` only if absent.

**Uninstall (Proxy Mode):**
```powershell
powershell -ExecutionPolicy Bypass -File .\tools\uninstall.ps1 -GameDir "D:\GTA6\GTA6.Xbox.v1.0.2.1-CYBERLEEK"
```
Verifies `libHttpClient.GDK.orig.dll` against `install_receipt.json`, restores the stock `libHttpClient.GDK.dll`, confirms the restored SHA-256 matches byte-for-byte, and only then removes `.orig.dll` (preserving your config and playlists unless `-RemoveConfig` is passed).

---

## Companion GUI: `gta6-radio-manager.exe`

Run `target\release\gta6-radio-manager.exe` (`3.88 MB`) for visual configuration without editing TOML by hand:

1. **Choose Deployment Mode**: Toggle between **Native Mods Folder** (`gta6_custom_radio.dll`) and **Game Root Proxy** (`libHttpClient.GDK.dll` with automatic one-shot `.orig.dll` backup), then pick or auto-detect your Vodka `mods\` or `<GameRoot>` folder.
2. **Manage Stations & Banks**: Add, remove, enable/disable, or reorder custom stations. Each pair of enabled stations maps cleanly to Slot 1 / Slot 2 of a bank (`Bank 1`, `Bank 2`, …).
3. **Audio Folders, Tags & Cover Art**: Pick local music folders, scan supported tracks with live artist/title tag preview, preview `256×256` station covers (or monochrome fallbacks), and set per-station playback mode (`shuffle` / `sequential` / `repeat_one`) and volume (`0.0–2.0`).
4. **Global Settings & Keybindings**: Adjust `master_volume`, `log_level`, `global_media_keys`, and all gamepad/keyboard shortcuts (with one-click reset to defaults).
5. **Save & Deploy**: Saves `custom_radio.toml` (auto hot-reloaded if the game is already running) and deploys the mod DLL in one click.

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
folder = "CustomRadio/NightDrive"
icon = ""
mode = "shuffle"
volume = 1.0
enabled = true
```

---

## Default Controls

Hold **D-Pad Left** (radio wheel hold) + action button on controller to avoid weapon-wheel (`LB`/`L1`) conflicts:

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
- **Safe & Non-Destructive**: Never modifies `audio.rpf`, never touches your 22 stock public stations, never alters save files, and never hooks D3D12 `Present` or Streamline swapchains.
- **Safe Fallback**: If an unexpected game build is detected during ASLR signature scanning, hooks abort cleanly and the proxy acts as a transparent passthrough without crashing.

---

## Build from Source

**Prerequisites**: Windows 10/11 x64, [Rust stable](https://rustup.rs/) (`x86_64-pc-windows-msvc`), and Visual Studio Build Tools (MSVC linker & Windows SDK).

```powershell
# 1. Verify formatting, lints, and full offline test suite (85 tests)
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 2. Build optimized LTO release binaries
cargo build --release --workspace
```

Release outputs:
- `target\release\proxy_libhttpclient.dll` — `3,101,696` bytes (`2.96 MB`, renameable to `libHttpClient.GDK.dll` or `gta6_custom_radio.dll`)
- `target\release\gta6-radio-manager.exe` — `4,071,424` bytes (`3.88 MB`, companion GUI manager)

---

## Documentation

- [Architecture & Technical Deep Dive](docs/architecture.md)
- [Controls, Remapping & `LB+Dpad*` Notes](docs/controls.md)
- [Annotated Example Configuration](config/custom_radio.example.toml)
