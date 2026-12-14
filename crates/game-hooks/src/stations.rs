//! Read-only runtime radio station table & submix registry diagnostic probe.

use crate::sigscan::{
    query_protect, read_bytes_eq, read_copy, readable_spans, resolve_rip_rel32, scan_bytes,
    MappedGameModule, PeSection, Signature,
};

const RADIO_STATIONS_FMT: &[u8] = b"RADIO_STATIONS_%02u\0";
const RADIO_M_FMT: &[u8] = b"Radio_M_%d\0";

const MAX_STATIONS_CLAMP: i32 = 128;
const MGR_ARRAY_OFFSET: usize = 0x40;
const MGR_NUM_STATIONS_OFFSET: usize = 0x840;
const MGR_NUM_VISIBLE_OFFSET: usize = 0x964;
const MGR_HEADER_SCAN_BYTES: usize = 0x1000;

const STATION_SETTINGS_OFFSET: usize = 0x360;
const SETTINGS_FLAGS_OFFSET: usize = 0x01;
const SETTINGS_HASH_OFFSET: usize = 0x08;
const SETTINGS_WHEEL_ORDER_OFFSET: usize = 0x0C;

const SUBMIX_SLOT_COUNT: usize = 8;
const SUBMIX_DJ_SC_OFFSET: usize = 0xBEC8;
const SUBMIX_DSP_OFFSET: usize = 0xBED8;
const SUBMIX_RADIO_M_OFFSET: usize = 0xBEE8;
const SUBMIX_RADIO_S_OFFSET: usize = 0xBEF8;
const SUBMIX_TABLE_SPAN: usize = 0x40;

/// Verified clean-room signature locating `"RADIO_STATIONS_%02u"` initialization (`0x01DFF121` in v1.0.2.1).
pub const SIG_RADIO_INIT_CLASS: Signature = Signature {
    bytes: &[
        0xC5, 0xFC, 0x28, 0x05, 0x00, 0x00, 0x00, 0x00, 0x48, 0x8D, 0x5C, 0x24, 0x20, 0x48, 0x8D,
        0x15, 0x00, 0x00, 0x00, 0x00, 0x41, 0xB8, 0x01, 0x00, 0x00, 0x00, 0x48, 0x89, 0xD9, 0xC5,
        0xFC, 0x11, 0x86, 0xDC, 0x08, 0x00, 0x00,
    ],
    mask: b"xxxx????xxxxxxxx????xxxxxxxxxxxxxxxxx",
    known_rva_v1021: 0x01DF_F121,
};

/// Verified clean-room signature locating `g_RadioStationManager` load (`0x02426B13` in v1.0.2.1).
pub const SIG_RADIO_MGR_INIT: Signature = Signature {
    bytes: &[
        0xE8, 0x00, 0x00, 0x00, 0x00, 0xE8, 0x00, 0x00, 0x00, 0x00, 0x48, 0x83, 0xC4, 0x20, 0x48,
        0x8B, 0x0D, 0x00, 0x00, 0x00, 0x00, 0x48, 0x83, 0xEC, 0x20, 0xE8, 0x00, 0x00, 0x00, 0x00,
        0xE8, 0x00, 0x00, 0x00, 0x00,
    ],
    mask: b"x????x????xxxxxxx????xxxxx????x????",
    known_rva_v1021: 0x0242_6B13,
};

/// Verified clean-room signature locating `g_SubmixRegistry`, `g_MixerDevice`, and `"Radio_M_%d"` (`0x025A8150` in v1.0.2.1).
pub const SIG_RADIO_SUBMIX_INIT: Signature = Signature {
    bytes: &[
        0x48, 0x8D, 0x7C, 0x24, 0x38, 0x4C, 0x8D, 0x3D, 0x00, 0x00, 0x00, 0x00, 0x45, 0x31, 0xE4,
        0x4C, 0x8B, 0x2D, 0x00, 0x00, 0x00, 0x00, 0x48, 0x89, 0xF9, 0x48, 0x8D, 0x15, 0x00, 0x00,
        0x00, 0x00, 0x45, 0x89, 0xE0,
    ],
    mask: b"xxxxxxxx????xxxxxx????xxxxxx????xxx",
    known_rva_v1021: 0x025A_8150,
};

