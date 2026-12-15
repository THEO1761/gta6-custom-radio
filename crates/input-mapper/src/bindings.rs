//! Remappable gamepad chord and keyboard shortcut parsing.

use std::fmt;

use radio_core::config::ControlsConfig;

/// Actions triggered by gamepad chords or keyboard/media shortcuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RadioAction {
    NextTrack,
    PrevTrack,
    PauseResume,
    CycleMode,
    NextBank,
    PrevBank,
    HotReload,
    ToggleMaster,
}

impl fmt::Display for RadioAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::NextTrack => "NextTrack",
            Self::PrevTrack => "PrevTrack",
            Self::PauseResume => "PauseResume",
            Self::CycleMode => "CycleMode",
            Self::NextBank => "NextBank",
            Self::PrevBank => "PrevBank",
            Self::HotReload => "HotReload",
            Self::ToggleMaster => "ToggleMaster",
        };
        f.write_str(name)
    }
}

/// Standard XInput gamepad button bitflags (`XINPUT_GAMEPAD_*`) plus synthetic trigger bits.
pub mod pad_bits {
    pub const DPAD_UP: u16 = 0x0001;
    pub const DPAD_DOWN: u16 = 0x0002;
    pub const DPAD_LEFT: u16 = 0x0004;
    pub const DPAD_RIGHT: u16 = 0x0008;
    pub const START: u16 = 0x0010;
    pub const VIEW: u16 = 0x0020;
    pub const BACK: u16 = VIEW;
    pub const LS: u16 = 0x0040;
    pub const RS: u16 = 0x0080;
    pub const LB: u16 = 0x0100;
    pub const RB: u16 = 0x0200;
    pub const LT: u16 = 0x0400;
    pub const RT: u16 = 0x0800;
    pub const A: u16 = 0x1000;
    pub const B: u16 = 0x2000;
    pub const X: u16 = 0x4000;
    pub const Y: u16 = 0x8000;
    pub const DPAD_MASK: u16 = DPAD_UP | DPAD_DOWN | DPAD_LEFT | DPAD_RIGHT;
}

const VK_BACK: u16 = 0x08;
const VK_TAB: u16 = 0x09;
const VK_RETURN: u16 = 0x0D;
const VK_SHIFT: u16 = 0x10;
const VK_CONTROL: u16 = 0x11;
const VK_MENU: u16 = 0x12;
const VK_ESCAPE: u16 = 0x1B;
const VK_SPACE: u16 = 0x20;
const VK_PRIOR: u16 = 0x21;
const VK_NEXT: u16 = 0x22;
const VK_END: u16 = 0x23;
const VK_HOME: u16 = 0x24;
const VK_LEFT: u16 = 0x25;
const VK_UP: u16 = 0x26;
const VK_RIGHT: u16 = 0x27;
const VK_DOWN: u16 = 0x28;
const VK_INSERT: u16 = 0x2D;
const VK_DELETE: u16 = 0x2E;
const VK_F1: u16 = 0x70;
const VK_NUMPAD0: u16 = 0x60;
const VK_MEDIA_NEXT_TRACK: u16 = 0xB0;
const VK_MEDIA_PREV_TRACK: u16 = 0xB1;
const VK_MEDIA_STOP: u16 = 0xB2;
const VK_MEDIA_PLAY_PAUSE: u16 = 0xB3;
const VK_OEM_1: u16 = 0xBA;
const VK_OEM_PLUS: u16 = 0xBB;
const VK_OEM_COMMA: u16 = 0xBC;
const VK_OEM_MINUS: u16 = 0xBD;
const VK_OEM_PERIOD: u16 = 0xBE;
const VK_OEM_2: u16 = 0xBF;
const VK_OEM_3: u16 = 0xC0;
const VK_OEM_4: u16 = 0xDB;
const VK_OEM_5: u16 = 0xDC;
const VK_OEM_6: u16 = 0xDD;
const VK_OEM_7: u16 = 0xDE;

/// Parsed gamepad chord binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PadBinding {
    pub action: RadioAction,
    pub mask: u16,
    pub suppresses_dpad: bool,
}

/// Parsed keyboard or media-key shortcut binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyBinding {
    pub action: RadioAction,
    pub vks: Vec<u16>,
    pub is_media_key: bool,
}

