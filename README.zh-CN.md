# GTA VI Custom Radio（GTA 6 自定义电台）

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Windows%20x64-0078D6.svg)](#从源码构建)
[![Language](https://img.shields.io/badge/Rust-2021-orange.svg)](Cargo.toml)
[![CI](https://img.shields.io/badge/CI-GitHub%20Actions-2088FF.svg)](.github/workflows/ci.yml)

[English](README.md) | [简体中文](README.zh-CN.md)

基于 Rust 编写的 **100% 净室（Clean-Room）、开源、MIT 协议** 的 **GTA VI（`game_scarlett_master.exe`, v1.0.2.1）** 原生自定义电台与全电台切歌 Mod。

将你的本地音乐歌单直接注入 GTA VI 原生车载/步行音频管线，支持 **原生电台栏歌名/歌手/封面显示**、**实时歌单分组（Bank）切换**，以及覆盖 **自定义电台 + 全部 20 个官方音乐电台** 的丝滑切歌——**零额外覆盖层 UI**、**零修改 `audio.rpf`**、**零 DX12 `Present` 钩子**。

## 交流群

欢迎加入 **QQ群：1125453889**，交流使用体验和反馈问题。可直接搜索群号，或扫码加群。

<img src="docs/qq-group.jpg" alt="QQ群 1125453889 加群二维码" width="260">

---

## 核心特性

- **一体化图形客户端（`gta6-radio-manager.exe`）**：
  - 全新 **Vice Studio 暗黑界面**，集 **一键安装 / 更新 / 安全卸载**、自动扫描目录与原生选目录（免手输路径，自动记忆于 `%APPDATA%\GTA6CustomRadio\`）、歌单与封面管理、曲目标签实时搜索，以及 **手柄与键盘实时按键检测录入**于一体，无需任何命令行脚本或手改配置文件。
- **双模式部署（零改游戏目录插件 / 通用代理 DLL）**：
  - **启动器 Mods 模式（推荐）**（`gta6_custom_radio.dll`）：直接部署到启动器的 `mods\` 目录（如 Vodka / Larp 等），**完全不修改游戏根目录**。
  - **游戏根目录代理模式**（`libHttpClient.GDK.dll`）：透明转发全部 **129 个命名导出函数**，兼容主流启动器及直连启动；首次安装自动单次备份原版为 `libHttpClient.GDK.orig.dll` 并记录 **FIPS 180-4 SHA-256 凭证**，卸载时逐字节校验还原。
- **完整保留 22 个官方电台 + 解锁隐藏电台 + 无限自定义分组**：
  - **22 个官方公共电台 100% 保持原样**，同时解锁原生隐藏电台 ***THE VAULT（藏金窟）*** 并完整保留其原版封面与音频。
  - 随你在客户端中增删电台动态同步 **0–2 个独立自定义槽位**（每组 `SLOT_COUNT = 2`），配合游戏内快捷键切换歌单分组（`下一组 Bank` / `上一组 Bank`），支持配置任意数量的 `[[stations]]` 本地歌单。
- **7 种音频格式与无锁 48 kHz 原生 DSP 注入**：
  - 使用 `symphonia` + 纯 Rust `opus-decoder` 与 `HermiteResampler` 实时解码并重采样为 `48 kHz` 立体声 PCM，支持 `.mp3`、`.flac`、`.wav`、`.ogg`、`.m4a`、`.aac`、`.opus`，切歌/暂停均带 `20 ms` 平滑淡入淡出。
  - 直接注入 RAGE `audMixerSubmix`（`Radio_M_*` / `Radio_S_*`），自动享受原版车厢混响、下车 3D 距离衰减、步行耳机以及对白/来电自动压低音量（Auto-Ducking）。
- **原生 HUD 曲目排版 & Scaleform 自定义电台封面**：
  - 通过无锁 32 槽 UTF-8 环形缓冲区，直接在 GTA VI 原生横向电台栏中实时显示 **电台名称**、**歌曲名**、**歌手（自动规范多歌手 `, ` 分隔）** 与 `2.5 s` 状态提示标签（`[随机]`/`[Shuf]`、`[顺序]`/`[Seq]`、`[单曲循环]`/`[Rep1]`、`[已重载]`/`[Reload]`、`[Paused]`）。
  - 在中文/CJK 界面下自动为英文与数字应用 GTA VI 原生窄体 `$font7` 排版标签（`~fo|FontName=$font7~...~fo~`），字号与观感与原版官方电台保持一致。
  - 支持 `.png`、`.jpg`、`.jpeg`、`.bmp`、`.webp` 封面（自动检测目录内 `icon.*`，缺省生成 Rockstar 风格几何封面），缩放为 `256×256` RGBA 并通过 GTA VI 原生 Scaleform TTDB 管线（`CreateGrcTexture` / `ResolveTtdbTexture`）直接渲染——**零 DX12 `Present` 或交换链挂钩**。
- **全电台切歌系统（自定义电台 + 20 个官方音乐电台）**：
  - **自定义电台**：下一首、上一首（256 首随机播放历史回溯）、暂停/继续、模式循环（`shuffle` 随机 / `sequential` 顺序 / `repeat_one` 单曲循环）。
  - **20 个官方音乐电台**：原生支持下一首（`AddTimeOffset`）以及上一首重头重播当前曲目（`SeekToTrackTime(0.0)`）。
  - **2 个官方脱口秀电台（*WKTT*、*The Wipe*）**：自动排除切歌，避免打断脱口秀节目。
- **~1 秒配置热重载 & 极致轻量化资源预算**：
  - 游戏运行中保存 `custom_radio.toml`（UTF-8，兼容 BOM）约 1 秒内自动热重载生效。
  - Mod / 代理 DLL 体积：**`3.00 MB`**（`3,142,144` 字节，低于 `< 4 MB` 预算）
  - 系统内存：`< 30 MB` | 封面纹理缓存：`< 8 MB`（常规 `512 KB`）| 游戏 CPU 开销：`< 0.5%`

---

## 快速上手（安装、配置与卸载）

### 1. 下载并启动客户端

从 GitHub Releases 下载发布包并解压到任意目录，包含两个核心文件：
- `gta6-radio-manager.exe`（一体化安装/卸载与电台管理客户端）
- `gta6_custom_radio.dll`（原生 Mod / 代理 DLL）

双击运行 **`gta6-radio-manager.exe`** 即可开始。

### 2. 一键安装 / 更新（`安装与卸载` 标签页）

首次打开时，软件会自动引导至 **安装与卸载** 页面：

1. **选择安装模式**：
   - **方式 A：启动器 `mods` 文件夹（推荐）**：直接写入 `gta6_custom_radio.dll`，完全不修改游戏根目录，适合支持自动加载 `mods\` 插件的启动器。
   - **方式 B：游戏根目录代理模式（`libHttpClient.GDK.dll`）**：通用兼容各类启动器与直连启动。自动校验 `game_scarlett_master.exe` 与原版 `libHttpClient.GDK.dll`，首次安装自动创建**单次备份** `libHttpClient.GDK.orig.dll`（后续升级绝不覆盖），并在 `CustomRadio\install_receipt.toml` 记录 SHA-256 凭证。
2. **定位安装目录（免手输路径）**：启动时自动扫描本机磁盘中的启动器 `mods` 目录与 GTA VI 游戏根目录并列出一键候选，也可随时点击 **选择目录...** 或 **自动扫描** 定位。所选目录会自动记住于 `%APPDATA%\GTA6CustomRadio\manager_prefs.toml`。
3. **点击 `一键安装 / 更新 Mod`**：请先关闭游戏，然后点击金色按钮完成部署。若目录内尚无 `custom_radio.toml` 将自动初始化（已有配置与歌单绝不会被覆盖）。

### 3. 配置电台、封面与快捷键

- 切至 **电台频道**：增删/排序电台，选择本地音乐文件夹与自定义封面图片（`.png` / `.jpg` / `.bmp` / `.webp`），实时搜索曲目标签，调整单台播放模式与音量。
- 切至 **快捷键与设置**：调整主音量、日志等级、全局媒体键开关，并支持点击任意快捷键胶囊后直接按下你的真实手柄组合键或键盘/媒体键进行**实时检测录入**。
- 点击右上角绿色按钮 **`保存并热重载`**：若游戏正在运行，约 1 秒内自动生效，无需重启游戏。

### 4. 一键安全卸载

关闭游戏后，打开 **安装与卸载** 页面，点击 **`安全卸载 Mod`** → **`确认立即卸载`**：
- **启动器 Mods 模式**：干净移除 `gta6_custom_radio.dll`，不触碰游戏根目录。
- **游戏根目录代理模式**：先核对 `libHttpClient.GDK.orig.dll` 与安装凭证的 SHA-256，还原为原版 `libHttpClient.GDK.dll` 并二次逐字节校验哈希通过后，才删除 `.orig.dll`。
- 默认**保留你的 `custom_radio.toml` 与 `CustomRadio\` 歌单文件**；如需彻底清理，可先打开卸载开关选项。

> **手动安装（高级用户备选）**：
> - **Mods 模式**：将 `gta6_custom_radio.dll` 与 [`config/custom_radio.example.toml`](config/custom_radio.example.toml)（重命名为 `custom_radio.toml`）复制到 `<启动器Mods目录>\`。
> - **代理模式**：先手动备份 `<游戏根目录>\libHttpClient.GDK.dll` 为 `libHttpClient.GDK.orig.dll`，再将 `gta6_custom_radio.dll` 重命名为 `libHttpClient.GDK.dll` 并与 `custom_radio.toml` 一同放入 `<游戏根目录>\`。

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
folder = "CustomRadio/NightDrive"   # 可写相对路径或任意本地绝对路径
icon = ""                           # 可选封面图路径，留空自动识别目录内 icon.*
mode = "shuffle"
volume = 1.0
enabled = true
```

---

## 默认快捷键

手柄默认采用 **按住十字键左（`DpadLeft`，电台轮盘键）+ 功能键** 组合，完美避开武器轮盘（`LB`/`L1`）与电台切换（`RB`/`R1`）冲突：

| 功能 | Xbox / GameInput | DualSense (PS5) | 键盘 / 媒体键 |
| :--- | :--- | :--- | :--- |
| **下一首** *（自定义 + 20 个官方音乐电台）* | `DpadLeft + B` | `十字键左 + ○` | `Ctrl + ]` / `MediaNext` |
| **上一首** *（自定义历史 / 官方重播本首）* | `DpadLeft + X` | `十字键左 + □` | `Ctrl + [` / `MediaPrev` |
| **暂停 / 继续** *（自定义电台）* | `DpadLeft + Y` | `十字键左 + △` | `Ctrl + \` / `MediaPlayPause` |
| **切换播放模式** *（随机 / 顺序 / 单曲循环）* | `DpadLeft + RT` | `十字键左 + R2` | `Ctrl + Shift + L` |
| **下一组电台 Bank** | `DpadLeft + B + Y` | `十字键左 + ○ + △` | `Ctrl + Alt + ]` |
| **上一组电台 Bank** | `DpadLeft + X + Y` | `十字键左 + □ + △` | `Ctrl + Alt + [` |
| **立即热重载配置** | `DpadLeft + LT` | `十字键左 + L2` | `Ctrl + Shift + R` |
| **总开关（静音/恢复自定义电台）** | *（默认未绑定）* | *（默认未绑定）* | `Ctrl + Shift + M` |

详细按键映射语法、别名及 `LB+Dpad*` 冲突说明请参阅 [`docs/controls.md`](docs/controls.md)。

---

## 净室开源与 MIT 协议承诺

- **100% 净室 & MIT 开源**：本仓库所有代码均为基于 [MIT 协议](LICENSE) 的原创 Rust 实现，绝无任何来自闭源第三方 Mod 的反编译或复制代码。
- **零版权素材捆绑**：仓库不包含任何音乐文件、游戏二进制文件或受版权保护的图像资源。
- **安全无破坏**：绝不修改 `audio.rpf`、不修改 22 个官方公共电台、不向游戏存档写入自定义 ID，亦不挂钩 D3D12 `Present` 或 Streamline 交换链。
- **安全降级保障**：若遇到不匹配的游戏版本导致 ASLR 特征码扫描失败，Hook 会自动中止并安全退化为透明代理/空载，确保游戏不崩溃。

---

## 从源码构建

**环境要求**：Windows 10/11 x64、[Rust stable](https://rustup.rs/)（`x86_64-pc-windows-msvc`）以及 Visual Studio Build Tools（MSVC 链接器与 Windows SDK）。

```powershell
# 1. 检查格式、静态 Lint 与离线测试套件（共 101 项测试）
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 2.（可选）指定本地游戏主程序路径，额外运行特征码唯一性校验测试
$env:GTA6_GAME_EXE = "C:\Path\To\GTA6\game_scarlett_master.exe"
cargo test -p game-hooks

# 3. 编译 LTO 优化的 Release 产物
cargo build --release --workspace
```

编译产物：
- `target\release\proxy_libhttpclient.dll` — `3,142,144` 字节（`3.00 MB`，可重命名为 `gta6_custom_radio.dll` 或 `libHttpClient.GDK.dll`）
- `target\release\gta6-radio-manager.exe` — `4,179,968` 字节（`3.99 MB`，一体化安装/卸载与电台桌面客户端）

---

## 相关文档

- [系统架构与底层实现说明](docs/architecture.md)
- [控制器按键表、自定义映射与 `LB+Dpad*` 说明](docs/controls.md)
- [配置文件示例模板](config/custom_radio.example.toml)
