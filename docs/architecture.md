# Architecture Overview (`gta6-custom-radio`)

This document describes the clean-room architecture of **GTA VI Custom Radio** for `game_scarlett_master.exe` (Xbox Series retail build `1.0.2.1`, x86-64 PE64 with ASLR).

---

## 1. High-Level Data & Control Flow

```mermaid
flowchart TB
    subgraph Entry["1. Dual-Mode Loader (proxy-libhttpclient)"]
        DLL["DllMain (outside loader lock)"]
        Proxy["Proxy Mode: libHttpClient.GDK.dll\n129-export atomic jump table -> .orig.dll"]
        Mods["Launcher Mods Mode: gta6_custom_radio.dll\nZero game-root edits (Vodka/Larp mods\\)"]
        DLL -->|is_proxy_filename == true| Proxy
        DLL -->|is_proxy_filename == false| Mods
    end

    subgraph Runtime["2. Background Runtime Worker"]
        Cfg["ConfigWatcher (~1s mtime poll)\ncustom_radio.toml + BankManager (K=2 slots)"]
        Dec["AudioPipeline Workers (x2)\nsymphonia + opus-decoder -> HermiteResampler (48 kHz)"]
        Inp["InputRunner (50ms poll)\nXInput / GameInput + GetAsyncKeyState\nChordDetector (longest-chord + 150ms debounce)"]
    end

    subgraph Hooks["3. Clean-Room RAGE Hooks (game-hooks)"]
        Sig["PE64 VirtualQuery Sigscan\nASLR-safe .text matching"]
        Sta["StationTableHook\nRepurposes 2 hidden slots only\nLeaves 22 stock stations intact"]
        Aud["RadioAudioHook (minhook)\naudMixerSubmix::Mix / MixSubmixOutputs /\nAllocMixBuffers <- rtrb lock-free consumer"]
        Hud["HudMetadataHook (minhook)\nfwLocalisedString::GetString\n32-slot UTF-8 ring + 2.5s banner + 256x256 cover cache"]
        Skip["StockSkipController (direct native calls)\nAddTimeOffset / SeekToTrackTime\n20 Stock Music Stations (excludes WKTT & The Wipe)"]
    end

    Proxy --> Cfg
    Mods --> Cfg
    Cfg --> Dec
    Dec -->|rtrb 144,000-sample ring| Aud
    Inp -->|RadioAction| Cfg
    Cfg --> Hud
    Inp -->|Stock Music Next/Prev| Skip
    Sig --> Sta
    Sig --> Aud
    Sig --> Hud
    Sig --> Skip
```

### ASCII Module Topology

```
+-----------------------------------------------------------------------+
|  User Config & GUI                                                    |
|  - custom_radio.toml (UTF-8, BOM-safe, ~1s mtime hot-reload)          |
|  - gta6-radio-manager.exe (egui/eframe GUI + 1-click deploy)          |
+-----------------------------------+-----------------------------------+
                                    |
                                    v
+-----------------------------------------------------------------------+
|  crates/proxy-libhttpclient (cdylib: 2.96 MB / 3,101,696 bytes)       |
|  - Proxy Mode: libHttpClient.GDK.dll (129 exports -> .orig.dll)       |
|  - Mods Mode:  gta6_custom_radio.dll (Vodka/Larp mods\ plugin)        |
|  - Spawns runtime worker outside Windows loader lock                  |
+--------+--------------------------+--------------------------+--------+
         |                          |                          |
         v                          v                          v
+------------------+     +--------------------+     +-------------------+
| crates/          |     | crates/            |     | crates/           |
| radio-core       |     | input-mapper       |     | game-hooks        |
| - ConfigWatcher  |     | - XInput/GameInput |     | - PE64 Sigscan    |
| - BankManager    |     | - Win32 Key Poll   |     | - StationTableHook|
| - symphonia/opus |     | - ChordDetector    |     | - RadioAudioHook  |
| - Hermite 48 kHz |     | - 150ms Debounce   |     | - HudMetadataHook |
| - rtrb RingBuf   |     | - LB+Dpad Suppress |     | - StockSkipCtrl   |
| - 256x256 Covers |     +--------------------+     +-------------------+
+------------------+
```

---

## 2. Five-Crate Workspace Overview