/// Compiled, longest-chord-first gamepad and keyboard bindings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputBindings {
    pad_bindings: Vec<PadBinding>,
    key_bindings: Vec<KeyBinding>,
    global_media_keys: bool,
}

impl InputBindings {
    /// Parses `ControlsConfig` bindings and orders chords from longest to shortest.
    pub fn from_config(cfg: &ControlsConfig) -> Self {
        let entries = [
            (
                RadioAction::NextTrack,
                cfg.next_track_pad.as_str(),
                cfg.next_track_key.as_slice(),
            ),
            (
                RadioAction::PrevTrack,
                cfg.prev_track_pad.as_str(),
                cfg.prev_track_key.as_slice(),
            ),
            (
                RadioAction::PauseResume,
                cfg.pause_pad.as_str(),
                cfg.pause_key.as_slice(),
            ),
            (
                RadioAction::CycleMode,
                cfg.cycle_mode_pad.as_str(),
                cfg.cycle_mode_key.as_slice(),
            ),
            (
                RadioAction::NextBank,
                cfg.next_bank_pad.as_str(),
                cfg.next_bank_key.as_slice(),
            ),
            (
                RadioAction::PrevBank,
                cfg.prev_bank_pad.as_str(),
                cfg.prev_bank_key.as_slice(),
            ),
            (
                RadioAction::HotReload,
                cfg.hot_reload_pad.as_str(),
                cfg.hot_reload_key.as_slice(),
            ),
            (
                RadioAction::ToggleMaster,
                cfg.toggle_master_pad.as_str(),
                cfg.toggle_master_key.as_slice(),
            ),
        ];

        let mut pad_bindings = Vec::new();
        let mut key_bindings = Vec::new();

        for (action, pad_str, key_list) in entries {
            if let Some(mask) = parse_pad_chord(pad_str) {
                let suppresses_dpad =
                    (mask & pad_bits::LB) != 0 && (mask & pad_bits::DPAD_MASK) != 0;
                pad_bindings.push(PadBinding {
                    action,
                    mask,
                    suppresses_dpad,
                });
            }

            for raw_key in key_list {
                if let Some(mut vks) = parse_key_chord(raw_key) {
                    vks.sort_unstable();
                    vks.dedup();
                    let is_media_key = vks.iter().any(|&vk| is_media_vk(vk))
                        && vks.iter().all(|&vk| is_media_vk(vk) || is_modifier_vk(vk));
                    key_bindings.push(KeyBinding {
                        action,
                        vks,
                        is_media_key,
                    });
                }
            }
        }

        // Longest-chord priority: 3-button chords shadow 2-button chords, etc.
        pad_bindings.sort_by_key(|b| std::cmp::Reverse(b.mask.count_ones()));
        key_bindings.sort_by_key(|b| std::cmp::Reverse(b.vks.len()));

        Self {
            pad_bindings,
            key_bindings,
            global_media_keys: cfg.global_media_keys,
        }
    }

    pub fn pad_bindings(&self) -> &[PadBinding] {
        &self.pad_bindings
    }

    pub fn key_bindings(&self) -> &[KeyBinding] {
        &self.key_bindings
    }

    pub fn global_media_keys(&self) -> bool {
        self.global_media_keys
    }

    /// Returns `true` if `mask` matches an exact configured gamepad binding.
    pub fn has_pad_chord(&self, mask: u16) -> bool {
        self.pad_bindings.iter().any(|b| b.mask == mask)
    }

    /// Returns `true` if `vks` matches an exact configured keyboard binding.
    pub fn has_key_chord(&self, vks: &[u16]) -> bool {
        let mut normalized = vks.to_vec();
        normalized.sort_unstable();
        normalized.dedup();
        self.key_bindings.iter().any(|b| b.vks == normalized)
    }

    /// Returns deduplicated Win32 VK codes referenced by all configured keyboard bindings.
    pub fn tracked_vks(&self) -> Vec<u16> {
        let mut vks: Vec<u16> = self
            .key_bindings
            .iter()
            .flat_map(|b| b.vks.iter().copied())
            .collect();
        vks.sort_unstable();
        vks.dedup();
        vks
    }
}

