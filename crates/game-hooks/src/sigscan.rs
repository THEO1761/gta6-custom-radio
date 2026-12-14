//! ASLR-safe x86-64 byte-pattern scanner, PE64 section parser, and Win32 `VirtualQuery` module locator.

use core::ffi::c_void;
use core::mem::{size_of, zeroed};

use windows_sys::Win32::System::Memory::{
    VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_COMMIT, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
    PAGE_WRITECOPY,
};

const USER_SPACE_LIMIT: usize = 0x0000_7FFF_FFFF_FFFF;
const PE_MACHINE_AMD64: u16 = 0x8664;
const PE32_PLUS_MAGIC: u16 = 0x020B;
const MAX_PE_SECTIONS: usize = 96;
const EXPECTED_GAME_IMAGE_SIZE: usize = 0x0B06_D000;
const MIN_FALLBACK_GAME_IMAGE_SIZE: usize = 0x0200_0000;
const RADIO_STATIONS_FMT_HINT_RVA: usize = 0x0677_972C;
const RADIO_STATIONS_MARKER: &[u8] = b"RADIO_STATIONS_%02u\0";

/// Byte pattern with wildcard mask (`b'x'` = exact match, `b'?'` = wildcard).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Signature {
    pub bytes: &'static [u8],
    pub mask: &'static [u8],
    pub known_rva_v1021: u32,
}

/// Parsed PE64 section descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeSection {
    pub name: String,
    pub virtual_address: u32,
    pub virtual_size: u32,
    pub raw_offset: u32,
    pub raw_size: u32,
    pub characteristics: u32,
}

impl PeSection {
    /// Returns `true` if `[rva, rva + len)` lies completely within this section's virtual span.
    pub fn contains_rva(&self, rva: u32, len: usize) -> bool {
        let start = self.virtual_address as usize;
        let Some(end) = start.checked_add(self.virtual_size as usize) else {
            return false;
        };
        let rva = rva as usize;
        let Some(req_end) = rva.checked_add(len) else {
            return false;
        };
        rva >= start && req_end <= end
    }
}

/// Live PE64 image discovered in process virtual memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedGameModule {
    pub base: usize,
    pub image_size: usize,
    pub sections: Vec<PeSection>,
}

impl MappedGameModule {
    /// Looks up the first PE section matching `name`.
    pub fn section(&self, name: &str) -> Option<&PeSection> {
        self.sections.iter().find(|sec| sec.name == name)
    }
}

#[derive(Debug, Clone, Copy)]
struct Pe64HeaderMeta {
    size_of_image: usize,
    size_of_headers: usize,
    sections_offset: usize,
    num_sections: usize,
}

fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    let bytes: [u8; 2] = buf.get(off..off.checked_add(2)?)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = buf.get(off..off.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn parse_pe64_header_meta(pe_bytes: &[u8]) -> Option<Pe64HeaderMeta> {
    if pe_bytes.len() < 64 || &pe_bytes[0..2] != b"MZ" {
        return None;
    }
    let e_lfanew = read_u32_le(pe_bytes, 0x3C)? as usize;
    if e_lfanew < 0x40 {
        return None;
    }
    let nt_sig = pe_bytes.get(e_lfanew..e_lfanew.checked_add(4)?)?;
    if nt_sig != b"PE\0\0" {
        return None;
    }

    let machine = read_u16_le(pe_bytes, e_lfanew + 4)?;
    if machine != PE_MACHINE_AMD64 {
        return None;
    }
    let num_sections = read_u16_le(pe_bytes, e_lfanew + 6)? as usize;
    if num_sections == 0 || num_sections > MAX_PE_SECTIONS {
        return None;
    }
    let opt_size = read_u16_le(pe_bytes, e_lfanew + 20)? as usize;
    if opt_size < 96 {
        return None;
    }

    let opt_off = e_lfanew.checked_add(24)?;
    if read_u16_le(pe_bytes, opt_off)? != PE32_PLUS_MAGIC {
        return None;
    }
    let size_of_image = read_u32_le(pe_bytes, opt_off + 56)? as usize;
    let size_of_headers = read_u32_le(pe_bytes, opt_off + 60)? as usize;
    let sections_offset = opt_off.checked_add(opt_size)?;
    Some(Pe64HeaderMeta {
        size_of_image,
        size_of_headers,
        sections_offset,
        num_sections,
    })
}

/// Parses PE64 section headers from a PE header or full-image byte slice.
pub fn parse_pe64_sections(pe_header_bytes: &[u8]) -> Option<Vec<PeSection>> {
    let meta = parse_pe64_header_meta(pe_header_bytes)?;
    let table_len = meta.num_sections.checked_mul(40)?;
    let table_end = meta.sections_offset.checked_add(table_len)?;
    if table_end > pe_header_bytes.len() {
        return None;
    }

    let mut sections = Vec::with_capacity(meta.num_sections);
    for idx in 0..meta.num_sections {
        let off = meta.sections_offset + idx * 40;
        let raw_name = &pe_header_bytes[off..off + 8];
        let end = raw_name.iter().position(|&b| b == 0).unwrap_or(8);
        let name = String::from_utf8_lossy(&raw_name[..end]).into_owned();
        sections.push(PeSection {
            name,
            virtual_size: read_u32_le(pe_header_bytes, off + 8)?,
            virtual_address: read_u32_le(pe_header_bytes, off + 12)?,
            raw_size: read_u32_le(pe_header_bytes, off + 16)?,
            raw_offset: read_u32_le(pe_header_bytes, off + 20)?,
            characteristics: read_u32_le(pe_header_bytes, off + 36)?,
        });
    }
    Some(sections)
}

fn find_match_from(haystack: &[u8], start: usize, sig: &Signature) -> Option<usize> {
    let pat_len = sig.bytes.len();
    if pat_len == 0
        || pat_len != sig.mask.len()
        || haystack.len() < pat_len
        || start > haystack.len() - pat_len
    {
        return None;
    }

    let last_start = haystack.len() - pat_len;
    let Some(anchor_idx) = sig.mask.iter().position(|&m| m == b'x') else {
        return Some(start);
    };
    let anchor_byte = sig.bytes[anchor_idx];

    let mut pos = start;
    while pos <= last_start {
        if haystack[pos + anchor_idx] == anchor_byte {
            let candidate = &haystack[pos..pos + pat_len];
            let matched = sig
                .bytes
                .iter()
                .zip(sig.mask.iter())
                .zip(candidate.iter())
                .all(|((&expected, &mask), &actual)| mask != b'x' || actual == expected);
            if matched {
                return Some(pos);
            }
        }
        pos += 1;
    }
    None
}

/// Scans `haystack` for the first occurrence of `sig`, returning its byte offset.
pub fn scan_bytes(haystack: &[u8], sig: &Signature) -> Option<usize> {
    find_match_from(haystack, 0, sig)
}

/// Counts total (possibly overlapping) matches of `sig` inside `haystack`.
pub fn count_matches(haystack: &[u8], sig: &Signature) -> usize {
    let mut count = 0usize;
    let mut start = 0usize;
    while let Some(pos) = find_match_from(haystack, start, sig) {
        count += 1;
        start = pos + 1;
    }
    count
}

/// Resolves an x86-64 RIP-relative `disp32` operand to a target RVA (or address).
pub fn resolve_rip_rel32(
    insn_bytes: &[u8],
    base_rva: u64,
    disp_offset: usize,
    next_insn_offset: usize,
) -> Option<u64> {
    let disp_end = disp_offset.checked_add(4)?;
    let disp_slice: [u8; 4] = insn_bytes.get(disp_offset..disp_end)?.try_into().ok()?;
    let disp = i32::from_le_bytes(disp_slice) as i64;
    let next_rip = base_rva.checked_add(u64::try_from(next_insn_offset).ok()?)?;
    next_rip.checked_add_signed(disp)
}

fn is_readable_protect(protect: u32) -> bool {
    if protect == 0 || (protect & (PAGE_GUARD | PAGE_NOACCESS)) != 0 {
        return false;
    }
    matches!(
        protect & 0xFF,
        PAGE_READONLY
            | PAGE_READWRITE
            | PAGE_WRITECOPY
            | PAGE_EXECUTE_READ
            | PAGE_EXECUTE_READWRITE
            | PAGE_EXECUTE_WRITECOPY
    )
}

fn is_writable_protect(protect: u32) -> bool {
    if protect == 0 || (protect & (PAGE_GUARD | PAGE_NOACCESS)) != 0 {
        return false;
    }
    matches!(
        protect & 0xFF,
        PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY
    )
}

fn is_executable_readable_protect(protect: u32) -> bool {
    if protect == 0 || (protect & (PAGE_GUARD | PAGE_NOACCESS)) != 0 {
        return false;
    }
    matches!(
        protect & 0xFF,
        PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY
    )
}

fn is_executable_readable_page(addr: usize) -> bool {
    virtual_query(addr)
        .is_some_and(|mbi| mbi.State == MEM_COMMIT && is_executable_readable_protect(mbi.Protect))
}

fn virtual_query(addr: usize) -> Option<MEMORY_BASIC_INFORMATION> {
    if addr > USER_SPACE_LIMIT {
        return None;
    }
    // SAFETY: `MEMORY_BASIC_INFORMATION` is a plain Win32 C struct and `VirtualQuery` writes it on success.
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { zeroed() };
    let queried = unsafe {
        VirtualQuery(
            addr as *const c_void,
            &mut mbi,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if queried < size_of::<MEMORY_BASIC_INFORMATION>() || mbi.RegionSize == 0 {
        None
    } else {
        Some(mbi)
    }
}

/// Queries the Win32 `Protect` bitmask for the page containing `addr`.
pub fn query_protect(addr: usize) -> Option<u32> {
    if addr == 0 {
        return None;
    }
    virtual_query(addr).map(|mbi| mbi.Protect)
}

fn check_range_protect(addr: usize, len: usize, pred: fn(u32) -> bool) -> bool {
    if addr == 0 {
        return false;
    }
    if len == 0 {
        return virtual_query(addr).is_some_and(|mbi| mbi.State == MEM_COMMIT && pred(mbi.Protect));
    }
    let Some(end) = addr.checked_add(len) else {
        return false;
    };
    if end > USER_SPACE_LIMIT + 1 {
        return false;
    }

    let mut cur = addr;
    while cur < end {
        let Some(mbi) = virtual_query(cur) else {
            return false;
        };
        if mbi.State != MEM_COMMIT || !pred(mbi.Protect) {
            return false;
        }
        let region_base = mbi.BaseAddress as usize;
        let Some(region_end) = region_base.checked_add(mbi.RegionSize) else {
            return false;
        };
        if region_end <= cur {
            return false;
        }
        cur = region_end;
    }
    true
}

/// Returns `true` iff `[addr, addr + len)` is entirely committed, readable, non-guard user memory.
pub fn is_readable_range(addr: usize, len: usize) -> bool {
    check_range_protect(addr, len, is_readable_protect)
}

/// Returns `true` iff `[addr, addr + len)` is entirely committed, writable, non-guard user memory.
pub fn is_writable_range(addr: usize, len: usize) -> bool {
    check_range_protect(addr, len, is_writable_protect)
}

/// Collects contiguous committed readable `(start_addr, len)` spans inside `[start, start + len)`.
pub(crate) fn readable_spans(start: usize, len: usize) -> Vec<(usize, usize)> {
    let mut spans: Vec<(usize, usize)> = Vec::new();
    if start == 0 || len == 0 {
        return spans;
    }
    let Some(end) = start.checked_add(len).map(|e| e.min(USER_SPACE_LIMIT + 1)) else {
        return spans;
    };

    let mut cur = start;
    while cur < end {
        let Some(mbi) = virtual_query(cur) else {
            break;
        };
        let region_base = mbi.BaseAddress as usize;
        let Some(region_end) = region_base.checked_add(mbi.RegionSize) else {
            break;
        };
        if region_end <= cur {
            break;
        }
        let seg_end = region_end.min(end);
        if mbi.State == MEM_COMMIT && is_readable_protect(mbi.Protect) {
            let seg_len = seg_end - cur;
            if let Some((prev_start, prev_len)) = spans.last_mut() {
                if *prev_start + *prev_len == cur {
                    *prev_len += seg_len;
                } else {
                    spans.push((cur, seg_len));
                }
            } else {
                spans.push((cur, seg_len));
            }
        }
        cur = seg_end;
    }
    spans
}

pub(crate) fn read_copy<T: Copy>(addr: usize) -> Option<T> {
    if !is_readable_range(addr, size_of::<T>()) {
        return None;
    }
    // SAFETY: `is_readable_range` verified the full range is committed readable memory;
    // `read_unaligned` handles arbitrary offsets safely without alignment UB.
    Some(unsafe { core::ptr::read_unaligned(addr as *const T) })
}

pub(crate) fn write_copy<T: Copy>(addr: usize, value: T) -> bool {
    if !is_writable_range(addr, size_of::<T>()) {
        return false;
    }
    // SAFETY: `is_writable_range` verified the full range is committed writable memory;
    // `write_unaligned` handles arbitrary offsets safely without alignment UB.
    unsafe {
        core::ptr::write_unaligned(addr as *mut T, value);
    }
    true
}

pub(crate) struct MatchedSignature<'a> {
    pub rva: u32,
    pub bytes: &'a [u8],
}

pub(crate) fn module_from_memory(
    module_base: usize,
    module_size: usize,
) -> Result<MappedGameModule, String> {
    if module_base < 0x1_0000 || module_size < 0x1000 {
        return Err("invalid module base or image size".to_owned());
    }

    let header_probe_len = module_size.min(0x1_0000);
    let header_spans = readable_spans(module_base, header_probe_len);
    let Some(&(hdr_start, hdr_len)) = header_spans.first() else {
        return Err("module header is not readable memory".to_owned());
    };
    if hdr_start != module_base || hdr_len < 0x40 {
        return Err("module PE64 header is truncated or unreadable".to_owned());
    }

    // SAFETY: `readable_spans` verified `[module_base, module_base + hdr_len)` is committed readable.
    let header_slice = unsafe { core::slice::from_raw_parts(module_base as *const u8, hdr_len) };
    let sections = parse_pe64_sections(header_slice)
        .ok_or_else(|| "invalid PE64 header or section table".to_owned())?;

    Ok(MappedGameModule {
        base: module_base,
        image_size: module_size,
        sections,
    })
}

pub(crate) fn text_readable_spans(
    module: &MappedGameModule,
) -> Result<Vec<(usize, usize)>, String> {
    if module.base == 0 || module.image_size < 0x1000 {
        return Err("invalid module base or image size".to_owned());
    }
    let Some(text) = module.section(".text") else {
        return Err("missing .text section".to_owned());
    };
    let Some(text_end_rva) =
        (text.virtual_address as usize).checked_add(text.virtual_size as usize)
    else {
        return Err(".text section size overflow".to_owned());
    };
    if text.virtual_size == 0 || text_end_rva > module.image_size {
        return Err(".text section exceeds module image_size".to_owned());
    }
    let Some(text_start) = module.base.checked_add(text.virtual_address as usize) else {
        return Err(".text base address overflow".to_owned());
    };
    let spans = readable_spans(text_start, text.virtual_size as usize);
    if spans.is_empty() {
        return Err(".text section has no readable committed memory".to_owned());
    }
    Ok(spans)
}

pub(crate) fn find_unique_in_spans<'a>(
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

pub(crate) fn read_bytes_eq(addr: usize, expected: &[u8]) -> bool {
    if !is_readable_range(addr, expected.len()) {
        return false;
    }
    // SAFETY: `is_readable_range` verified `[addr, addr + expected.len())` is committed readable memory.
    let actual = unsafe { core::slice::from_raw_parts(addr as *const u8, expected.len()) };
    actual == expected
}

fn contains_radio_marker(base: usize, rdata: &PeSection, image_size: usize) -> bool {
    let marker_sig = Signature {
        bytes: RADIO_STATIONS_MARKER,
        mask: &[b'x'; 20],
        known_rva_v1021: RADIO_STATIONS_FMT_HINT_RVA as u32,
    };

    if rdata.contains_rva(
        RADIO_STATIONS_FMT_HINT_RVA as u32,
        RADIO_STATIONS_MARKER.len(),
    ) {
        if let Some(hint_addr) = base.checked_add(RADIO_STATIONS_FMT_HINT_RVA) {
            if read_bytes_eq(hint_addr, RADIO_STATIONS_MARKER) {
                return true;
            }
        }
    }

    let Some(rdata_start) = base.checked_add(rdata.virtual_address as usize) else {
        return false;
    };
    let max_len = image_size.saturating_sub(rdata.virtual_address as usize);
    let rdata_len = (rdata.virtual_size as usize).min(max_len);
    for (span_start, span_len) in readable_spans(rdata_start, rdata_len) {
        // SAFETY: `readable_spans` verified the span is committed and readable.
        let slice = unsafe { core::slice::from_raw_parts(span_start as *const u8, span_len) };
        if scan_bytes(slice, &marker_sig).is_some() {
            return true;
        }
    }
    false
}

fn try_inspect_candidate_module(
    region_base: usize,
    region_size: usize,
) -> Option<MappedGameModule> {
    if region_base < 0x1_0000 || (region_base & 0xFFF) != 0 || region_size < 0x200 {
        return None;
    }
    let initial_len = region_size.min(0x1000);
    if !is_readable_range(region_base, initial_len) {
        return None;
    }
    // SAFETY: `is_readable_range` verified `[region_base, region_base + initial_len)`.
    let initial_slice =
        unsafe { core::slice::from_raw_parts(region_base as *const u8, initial_len) };
    if &initial_slice[0..2] != b"MZ" {
        return None;
    }

    let meta = parse_pe64_header_meta(initial_slice)?;
    if meta.size_of_image != EXPECTED_GAME_IMAGE_SIZE
        && meta.size_of_image < MIN_FALLBACK_GAME_IMAGE_SIZE
    {
        return None;
    }

    let needed_headers = meta
        .sections_offset
        .checked_add(meta.num_sections.checked_mul(40)?)?
        .max(meta.size_of_headers.min(0x10000));
    if needed_headers > 0x10000 || !is_readable_range(region_base, needed_headers) {
        return None;
    }
    // SAFETY: `is_readable_range` verified `[region_base, region_base + needed_headers)`.
    let header_slice =
        unsafe { core::slice::from_raw_parts(region_base as *const u8, needed_headers) };
    let sections = parse_pe64_sections(header_slice)?;

    let text = sections.iter().find(|s| s.name == ".text")?.clone();
    let rdata = sections.iter().find(|s| s.name == ".rdata")?.clone();
    let text_start = region_base.checked_add(text.virtual_address as usize)?;
    if text.virtual_size == 0
        || (text.virtual_address as usize).checked_add(text.virtual_size as usize)?
            > meta.size_of_image
        // Reject raw unmapped file-read buffers (`PAGE_READWRITE` / `PAGE_READONLY`) held by
        // launchers such as Vodka/Larp before or alongside the real executable PE64 image.
        || !is_executable_readable_page(text_start)
        || readable_spans(text_start, (text.virtual_size as usize).min(0x1000)).is_empty()
    {
        return None;
    }

    if !contains_radio_marker(region_base, &rdata, meta.size_of_image) {
        return None;
    }

    Some(MappedGameModule {
        base: region_base,
        image_size: meta.size_of_image,
        sections,
    })
}

/// Walks user-space memory via `VirtualQuery` to locate the live PE64 image of `game_scarlett_master.exe`
/// regardless of ASLR or manual mapping (Vodka / Larp / native load).
pub fn find_game_module() -> Option<MappedGameModule> {
    let mut addr = 0usize;
    let mut fallback_candidate: Option<MappedGameModule> = None;

    while addr <= USER_SPACE_LIMIT {
        let Some(mbi) = virtual_query(addr) else {
            break;
        };
        let region_base = mbi.BaseAddress as usize;
        let Some(next_addr) = region_base.checked_add(mbi.RegionSize) else {
            break;
        };
        if next_addr <= addr {
            break;
        }

        if mbi.State == MEM_COMMIT && is_readable_protect(mbi.Protect) {
            if let Some(module) = try_inspect_candidate_module(region_base, mbi.RegionSize) {
                if module.image_size == EXPECTED_GAME_IMAGE_SIZE {
                    return Some(module);
                }
                if fallback_candidate.is_none() {
                    fallback_candidate = Some(module);
                }
            }
        }

        addr = next_addr;
    }

    fallback_candidate
}