| Crate | Type | Responsibility | Offline Test Suite |
| :--- | :--- | :--- | :--- |
| **`crates/proxy-libhttpclient`** | `cdylib` + `rlib` | Dual-mode entry (`libHttpClient.GDK.dll` 129-export forwarder & `gta6_custom_radio.dll` plugin), config path resolution, structured logger (`CustomRadio\custom_radio.log`), end-to-end runtime controller | 12 tests (`9` unit + `3` PE export tests) |
| **`crates/radio-core`** | `rlib` | TOML config + 1s `ConfigWatcher`, `StationState` & `BankManager` (`K=2` slot banks), `symphonia` + `opus-decoder` + `HermiteResampler` + `rtrb` audio pipeline, `lofty` metadata, `256×256` RGBA cover processor | 27 tests (`1` unit + `9` audio + `9` config + `1` cover + `7` playlist) |
| **`crates/input-mapper`** | `rlib` + `input_tester` | Gamepad (`XInput`/`GameInput`) & keyboard/media-key polling, longest-chord-first matching, `150 ms` debounce, window-focus gating, `LB+Dpad*` suppression signaling | 8 integration tests |
| **`crates/game-hooks`** | `rlib` | `VirtualQuery`-safe PE64 `.text` signature scanner, custom slot activation, lock-free `audMixerSubmix` PCM injection, `fwLocalisedString::GetString` HUD hook, stock 20-station track skip | 27 tests (`5` audio + `8` HUD + `7` sigscan + `7` stock skip) |
| **`crates/radio-manager`** | `rlib` + GUI bin | `egui`/`eframe` desktop manager (`gta6-radio-manager.exe`) with CJK fonts, track scanner, `256×256` cover preview, shortcut editor, and safe dual-mode deployment | 11 tests (`3` lib + `5` bin + `3` deploy) |

---

## 3. Dual-Mode Loader (`proxy-libhttpclient`)

`proxy_libhttpclient.dll` inspects its own file path via `GetModuleFileNameW` on `DLL_PROCESS_ATTACH`:

1. **Proxy Mode (`is_proxy_filename == true`, i.e., `libHttpClient.GDK.dll`)**:
   - Returns immediately from `DllMain` (`DisableThreadLibraryCalls`) without touching loader-locked Win32 APIs.
   - On the first invocation of any of the **129 generated x64 naked/jump thunks** (`build.rs` + `exports.txt`), `BOOTSTRAP_ONCE` resolves `libHttpClient.GDK.orig.dll` from candidate directories and populates `ORIG_PROCS: [AtomicUsize; 129]`.
   - If `.orig.dll` is missing or invalid PE64, every slot safely routes to `fallback_efail` (`E_FAIL = 0x80004005`) rather than jumping to null.
   - Spawns `gta6-radio-runtime` worker thread to run signature scanning and radio initialization.
