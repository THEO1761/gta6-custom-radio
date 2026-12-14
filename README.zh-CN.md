# GTA VI Custom Radio（GTA 6 自定义电台）

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Windows%20x64-0078D6.svg)](#从源码构建)
[![Language](https://img.shields.io/badge/Rust-2021-orange.svg)](Cargo.toml)
[![CI](https://img.shields.io/badge/CI-GitHub%20Actions-2088FF.svg)](.github/workflows/ci.yml)

[English](README.md) | [简体中文](README.zh-CN.md)

基于 Rust 编写的 **100% 净室（Clean-Room）、开源、MIT 协议** 的 **GTA VI（`game_scarlett_master.exe`, v1.0.2.1）** 原生自定义电台与全电台切歌 Mod。

将你的本地音乐歌单直接注入 GTA VI 原生车载/步行音频管线，配合原生 HUD 曲目显示、实时歌单分组（Bank）切换，以及覆盖 **自定义电台 + 全部 20 个官方音乐电台** 的切歌控制——**零额外覆盖层 UI**、**零修改 `audio.rpf`**、**零 DX12 `Present` 钩子**。

---

## 核心特性

- **双模式部署（零改游戏目录插件 / 通用代理 DLL）**：
  - **启动器 Mods 模式**（`gta6_custom_radio.dll`）：直接放入 Vodka / Larp 启动器的 `mods\` 目录，**完全不修改游戏根目录**。
  - **游戏根目录代理模式**（`libHttpClient.GDK.dll`）：完整转发全部 **129 个命名导出函数**，兼容 LarpCity、Darner、ReVIctory、VIctory 等启动器及直连启动。
- **无限自定义电台（Bank 分组实时热切换）**：
  - 通过复用 2 个内置隐藏/解锁电台槽位（每组 `SLOT_COUNT = 2`），保证 **22 个官方公共电台 100% 完整无损**。
  - 在游戏内随时通过快捷键切换歌单分组（`下一组 Bank` / `上一组 Bank`），支持配置任意数量的 `[[stations]]` 本地歌单。
- **7 种音频格式与无锁 48 kHz 原生 DSP 注入**：
  - 使用 `symphonia` + 纯 Rust `opus-decoder` 与 `HermiteResampler` 实时解码并重采样为 `48 kHz` 立体声 PCM，支持 `.mp3`、`.flac`、`.wav`、`.ogg`、`.m4a`、`.aac`、`.opus`，切歌/暂停均带 `20 ms` 平滑淡入淡出。
  - 直接注入 RAGE `audMixerSubmix`（`Radio_M_*` / `Radio_S_*`），自动享受原版车厢混响、下车 3D 距离衰减、步行耳机以及对白/来电自动压低音量（Auto-Ducking）。
- **全电台切歌系统（自定义电台 + 20 个官方音乐电台）**：
  - **自定义电台**：下一首、上一首（256 首随机播放历史回溯）、暂停/继续、模式循环（`shuffle` 随机 / `sequential` 顺序 / `repeat_one` 单曲循环）。
  - **20 个官方音乐电台**：原生支持下一首（`AddTimeOffset`）以及上一首重头重播当前曲目（`SeekToTrackTime(0.0)`）。
  - **2 个官方脱口秀电台（*WKTT*、*The Wipe*）**：自动排除切歌，避免打断脱口秀节目。
- **原生 HUD 文本与封面缓存**：
  - 通过无锁 32 槽 UTF-8 环形缓冲区在原生 `fwLocalisedString::GetString` 中实时覆写自定义电台名称（`slot.name_hash`），自动检测系统 CJK 语言环境并在非 CJK 字体下优雅降级为 Latin/ASCII。
  - 在 `HudMetadataHook` 中同步暂存歌名、歌手与 `2.5 s` 状态提示标签（`[随机]`/`[Shuf]`、`[顺序]`/`[Seq]`、`[单曲循环]`/`[Rep1]`、`[已重载]`/`[Reload]`、`[Paused]`），等待后续映射曲目 GXT2 哈希即可直出。
  - 支持 `.png`、`.jpg`、`.jpeg`、`.bmp`、`.webp` 封面（自动检测歌单目录内 `icon.*`），裁剪缩放至 `256×256` RGBA（缺失时生成 Rockstar 风格黑白几何封面），安全暂存于 `< 8 MB` 内存中以待后续接入 Scarlett TXD 桥接（零 DX12 `Present` Hook）。
- **~1 秒配置热重载 & 图形化管理器 GUI**：
  - 运行中修改 `custom_radio.toml`（UTF-8，兼容 BOM）后约 1 秒内自动热重载生效。
  - 附带独立桌面管理器 **`gta6-radio-manager.exe`**（基于 `egui`），零代码编辑歌单、试扫曲目标签、预览封面并一键部署。
- **极致轻量化资源预算**：
  - Mod / 代理 DLL 体积：**`2.96 MB`**（`3,101,696` 字节，远低于 `< 4 MB` 预算）
  - 系统内存：`< 30 MB` | 封面缓存：`< 8 MB`（常规 `512 KB`）| 游戏 CPU 开销：`< 0.5%`

---

## 安装指南

你可以使用 [`tools/install.ps1`](tools/install.ps1)（兼容 **Windows PowerShell 5.1+**）、配套图形界面 **`gta6-radio-manager.exe`**，或手动复制文件完成安装。

### 方式 A：启动器 Mods 目录模式（推荐 — 零修改游戏根目录）

适合 Vodka / Larp 等会自动加载 `mods\` 下原生 `.dll` 插件的启动器。

**PowerShell 一键安装：**
```powershell
powershell -ExecutionPolicy Bypass -File .\tools\install.ps1 -ModsDir "D:\GTA6\lau\GAMER520\vodka-v0.5.5\mods"
```
*（若使用单独下载的 Release DLL，可额外传入 `-DllPath <DLL路径>`。）*

脚本将自动部署：
- `<ModsDir>\gta6_custom_radio.dll`
- `<ModsDir>\custom_radio.toml` *（仅在不存在时从 [`config/custom_radio.example.toml`](config/custom_radio.example.toml) 初始化，绝不覆盖已有配置）*
- `<ModsDir>\CustomRadio\install_receipt.json`

**安全卸载（Mods 模式）：**
```powershell
powershell -ExecutionPolicy Bypass -File .\tools\uninstall.ps1 -ModsDir "D:\GTA6\lau\GAMER520\vodka-v0.5.5\mods"
```
*（默认保留你的 `custom_radio.toml` 和 `CustomRadio\` 歌单文件；如需一并清除，可追加 `-RemoveConfig`。）*

### 方式 B：游戏根目录代理模式（`libHttpClient.GDK.dll`）

通过透明转发全部 **129 个原版导出函数**，通用兼容 LarpCity、Darner、ReVIctory、VIctory 及直连启动。

**PowerShell 一键安装：**
```powershell
powershell -ExecutionPolicy Bypass -File .\tools\install.ps1 -GameDir "D:\GTA6\GTA6.Xbox.v1.0.2.1-CYBERLEEK"
```

[`tools/install.ps1`](tools/install.ps1) 的安全机制：
1. 严格校验 `-GameDir` 下同时存在 `game_scarlett_master.exe` 与原版 `libHttpClient.GDK.dll`。
2. 首次安装自动创建 **单次备份** `libHttpClient.GDK.orig.dll`，并在 `CustomRadio\install_receipt.json` 记录原始 SHA-256 与时间戳。
3. **二次覆盖安装或升级时绝不覆盖已存在的 `libHttpClient.GDK.orig.dll`**，始终保留原始备份与 SHA-256 凭证。
4. 仅在缺失时初始化 `custom_radio.toml` 与 `CustomRadio\` 目录。

**安全卸载（代理模式）：**
```powershell
powershell -ExecutionPolicy Bypass -File .\tools\uninstall.ps1 -GameDir "D:\GTA6\GTA6.Xbox.v1.0.2.1-CYBERLEEK"
```
卸载脚本会核对 `libHttpClient.GDK.orig.dll` 与 `install_receipt.json` 的 SHA-256，还原为 `libHttpClient.GDK.dll` 并二次校验哈希一致后，才会删除 `.orig.dll`（默认保留配置与歌单，追加 `-RemoveConfig` 可全清）。

---

## 配套图形管理器：`gta6-radio-manager.exe`

运行 `target\release\gta6-radio-manager.exe`（`3.88 MB`）即可免手写配置文件进行可视化管理：

1. **选择部署模式**：在 **启动器 Mods 目录模式**（`gta6_custom_radio.dll`）与 **游戏根目录代理模式**（`libHttpClient.GDK.dll`，内置防覆盖 `.orig.dll` 备份）间切换，并自动探测或手动选择目标目录。
2. **电台与 Bank 分组管理**：添加、删除、启用/禁用或调整电台顺序；每 2 个启用的电台自动映射为一个 Bank（`Bank 1`、`Bank 2`……）。
3. **音乐文件夹扫描与封面预览**：选择本地音乐目录并扫描支持格式的音频与标签（曲名/歌手），预览 `256×256` 封面（或默认黑白几何图标），设置单台播放模式与音量（`0.0–2.0`）。
4. **全局设置与快捷键编辑**：调节主音量 `master_volume`、日志等级 `log_level`、`global_media_keys`，可视化编辑手柄组合键与键盘快捷键（支持一键恢复默认）。
5. **一键保存并部署**：写入 `custom_radio.toml`（游戏运行中自动热重载）并复制最新 Mod DLL。

---

## 配置文件与日志路径

运行时按以下优先级查找 `custom_radio.toml`：
1. `<DLL所在目录>\custom_radio.toml`
2. `%APPDATA%\GTA6CustomRadio\custom_radio.toml`
3. `<游戏根目录>\custom_radio.toml`

运行日志输出至 `<根目录>\CustomRadio\custom_radio.log`（支持 `error | warn | info | debug`）。

完整配置示例见 [`config/custom_radio.example.toml`](config/custom_radio.example.toml)：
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

## 默认快捷键

手柄默认采用 **长按十字键左（`DpadLeft`，开启/按住电台轮盘）+ 功能键** 组合，完美避开武器轮盘（`LB`/`L1`）冲突：

| 功能 | Xbox / GameInput | DualSense (PS5) | 键盘 / 媒体键 |
| :--- | :--- | :--- | :--- |
| **下一首** *（自定义 + 20 个官方音乐电台）* | `DpadLeft + RB` | `十字键左 + R1` | `Ctrl + ]` / `MediaNext` |
| **上一首** *（自定义历史 / 官方重播本首）* | `DpadLeft + X` | `十字键左 + □` | `Ctrl + [` / `MediaPrev` |
| **暂停 / 继续** *（自定义电台）* | `DpadLeft + Y` | `十字键左 + △` | `Ctrl + \` / `MediaPlayPause` |
| **切换播放模式** *（随机 / 顺序 / 单曲循环）* | `DpadLeft + RS` | `十字键左 + R3` | `Ctrl + Shift + L` |
| **下一组电台 Bank** | `DpadLeft + RB + Y` | `十字键左 + R1 + △` | `Ctrl + Alt + ]` |
| **上一组电台 Bank** | `DpadLeft + X + Y` | `十字键左 + □ + △` | `Ctrl + Alt + [` |
| **立即热重载配置** | `DpadLeft + View` | `十字键左 + Create` | `Ctrl + Shift + R` |
| **总开关（静音/恢复自定义电台）** | *（默认未绑定）* | *（默认未绑定）* | `Ctrl + Shift + M` |

详细按键映射语法、别名及 `LB+Dpad*` 冲突说明请参阅 [`docs/controls.md`](docs/controls.md)。

---

## 净室开源与 MIT 协议承诺

- **100% 净室 & MIT 开源**：本仓库所有代码均为基于 [MIT 协议](LICENSE) 的原创 Rust 实现，绝无任何来自闭源第三方 Mod 的反编译或复制代码。
- **零版权素材捆绑**：仓库不包含任何音乐文件、游戏二进制文件或受版权保护的图像资源。
- **安全无破坏**：绝不修改 `audio.rpf`、不修改 22 个官方公共电台、不污染游戏存档，亦不挂钩 D3D12 `Present` 或 Streamline 交换链。
- **安全降级保障**：若遇到不匹配的游戏版本导致 ASLR 特征码扫描失败，Hook 会自动中止并安全退化为透明代理/空载，确保游戏不崩溃。

---

## 从源码构建

**环境要求**：Windows 10/11 x64、[Rust stable](https://rustup.rs/)（`x86_64-pc-windows-msvc`）以及 Visual Studio Build Tools（MSVC 链接器与 Windows SDK）。

```powershell
# 1. 检查格式、静态 Lint 与离线测试套件（共 85 项测试）
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 2. 编译 LTO 优化的 Release 产物
cargo build --release --workspace
```

编译产物：
- `target\release\proxy_libhttpclient.dll` — `3,101,696` 字节（`2.96 MB`，可重命名为 `libHttpClient.GDK.dll` 或 `gta6_custom_radio.dll`）
- `target\release\gta6-radio-manager.exe` — `4,071,424` 字节（`3.88 MB`，配套桌面管理器 GUI）

---

## 相关文档

- [系统架构与底层实现说明](docs/architecture.md)
- [控制器按键表、自定义映射与 `LB+Dpad*` 说明](docs/controls.md)
- [配置文件示例模板](config/custom_radio.example.toml)
