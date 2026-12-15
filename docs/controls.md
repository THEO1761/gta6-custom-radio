# Controls & Keybindings (`gta6-custom-radio`)

Complete bilingual (English + 简体中文) reference for gamepad chords, keyboard shortcuts, media keys, and custom remapping in `custom_radio.toml`.

---

## 1. Default Bindings (`config/custom_radio.example.toml`)

Hold **D-Pad Left (`DpadLeft`)** + action button on your controller to control playback while avoiding weapon-wheel (`LB`/`L1`) conflicts.

手柄默认使用 **按住十字键左（`DpadLeft`）+ 功能键**，与游戏内电台轮盘操作一致，完全避开武器轮盘（`LB`/`L1`）冲突。

| Action / 功能 | Custom Station Behavior<br>自定义电台行为 | Stock Music (20 Stations)<br>官方音乐电台 (20 台) | Xbox / GameInput | DualSense (PS5) | Keyboard / Media Key<br>键盘 / 媒体键 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Next Track**<br>下一首 | Advance to next track (shuffle/seq/repeat)<br>切换至下一首 | Native track advance (`AddTimeOffset`)<br>原生切换下一首并刷新 HUD | `DpadLeft+B` | `D-Pad Left + Circle (○)` | `Ctrl+]`<br>`MediaNext` |
| **Previous Track**<br>上一首 | Back in 256-track history / previous track<br>返回播放历史上一首 | Restart current track from `0.0s`<br>重头重播当前曲目 | `DpadLeft+X` | `D-Pad Left + Square (□)` | `Ctrl+[`<br>`MediaPrev` |
| **Pause / Resume**<br>暂停 / 继续 | Toggle playback with 20ms micro-fade<br>20ms 平滑淡入淡出暂停/恢复 | *(Controls custom slot 0 when off-custom)*<br>*（切离自定义台时仍控制自定义槽位 0）* | `DpadLeft+Y` | `D-Pad Left + Triangle (△)` | `Ctrl+\`<br>`MediaPlayPause` |
| **Cycle Playback Mode**<br>切换播放模式 | Cycle `shuffle` → `sequential` → `repeat_one` + 2.5s HUD tag<br>循环切换随机/顺序/单曲循环 | *(Controls custom slot 0 when off-custom)*<br>*（切离自定义台时仍控制自定义槽位 0）* | `DpadLeft+RT` | `D-Pad Left + R2` | `Ctrl+Shift+L` |
| **Next Station Bank**<br>下一组电台 Bank | Swap active 2-station bank forward<br>向前切换下一组 2 个自定义电台 | Works globally across banks<br>全局生效 | `DpadLeft+B+Y` | `D-Pad Left + Circle (○) + Triangle (△)` | `Ctrl+Alt+]` |
| **Prev Station Bank**<br>上一组电台 Bank | Swap active 2-station bank backward<br>向后切换上一组 2 个自定义电台 | Works globally across banks<br>全局生效 | `DpadLeft+X+Y` | `D-Pad Left + Square (□) + Triangle (△)` | `Ctrl+Alt+[` |
| **Hot Reload Config**<br>立即热重载配置 | Reload `custom_radio.toml` & playlists + `[Reload]`/`[已重载]` banner<br>立即重载配置与歌单 | Works globally<br>全局生效 | `DpadLeft+LT` | `D-Pad Left + L2` | `Ctrl+Shift+R` |
| **Toggle Master Radio**<br>总开关 | Mute/unmute all custom stations<br>静音/恢复所有自定义电台 | Works globally<br>全局生效 | *(Unbound / 未绑定)* | *(Unbound / 未绑定)* | `Ctrl+Shift+M` |

> **Talk Stations Note / 脱口秀电台说明**:
> The 2 stock talk stations (**WKTT** and **The Wipe**) automatically ignore **Next Track** and **Previous Track** (`SkipOutcome::IgnoredTalkStation`) so talk segments are never accidentally skipped.
> 两个官方脱口秀电台（**WKTT** 与 **The Wipe**）会自动忽略上/下一首切歌指令，不会打断节目对话。

---

## 2. Why `DpadLeft+*` Defaults & `LB+Dpad*` Notes

### Why `DpadLeft+*` Is the Default (为什么默认采用 `DpadLeft+*`)
- In GTA VI, **holding `LB` (`L1`)** opens the **weapon wheel** on foot or triggers **drive-by aim/fire** inside vehicles, and **tapping `RB` (`R1`)** while holding `DpadLeft` switches to the next radio station.
- **Holding `DpadLeft`** is GTA VI's native radio wheel hold, making `DpadLeft+B`, `DpadLeft+X`, `DpadLeft+Y`, `DpadLeft+RT`, and `DpadLeft+LT` natural and conflict-free while driving or on foot.
- 在 GTA VI 中，**`LB`（`L1`）** 对应武器轮盘/车内瞄准，而按住 `DpadLeft` 时按 **`RB`（`R1`）** 会直接切换到下一个电台；因此默认采用 **`DpadLeft` + `B / X / Y / RT / LT`**，切歌顺手且零按键冲突。

### Using `LB+Dpad*` Manually (`LB+Dpad*` 注意事项)
If you deliberately configure a gamepad chord combining `LB` (`L1`) with any D-Pad direction (for example `next_track_pad = "LB+DpadRight"`):
- `input-mapper` automatically sets `suppresses_dpad = true` on that `PadBinding` (`GameInputSuppressor::should_suppress_dpad`), signaling that native D-Pad navigation should be suppressed while that chord is held.
- However, `LB` itself still remains bound to the game's weapon/aim action unless handled by your controller profile. Use `DpadLeft+*` unless you specifically prefer `LB+Dpad*` (such as with a remapped controller profile).
- Note also that **3-button chords** (like `DpadLeft+B+Y`) always take **longest-chord priority** over **2-button chords** (like `DpadLeft+B` or `DpadLeft+Y`), and a **150 ms debounce** (`DEBOUNCE_MS = 150`) prevents accidental double-triggers.

---

## 3. Customizing Bindings in `custom_radio.toml`

Edit the `[controls]` table in `custom_radio.toml` (or use `gta6-radio-manager.exe` → **快捷键与设置** tab). Changes reload automatically within ~1 second while the game runs.

```toml
[controls]
next_track_pad = "DpadLeft+B"
prev_track_pad = "DpadLeft+X"
pause_pad = "DpadLeft+Y"
cycle_mode_pad = "DpadLeft+RT"
next_bank_pad = "DpadLeft+B+Y"
prev_bank_pad = "DpadLeft+X+Y"
hot_reload_pad = "DpadLeft+LT"
toggle_master_pad = ""            # Leave empty "" to disable gamepad binding

# Keyboard bindings accept either a single string ("Ctrl+]") or an array (["Ctrl+]", "MediaNext"])
next_track_key = ["Ctrl+]", "MediaNext"]
prev_track_key = ["Ctrl+[", "MediaPrev"]
pause_key = ["Ctrl+\\", "MediaPlayPause"]
cycle_mode_key = ["Ctrl+Shift+L"]
next_bank_key = ["Ctrl+Alt+]"]
prev_bank_key = ["Ctrl+Alt+["]
hot_reload_key = ["Ctrl+Shift+R"]
toggle_master_key = ["Ctrl+Shift+M"]

# Set true to allow MediaNext / MediaPrev / MediaPlayPause even when GTA VI is unfocused
global_media_keys = false
```

### Supported Gamepad Tokens (Case-Insensitive, Joined with `+`)

| Token Aliases | XInput / Xbox | DualSense |
| :--- | :--- | :--- |
| `LB`, `L1`, `LeftShoulder`, `Left_Shoulder` | `LB` | `L1` |
| `RB`, `R1`, `RightShoulder`, `Right_Shoulder` | `RB` | `R1` |
| `LT`, `L2`, `LeftTrigger`, `Left_Trigger` | `LT` | `L2` |
| `RT`, `R2`, `RightTrigger`, `Right_Trigger` | `RT` | `R2` |
| `View`, `Back`, `Select` | `View` / `Back` | `Create` / `Share` |
| `Start`, `Menu` | `Start` / `Menu` | `Options` |
| `LS`, `L3`, `LeftThumb`, `Left_Thumb` | Left Stick Click | `L3` |
| `RS`, `R3`, `RightThumb`, `Right_Thumb` | Right Stick Click | `R3` |
| `A`, `B`, `X`, `Y` | `A`, `B`, `X`, `Y` | `Cross`, `Circle`, `Square`, `Triangle` |
| `DpadUp` (`Dpad_Up`, `Up`), `DpadDown` (`Dpad_Down`, `Down`), `DpadLeft` (`Dpad_Left`, `Left`), `DpadRight` (`Dpad_Right`, `Right`) | D-Pad | D-Pad |

### Supported Keyboard & Media Key Tokens (Case-Insensitive, Joined with `+`)

- **Modifiers**: `Ctrl` (`Control`, `LCtrl`, `RCtrl`), `Shift` (`LShift`, `RShift`), `Alt` (`Menu`, `LAlt`, `RAlt`)
- **Media Keys**: `MediaNext` (`Media_Next`, `MediaNextTrack`), `MediaPrev` (`Media_Prev`, `MediaPreviousTrack`), `MediaPlayPause` (`Media_Play_Pause`, `PlayPause`), `MediaStop` (`Media_Stop`)
- **Letters & Digits**: `A`–`Z`, `0`–`9`
- **Function & Numpad Keys**: `F1`–`F24`, `Numpad0`–`Numpad9` (`Num0`–`Num9`)
- **Navigation & Punctuation**: `Tab`, `Space` (`Spacebar`), `Enter` (`Return`), `Esc` (`Escape`), `Backspace` (`Back`), `Insert` (`Ins`), `Delete` (`Del`), `Home`, `End`, `PageUp` (`PgUp`), `PageDown` (`PgDn`), `Left`, `Up`, `Right`, `Down`, `[` (`LBracket`), `]` (`RBracket`), `\` (`Backslash`), `;` (`Semicolon`), `=` (`Plus`, `Equals`), `,` (`Comma`), `-` (`Minus`), `.` (`Period`), `/` (`Slash`), `` ` `` (`Grave`, `Tilde`), `'` (`Quote`)

> **Note on Window Focus / 窗口焦点说明**:
> Standard keyboard shortcuts only fire when the GTA VI game window is focused. Media keys (`MediaNext`, `MediaPrev`, `MediaPlayPause`, `MediaStop`) also require focus by default, unless you set `global_media_keys = true`.
> 普通键盘快捷键仅在 GTA VI 窗口处于前台焦点时生效；媒体键默认同样需要游戏窗口聚焦，如需全局切歌可将 `global_media_keys` 设为 `true`。

---

## 4. Testing Bindings Offline (`input_tester`)

You can verify controller chords and keyboard shortcuts without launching the game using the built-in diagnostic tool:

```powershell
cargo run -p input-mapper --bin input_tester
```