fn parse_pad_chord(raw: &str) -> Option<u16> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut mask = 0u16;
    for token in trimmed.split('+') {
        let bit = parse_pad_token(token.trim())?;
        mask |= bit;
    }
    (mask != 0).then_some(mask)
}

fn parse_pad_token(token: &str) -> Option<u16> {
    match token.to_ascii_lowercase().as_str() {
        "lb" | "l1" | "leftshoulder" | "left_shoulder" => Some(pad_bits::LB),
        "rb" | "r1" | "rightshoulder" | "right_shoulder" => Some(pad_bits::RB),
        "lt" | "l2" | "lefttrigger" | "left_trigger" => Some(pad_bits::LT),
        "rt" | "r2" | "righttrigger" | "right_trigger" => Some(pad_bits::RT),
        "view" | "back" | "select" => Some(pad_bits::VIEW),
        "start" | "menu" => Some(pad_bits::START),
        "ls" | "l3" | "leftthumb" | "left_thumb" => Some(pad_bits::LS),
        "rs" | "r3" | "rightthumb" | "right_thumb" => Some(pad_bits::RS),
        "a" => Some(pad_bits::A),
        "b" => Some(pad_bits::B),
        "x" => Some(pad_bits::X),
        "y" => Some(pad_bits::Y),
        "dpadup" | "dpad_up" | "up" => Some(pad_bits::DPAD_UP),
        "dpaddown" | "dpad_down" | "down" => Some(pad_bits::DPAD_DOWN),
        "dpadleft" | "dpad_left" | "left" => Some(pad_bits::DPAD_LEFT),
        "dpadright" | "dpad_right" | "right" => Some(pad_bits::DPAD_RIGHT),
        _ => None,
    }
}

fn parse_key_chord(raw: &str) -> Option<Vec<u16>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut vks = Vec::new();
    for token in trimmed.split('+') {
        vks.push(parse_key_token(token.trim())?);
    }
    (!vks.is_empty()).then_some(vks)
}

fn parse_key_token(token: &str) -> Option<u16> {
    let lower = token.to_ascii_lowercase();
    match lower.as_str() {
        "ctrl" | "control" | "lctrl" | "rctrl" => Some(VK_CONTROL),
        "shift" | "lshift" | "rshift" => Some(VK_SHIFT),
        "alt" | "menu" | "lalt" | "ralt" => Some(VK_MENU),
        "medianext" | "media_next" | "medianexttrack" | "vk_media_next_track" => {
            Some(VK_MEDIA_NEXT_TRACK)
        }
        "mediaprev" | "media_prev" | "mediaprevioustrack" | "vk_media_prev_track" => {
            Some(VK_MEDIA_PREV_TRACK)
        }
        "mediaplaypause" | "media_play_pause" | "playpause" | "vk_media_play_pause" => {
            Some(VK_MEDIA_PLAY_PAUSE)
        }
        "mediastop" | "media_stop" | "vk_media_stop" => Some(VK_MEDIA_STOP),
        "[" | "oem_4" | "lbracket" => Some(VK_OEM_4),
        "]" | "oem_6" | "rbracket" => Some(VK_OEM_6),
        "\\" | "oem_5" | "backslash" => Some(VK_OEM_5),
        ";" | "oem_1" | "semicolon" => Some(VK_OEM_1),
        "=" | "plus" | "equals" | "oem_plus" => Some(VK_OEM_PLUS),
        "," | "comma" | "oem_comma" => Some(VK_OEM_COMMA),
        "-" | "minus" | "oem_minus" => Some(VK_OEM_MINUS),
        "." | "period" | "oem_period" => Some(VK_OEM_PERIOD),
        "/" | "slash" | "oem_2" => Some(VK_OEM_2),
        "`" | "grave" | "tilde" | "oem_3" => Some(VK_OEM_3),
        "'" | "quote" | "oem_7" => Some(VK_OEM_7),
        "tab" => Some(VK_TAB),
        "space" | "spacebar" => Some(VK_SPACE),
        "enter" | "return" => Some(VK_RETURN),
        "esc" | "escape" => Some(VK_ESCAPE),
        "backspace" | "back" => Some(VK_BACK),
        "insert" | "ins" => Some(VK_INSERT),
        "delete" | "del" => Some(VK_DELETE),
        "home" => Some(VK_HOME),
        "end" => Some(VK_END),
        "pageup" | "pgup" => Some(VK_PRIOR),
        "pagedown" | "pgdn" => Some(VK_NEXT),
        "left" => Some(VK_LEFT),
        "up" => Some(VK_UP),
        "right" => Some(VK_RIGHT),
        "down" => Some(VK_DOWN),
        _ => parse_alnum_or_fn_vk(&lower),
    }
}