/// Resolved ASLR RVAs and base pointer for the game radio subsystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedGlobals {
    pub game_base: usize,
    pub image_size: usize,
    pub radio_init_class_rva: u32,
    pub radio_mgr_init_rva: u32,
    pub radio_submix_init_rva: u32,
    pub radio_stations_fmt_rva: u32,
    pub radio_mgr_ptr_rva: u32,
    pub submix_reg_rva: u32,
    pub mixer_device_ptr_rva: u32,
    pub radio_m_fmt_rva: u32,
}

/// Probe / hook status returned by [`StationTableHook::probe_module`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookStatus {
    Active(ResolvedGlobals),
    Passthrough(String),
}

/// Read-only snapshot of a single native radio station entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StationInfo {
    pub idx: usize,
    pub station_ptr: usize,
    pub settings_ptr: usize,
    pub name_hash: u32,
    pub flags: u32,
    pub wheel_order: u32,
    pub hidden: bool,
    pub ondemand: bool,
    pub protect: u32,
    pub hex64: String,
}

/// Read-only snapshot of `g_RadioStationManager` station list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StationSnapshot {
    pub mgr_ptr: usize,
    pub num_stations: i32,
    pub num_visible: i32,
    pub stations: Vec<StationInfo>,
}

/// Submix indices for one radio slot (`0..8`) inside `g_SubmixRegistry`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubmixSlot {
    pub slot: usize,
    pub radio_dj_sc: i16,
    pub radio_dsp: i16,
    pub radio_m: i16,
    pub radio_s: i16,
}

/// Read-only snapshot of the 8-slot radio submix registry and mixer pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmixSnapshot {
    pub registry_addr: usize,
    pub mixer_ptr: usize,
    pub slots: [SubmixSlot; SUBMIX_SLOT_COUNT],
}

/// Read-only probe and slot tracking controller for the native radio station table.
#[derive(Debug, Clone, Default)]
pub struct StationTableHook {
    globals: Option<ResolvedGlobals>,
    custom_hashes: Vec<u32>,
    active_slot: Option<usize>,
}

struct MatchedSignature<'a> {
    rva: u32,
    bytes: &'a [u8],
}

fn find_unique_in_spans<'a>(
    spans: &[(usize, usize)],
    game_base: usize,
    sig: &Signature,
    label: &str,
) -> Result<MatchedSignature<'a>, String> {
    let mut found: Option<MatchedSignature<'a>> = None;

    for &(span_start, span_len) in spans {
        // SAFETY: `spans` come from `readable_spans`, guaranteed committed and readable.
        let slice = unsafe { core::slice::from_raw_parts(span_start as *const u8, span_len) };
        let Some(first_off) = scan_bytes(slice, sig) else {
            continue;
        };
        if scan_bytes(&slice[first_off + 1..], sig).is_some() {
            return Err(format!("{label} matched multiple times in .text"));
        }
        if found.is_some() {
            return Err(format!("{label} matched multiple times across .text spans"));
        }
        let match_addr = span_start + first_off;
        let rva = u32::try_from(match_addr - game_base)
            .map_err(|_| format!("{label} match RVA overflow"))?;
        found = Some(MatchedSignature {
            rva,
            bytes: &slice[first_off..],
        });
    }

    found.ok_or_else(|| format!("{label} not found in .text"))
}