2. **Launcher Mods Mode (`is_proxy_filename == false`, e.g., `gta6_custom_radio.dll` in Vodka/Larp `mods\`)**:
   - `DllMain` spawns a short-lived bootstrap thread (`native_mod_thread_proc`) outside the loader lock, initializes logging, and launches `gta6-radio-runtime` without touching `<GameRoot>` at all.

**Configuration Resolution Priority** (`resolve_config_path`):
1. `<dll_dir>\custom_radio.toml`
2. `%APPDATA%\GTA6CustomRadio\custom_radio.toml`
3. `<game_root>\custom_radio.toml`

---

## 4. Lock-Free 48 kHz `audMixerSubmix` DSP Injection (`RadioAudioHook`)

Custom station playback uses GTA VI's native audio graph so vehicle cabin reverb, 3D exit attenuation, on-foot earbuds, pause-menu sync, and dialogue auto-ducking work automatically:

1. **Signature-Verified Targets**:
   - `SIG_SUBMIX_MIX` (`audMixerSubmix::Mix`)
   - `SIG_MIX_SUBMIX_OUTPUTS` (`audMixerSubmix::MixSubmixOutputs`)
   - `SIG_ALLOC_SUBMIX_BUFFERS` (`audMixerSubmix::AllocMixBuffers`)
2. **Submix Discovery & Slot Mapping**:
   - `StationTableHook` locates `g_RadioStationManager`, `g_SubmixRegistry`, and `g_MixerDevice` via `.text` RIP-relative signatures (`SIG_RADIO_INIT_CLASS`, `SIG_RADIO_MGR_INIT`, `SIG_RADIO_SUBMIX_INIT`).
   - Only the 2 repurposed custom/hidden slots (`slot0`, `slot1`) are activated (`HIDDEN_FLAG_BIT` cleared); indices `< 22` (all 22 stock stations) are **never modified**.
   - Active hardware slots map each active custom slot to its `Radio_M_%d` (music) and `Radio_S_%d` (stereo/submix) IDs.
3. **Real-Time Thread Guarantees**:
   - Decoder worker threads (`AudioPipeline`) decode via `symphonia` / `opus-decoder`, resample to `48,000 Hz` stereo via `HermiteResampler`, and push `i16` interleaved samples into a bounded lock-free **`rtrb` ring buffer** (`144,000` samples = `1.5 s` stereo ≈ `288 KB` per slot).
   - Inside the `minhook` audio callback detours, `AudioConsumer::read_pcm_i16_stereo` performs **zero heap allocations, zero mutex locks, and zero OS syscalls (`VirtualQuery`)**.
   - `20 ms` (`960`-frame) linear micro-fades smooth every pause, resume, and track switch; buffer underruns emit clean silence (`0i16`).

---

## 5. `fwLocalisedString::GetString` Native HUD Hook (`HudMetadataHook`)

Zero ImGui or DX12 swapchain overlays are drawn. All text metadata flows directly through GTA VI's native localization lookup:

1. **Detour Target**: `SIG_LOCALISED_STRING_GET` (`fwLocalisedString::GetString`), reading the GXT2 hash at offset `+0x28` and flags at `+0x2F`.
2. **Lock-Free 32-Slot UTF-8 Ring Buffers**:
   - Each of the 2 active custom slots maintains `32` pre-allocated `256`-byte NUL-terminated buffers (`RING_SLOTS = 32`, `FIELD_BUF_BYTES = 256`) for `station`, `title`, `artist_plain`, and `artist_banner`.
   - Writers serialize on a cold `WRITER_STATE` mutex, advance `(active_idx + 1) % 32`, and publish via `AtomicUsize::store(..., Ordering::Release)`.
   - The game UI thread performs an L1-cache-friendly atomic hash check and `Acquire` pointer load—zero locks, zero syscalls, zero allocations.
3. **Locale Sanitization & `2.5 s` Banner Flash**:
   - Automatically detects Windows CJK UI language via `GetUserDefaultUILanguage` (`is_cjk_lang_id` for Chinese `0x04`, Japanese `0x11`, Korean `0x12`).
   - On CJK locales, preserves UTF-8 CJK text verbatim; on non-CJK locales, normalizes mode/reload tags (`[顺序]` → `[Seq]`, `[随机]` → `[Shuf]`, `[单曲循环]` → `[Repeat]`, `[已重载]` → `[Reload]`) and replaces unrenderable glyphs safely.
   - Displays transient `2,500 ms` banners on playback mode changes, hot-reloads, and pauses (`banner_expiry_ms` checked before `artist_banner`).
4. **Bounded Cover Staging (`< 8 MB` Cache)**:
   - `upload_slot_cover` validates `256×256` RGBA8 covers (`256 KB` per slot, `512 KB` active across 2 slots, hard cap `2 MB` per slot) and bumps `cover_gen` monotonically without touching D3D12 `Present` or Streamline swapchains (ready for a safe native TXD bridge on Scarlett tiled textures).

---

## 6. Stock 20-Station Track Skip (`StockSkipController`)

When the player is tuned to a stock station (`active_slot.is_none()`), `StockSkipController` calls native RAGE functions resolved via `.text` signatures—**requiring zero `minhook` detours**:

- **Resolved Functions**:
  - `SIG_RADIO_ADD_TIME_OFFSET` (`audRadioStation::AddTimeOffset`)
  - `SIG_RADIO_SEEK_TRACK_TIME` (`audRadioStation::SeekToTrackTime`)
  - `SIG_RADIO_GET_CURRENT_TRACK` (`audRadioStation::GetCurrentTrack`)
  - `SIG_TRACK_GET_DURATION` (`audRadioTrack::GetDuration`)
  - `SIG_TRACK_GET_POSITION` (`audRadioTrack::GetPosition`)
- **Behavior by Station Classification**:
  - **20 Stock Music Stations (`StockStationKind::Music`)**:
    - `NextTrack`: Queries `(duration - position + 1.0)` clamped to `[1.0, 600.0]` seconds (defaulting to `300.0 s` if unavailable) and invokes `AddTimeOffset(station, delta)`, advancing cleanly to the next track and triggering GTA VI's native HUD song update.
    - `PrevTrack`: Calls `SeekToTrackTime(station, 0.0)` to cleanly restart the current track (`SkipOutcome::FallbackRestartTrack`).
  - **2 Stock Talk Stations (`StockStationKind::Talk`)**:
    - *WKTT* & *The Wipe* hashes (`TALK_STATION_HASHES`, including `0xCBCA9AA8`, `0x8AA15692`, and JOAAT variants) return `SkipOutcome::IgnoredTalkStation` on Next/Prev so talk programs remain uninterrupted.

---

## 7. Resource Budgets & Invariants

| Resource / Invariant | Budget / Rule | Measured / Enforced Implementation |
| :--- | :--- | :--- |
| **Proxy / Mod DLL Size** | `< 4 MB` | **`3,101,696` bytes (`2.96 MB`)** via `opt-level = "z"`, `lto = "fat"`, `codegen-units = 1`, `strip = "symbols"` |
| **System RAM Footprint** | `< 30 MB` | Ring buffers `~288 KB × 2 = ~576 KB`; HUD ring `32 × 256 B × 4 × 2 ≈ 64 KB`; single active decoder per slot |
| **Cover Texture Cache** | `< 8 MB` | `256×256×4 = 256 KB` per slot (`512 KB` for 2 slots); hard reject above `2 MB` per slot |
| **Gameplay CPU Load** | `< 0.5%` | Lock-free `rtrb` reads on audio thread; idle condvar sleep when paused; `50 ms` input poll; `1 s` mtime stat |
| **DX12 / Swapchain Safety** | **Zero `Present` Hooks** | No D3D12 `Present`, `ResizeBuffers`, or Streamline hooks — zero FPS/frame-gen or 8 GB VRAM regression |
| **Stock Stations & Saves** | **100% Untouched** | Never modifies `audio.rpf`, never alters stock station indices `< 22`, never writes custom IDs to game saves |
| **ASLR & Version Safety** | **Fail-Safe Passthrough** | Every `.text` signature checks `VirtualQuery` committed executable bounds; mismatch aborts hooks cleanly |