fn parse_alnum_or_fn_vk(lower: &str) -> Option<u16> {
    if lower.len() == 1 {
        let byte = lower.as_bytes()[0];
        return match byte {
            b'a'..=b'z' => Some(u16::from(byte.to_ascii_uppercase())),
            b'0'..=b'9' => Some(u16::from(byte)),
            _ => None,
        };
    }

    if let Some(rest) = lower.strip_prefix('f') {
        if let Ok(n) = rest.parse::<u16>() {
            if (1..=24).contains(&n) {
                return Some(VK_F1 + n - 1);
            }
        }
    }

    if let Some(rest) = lower
        .strip_prefix("numpad")
        .or_else(|| lower.strip_prefix("num"))
    {
        if let Ok(n) = rest.parse::<u16>() {
            if n <= 9 {
                return Some(VK_NUMPAD0 + n);
            }
        }
    }

    None
}

fn is_media_vk(vk: u16) -> bool {
    (VK_MEDIA_NEXT_TRACK..=VK_MEDIA_PLAY_PAUSE).contains(&vk)
}

/// Returns `true` for keyboard modifier virtual keys (`Ctrl`, `Shift`, `Alt`).
pub fn is_modifier_vk(vk: u16) -> bool {
    matches!(vk, VK_SHIFT | VK_CONTROL | VK_MENU)
}

const PAD_FORMAT_ORDER: &[(u16, &str)] = &[
    (pad_bits::DPAD_LEFT, "DpadLeft"),
    (pad_bits::DPAD_RIGHT, "DpadRight"),
    (pad_bits::DPAD_UP, "DpadUp"),
    (pad_bits::DPAD_DOWN, "DpadDown"),
    (pad_bits::LB, "LB"),
    (pad_bits::RB, "RB"),
    (pad_bits::LT, "LT"),
    (pad_bits::RT, "RT"),
    (pad_bits::A, "A"),
    (pad_bits::B, "B"),
    (pad_bits::X, "X"),
    (pad_bits::Y, "Y"),
    (pad_bits::LS, "LS"),
    (pad_bits::RS, "RS"),
    (pad_bits::VIEW, "View"),
    (pad_bits::START, "Start"),
];

/// Formats a live XInput `pad_bits` mask into the canonical `+`-separated chord token string.
pub fn format_pad_mask(mask: u16) -> String {
    let mut parts = Vec::new();
    for &(bit, name) in PAD_FORMAT_ORDER {
        if (mask & bit) != 0 {
            parts.push(name);
        }
    }
    parts.join("+")
}

/// All Win32 virtual keys supported for live press-to-bind capture (excluding `Esc`, which cancels).
pub const BINDABLE_VKS: &[u16] = &[
    // Modifiers
    VK_CONTROL,
    VK_SHIFT,
    VK_MENU,
    // Media keys
    VK_MEDIA_NEXT_TRACK,
    VK_MEDIA_PREV_TRACK,
    VK_MEDIA_PLAY_PAUSE,
    VK_MEDIA_STOP,
    // Digits 0..9
    0x30,
    0x31,
    0x32,
    0x33,
    0x34,
    0x35,
    0x36,
    0x37,
    0x38,
    0x39,
    // Letters A..Z
    0x41,
    0x42,
    0x43,
    0x44,
    0x45,
    0x46,
    0x47,
    0x48,
    0x49,
    0x4A,
    0x4B,
    0x4C,
    0x4D,
    0x4E,
    0x4F,
    0x50,
    0x51,
    0x52,
    0x53,
    0x54,
    0x55,
    0x56,
    0x57,
    0x58,
    0x59,
    0x5A,
    // Numpad 0..9
    0x60,
    0x61,
    0x62,
    0x63,
    0x64,
    0x65,
    0x66,
    0x67,
    0x68,
    0x69,
    // Function keys F1..F24
    0x70,
    0x71,
    0x72,
    0x73,
    0x74,
    0x75,
    0x76,
    0x77,
    0x78,
    0x79,
    0x7A,
    0x7B,
    0x7C,
    0x7D,
    0x7E,
    0x7F,
    0x80,
    0x81,
    0x82,
    0x83,
    0x84,
    0x85,
    0x86,
    0x87,
    // Navigation & editing keys
    VK_TAB,
    VK_SPACE,
    VK_RETURN,
    VK_BACK,
    VK_INSERT,
    VK_DELETE,
    VK_HOME,
    VK_END,
    VK_PRIOR,
    VK_NEXT,
    VK_LEFT,
    VK_UP,
    VK_RIGHT,
    VK_DOWN,
    // Punctuation / OEM keys
    VK_OEM_4,
    VK_OEM_6,
    VK_OEM_5,
    VK_OEM_1,
    VK_OEM_PLUS,
    VK_OEM_COMMA,
    VK_OEM_MINUS,
    VK_OEM_PERIOD,
    VK_OEM_2,
    VK_OEM_3,
    VK_OEM_7,
];