fn resolve_checked_rva(
    matched: &MatchedSignature<'_>,
    disp_offset: usize,
    next_insn: usize,
    image_size: usize,
    required_bytes: usize,
    label: &str,
) -> Result<u32, String> {
    let resolved = resolve_rip_rel32(matched.bytes, matched.rva as u64, disp_offset, next_insn)
        .ok_or_else(|| format!("{label} RIP-rel32 resolution failed"))?;
    let rva_usize =
        usize::try_from(resolved).map_err(|_| format!("{label} RVA out of usize range"))?;
    let end = rva_usize
        .checked_add(required_bytes)
        .ok_or_else(|| format!("{label} RVA size overflow"))?;
    if end > image_size {
        return Err(format!(
            "{label} resolved RVA 0x{rva_usize:x} exceeds image_size 0x{image_size:x}"
        ));
    }
    u32::try_from(rva_usize).map_err(|_| format!("{label} RVA out of u32 range"))
}

fn verify_rdata_string(
    base: usize,
    rdata: &PeSection,
    rva: u32,
    expected: &[u8],
    label: &str,
) -> Result<(), String> {
    if !rdata.contains_rva(rva, expected.len()) {
        return Err(format!("{label} RVA 0x{rva:x} lies outside .rdata"));
    }
    let Some(addr) = base.checked_add(rva as usize) else {
        return Err(format!("{label} address overflow"));
    };
    if !read_bytes_eq(addr, expected) {
        return Err(format!("{label} string verification mismatch at 0x{rva:x}"));
    }
    Ok(())
}