/// Converts a supported Win32 VK code into its canonical configuration token name.
pub fn vk_to_token(vk: u16) -> Option<String> {
    let static_name = match vk {
        VK_CONTROL => Some("Ctrl"),
        VK_SHIFT => Some("Shift"),
        VK_MENU => Some("Alt"),
        VK_MEDIA_NEXT_TRACK => Some("MediaNext"),
        VK_MEDIA_PREV_TRACK => Some("MediaPrev"),
        VK_MEDIA_PLAY_PAUSE => Some("MediaPlayPause"),
        VK_MEDIA_STOP => Some("MediaStop"),
        VK_OEM_4 => Some("["),
        VK_OEM_6 => Some("]"),
        VK_OEM_5 => Some("\\"),
        VK_OEM_1 => Some(";"),
        VK_OEM_PLUS => Some("="),
        VK_OEM_COMMA => Some(","),
        VK_OEM_MINUS => Some("-"),
        VK_OEM_PERIOD => Some("."),
        VK_OEM_2 => Some("/"),
        VK_OEM_3 => Some("`"),
        VK_OEM_7 => Some("'"),
        VK_TAB => Some("Tab"),
        VK_SPACE => Some("Space"),
        VK_RETURN => Some("Enter"),
        VK_ESCAPE => Some("Esc"),
        VK_BACK => Some("Backspace"),
        VK_INSERT => Some("Insert"),
        VK_DELETE => Some("Delete"),
        VK_HOME => Some("Home"),
        VK_END => Some("End"),
        VK_PRIOR => Some("PageUp"),
        VK_NEXT => Some("PageDown"),
        VK_LEFT => Some("Left"),
        VK_UP => Some("Up"),
        VK_RIGHT => Some("Right"),
        VK_DOWN => Some("Down"),
        _ => None,
    };
    if let Some(name) = static_name {
        return Some(name.to_owned());
    }
    if (0x30..=0x39).contains(&vk) || (0x41..=0x5A).contains(&vk) {
        return Some((vk as u8 as char).to_string());
    }
    if (VK_NUMPAD0..=VK_NUMPAD0 + 9).contains(&vk) {
        return Some(format!("Numpad{}", vk - VK_NUMPAD0));
    }
    if (VK_F1..=VK_F1 + 23).contains(&vk) {
        return Some(format!("F{}", vk - VK_F1 + 1));
    }
    None
}

/// Formats a set of pressed Win32 VK codes into a canonical `+`-separated chord (modifiers first).
pub fn format_key_chord(vks: &[u16]) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for &modifier in &[VK_CONTROL, VK_SHIFT, VK_MENU] {
        if vks.contains(&modifier) {
            if let Some(tok) = vk_to_token(modifier) {
                parts.push(tok);
            }
        }
    }
    let mut mains: Vec<u16> = vks
        .iter()
        .copied()
        .filter(|&vk| !is_modifier_vk(vk) && vk != VK_ESCAPE)
        .collect();
    mains.sort_unstable();
    mains.dedup();
    for vk in mains {
        if let Some(tok) = vk_to_token(vk) {
            parts.push(tok);
        }
    }
    (!parts.is_empty()).then(|| parts.join("+"))
}