fn format_hex64(settings_ptr: usize) -> String {
    let mut buf = [0u8; 64];
    let len = if let Some(full) = read_copy::<[u8; 64]>(settings_ptr) {
        buf = full;
        64
    } else if let Some(head16) = read_copy::<[u8; 16]>(settings_ptr) {
        buf[..16].copy_from_slice(&head16);
        16
    } else {
        0
    };
    let mut hex = String::with_capacity(len * 2);
    for &b in &buf[..len] {
        use core::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

impl StationTableHook {
    /// Constructs a read-only `StationTableHook` wrapper with optional resolved globals.
    pub fn new(globals: Option<ResolvedGlobals>) -> Self {
        Self {
            globals,
            custom_hashes: Vec::new(),
            active_slot: None,
        }
    }

    /// Returns the resolved globals if this instance was initialized with `Some(globals)`.
    pub fn globals(&self) -> Option<&ResolvedGlobals> {
        self.globals.as_ref()
    }

    /// Validates PE sections, scans `.text` uniquely for all 3 radio signatures, verifies `.rdata`
    /// strings, and returns [`HookStatus::Active`] or safe [`HookStatus::Passthrough`].
    pub fn probe_module(module: &MappedGameModule) -> HookStatus {
        if module.base == 0 || module.image_size < 0x1000 {
            return HookStatus::Passthrough("invalid module base or image size".to_owned());
        }
        let Some(text) = module.section(".text") else {
            return HookStatus::Passthrough("missing .text section".to_owned());
        };
        let Some(rdata) = module.section(".rdata") else {
            return HookStatus::Passthrough("missing .rdata section".to_owned());
        };

        let Some(text_end_rva) =
            (text.virtual_address as usize).checked_add(text.virtual_size as usize)
        else {
            return HookStatus::Passthrough(".text section size overflow".to_owned());
        };
        if text.virtual_size == 0 || text_end_rva > module.image_size {
            return HookStatus::Passthrough(".text section exceeds module image_size".to_owned());
        }
        let Some(text_start) = module.base.checked_add(text.virtual_address as usize) else {
            return HookStatus::Passthrough(".text base address overflow".to_owned());
        };

        let spans = readable_spans(text_start, text.virtual_size as usize);
        if spans.is_empty() {
            return HookStatus::Passthrough(
                ".text section has no readable committed memory".to_owned(),
            );
        }

        let probe_inner = || -> Result<ResolvedGlobals, String> {
            let m1 = find_unique_in_spans(
                &spans,
                module.base,
                &SIG_RADIO_INIT_CLASS,
                "SIG_RADIO_INIT_CLASS",
            )?;
            let m2 = find_unique_in_spans(
                &spans,
                module.base,
                &SIG_RADIO_MGR_INIT,
                "SIG_RADIO_MGR_INIT",
            )?;
            let m3 = find_unique_in_spans(
                &spans,
                module.base,
                &SIG_RADIO_SUBMIX_INIT,
                "SIG_RADIO_SUBMIX_INIT",
            )?;

            let radio_stations_fmt_rva = resolve_checked_rva(
                &m1,
                16,
                20,
                module.image_size,
                RADIO_STATIONS_FMT.len(),
                "RADIO_STATIONS_%02u",
            )?;
            verify_rdata_string(
                module.base,
                rdata,
                radio_stations_fmt_rva,
                RADIO_STATIONS_FMT,
                "RADIO_STATIONS_%02u",
            )?;

            let radio_mgr_ptr_rva =
                resolve_checked_rva(&m2, 17, 21, module.image_size, 8, "g_RadioStationManager")?;

            let submix_reg_rva = resolve_checked_rva(
                &m3,
                8,
                12,
                module.image_size,
                SUBMIX_DJ_SC_OFFSET + SUBMIX_TABLE_SPAN,
                "g_SubmixRegistry",
            )?;
            let mixer_device_ptr_rva =
                resolve_checked_rva(&m3, 18, 22, module.image_size, 8, "g_MixerDevice")?;
            let radio_m_fmt_rva = resolve_checked_rva(
                &m3,
                28,
                32,
                module.image_size,
                RADIO_M_FMT.len(),
                "Radio_M_%d",
            )?;
            verify_rdata_string(
                module.base,
                rdata,
                radio_m_fmt_rva,
                RADIO_M_FMT,
                "Radio_M_%d",
            )?;

            Ok(ResolvedGlobals {
                game_base: module.base,
                image_size: module.image_size,
                radio_init_class_rva: m1.rva,
                radio_mgr_init_rva: m2.rva,
                radio_submix_init_rva: m3.rva,
                radio_stations_fmt_rva,
                radio_mgr_ptr_rva,
                submix_reg_rva,
                mixer_device_ptr_rva,
                radio_m_fmt_rva,
            })
        };

        match probe_inner() {
            Ok(resolved) => HookStatus::Active(resolved),
            Err(reason) => HookStatus::Passthrough(reason),
        }
    }

    /// Reads a safe, strictly read-only snapshot of all radio station entries from `g_RadioStationManager`.
    pub fn snapshot_stations(globals: &ResolvedGlobals) -> Option<StationSnapshot> {
        let mgr_ptr_addr = globals
            .game_base
            .checked_add(globals.radio_mgr_ptr_rva as usize)?;
        let mgr_ptr = read_copy::<usize>(mgr_ptr_addr)?;
        if mgr_ptr == 0 {
            return None;
        }

        let raw_num_stations = read_copy::<i32>(mgr_ptr.checked_add(MGR_NUM_STATIONS_OFFSET)?)?;
        let raw_num_visible = read_copy::<i32>(mgr_ptr.checked_add(MGR_NUM_VISIBLE_OFFSET)?)?;
        let num_stations = raw_num_stations.clamp(0, MAX_STATIONS_CLAMP);
        let num_visible = raw_num_visible.clamp(0, MAX_STATIONS_CLAMP);

        let mut stations = Vec::with_capacity(num_stations as usize);
        for idx in 0..(num_stations as usize) {
            let Some(slot_addr) = mgr_ptr.checked_add(MGR_ARRAY_OFFSET + idx * 8) else {
                break;
            };
            let Some(station_ptr) = read_copy::<usize>(slot_addr) else {
                continue;
            };
            if station_ptr == 0 {
                continue;
            }
            let Some(settings_ptr_addr) = station_ptr.checked_add(STATION_SETTINGS_OFFSET) else {
                continue;
            };
            let Some(settings_ptr) = read_copy::<usize>(settings_ptr_addr) else {
                continue;
            };
            if settings_ptr == 0 {
                continue;
            }

            let Some(flags) = settings_ptr
                .checked_add(SETTINGS_FLAGS_OFFSET)
                .and_then(read_copy::<u32>)
            else {
                continue;
            };
            let Some(name_hash) = settings_ptr
                .checked_add(SETTINGS_HASH_OFFSET)
                .and_then(read_copy::<u32>)
            else {
                continue;
            };
            let Some(wheel_order) = settings_ptr
                .checked_add(SETTINGS_WHEEL_ORDER_OFFSET)
                .and_then(read_copy::<u32>)
            else {
                continue;
            };

            let protect = query_protect(settings_ptr).unwrap_or(0);
            let hex64 = format_hex64(settings_ptr);

            stations.push(StationInfo {
                idx,
                station_ptr,
                settings_ptr,
                name_hash,
                flags,
                wheel_order,
                hidden: (flags & 0x0C) == 4,
                ondemand: (flags & 0x30) == 0x10,
                protect,
                hex64,
            });
        }

        Some(StationSnapshot {
            mgr_ptr,
            num_stations,
            num_visible,
            stations,
        })
    }

    /// Reads the 8-slot submix indices (`RadioDjSc`, `RadioDSP`, `Radio_M`, `Radio_S`) and `g_MixerDevice`.
    pub fn snapshot_submix_indices(globals: &ResolvedGlobals) -> Option<SubmixSnapshot> {
        let registry_addr = globals
            .game_base
            .checked_add(globals.submix_reg_rva as usize)?;
        let mixer_ptr_addr = globals
            .game_base
            .checked_add(globals.mixer_device_ptr_rva as usize)?;
        let mixer_ptr = read_copy::<usize>(mixer_ptr_addr).unwrap_or(0);

        let mut slots = [SubmixSlot {
            slot: 0,
            radio_dj_sc: 0,
            radio_dsp: 0,
            radio_m: 0,
            radio_s: 0,
        }; SUBMIX_SLOT_COUNT];

        for (slot, entry) in slots.iter_mut().enumerate() {
            let delta = slot * 2;
            *entry = SubmixSlot {
                slot,
                radio_dj_sc: read_copy::<i16>(
                    registry_addr.checked_add(SUBMIX_DJ_SC_OFFSET + delta)?,
                )?,
                radio_dsp: read_copy::<i16>(registry_addr.checked_add(SUBMIX_DSP_OFFSET + delta)?)?,
                radio_m: read_copy::<i16>(
                    registry_addr.checked_add(SUBMIX_RADIO_M_OFFSET + delta)?,
                )?,
                radio_s: read_copy::<i16>(
                    registry_addr.checked_add(SUBMIX_RADIO_S_OFFSET + delta)?,
                )?,
            };
        }

        Some(SubmixSnapshot {
            registry_addr,
            mixer_ptr,
            slots,
        })
    }

    /// Snapshots readable 4-byte aligned `u32` values across the first 4 KB of `mgr` for change tracking.
    pub fn snapshot_mgr_header_u32s(mgr: usize) -> Vec<(usize, u32)> {
        if mgr == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (span_start, span_len) in readable_spans(mgr, MGR_HEADER_SCAN_BYTES) {
            let base_off = span_start - mgr;
            let first_aligned = (base_off + 3) & !3;
            let delta = first_aligned - base_off;
            if delta >= span_len {
                continue;
            }
            // SAFETY: `readable_spans` verified `[span_start, span_start + span_len)` is committed readable memory.
            let slice = unsafe { core::slice::from_raw_parts(span_start as *const u8, span_len) };
            let mut idx = delta;
            while idx + 4 <= slice.len() {
                let val = u32::from_le_bytes([
                    slice[idx],
                    slice[idx + 1],
                    slice[idx + 2],
                    slice[idx + 3],
                ]);
                out.push((base_off + idx, val));
                idx += 4;
            }
        }
        out
    }

    /// Returns the active custom bank slot index (`None` in read-only Milestone 3a mode).
    pub fn active_custom_slot(&self) -> Option<usize> {
        self.active_slot
    }

    /// Maps a native station hash to a custom slot index (`None` when no custom slots are bound).
    pub fn is_custom_station_hash(&self, hash: u32) -> Option<usize> {
        self.custom_hashes.iter().position(|&h| h == hash)
    }
}
