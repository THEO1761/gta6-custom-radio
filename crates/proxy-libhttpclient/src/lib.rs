//! Proxy DLL entry point and 129-export forwarder for `libHttpClient.GDK.dll`.

pub mod logger;
pub mod runtime;

use std::ffi::{c_char, c_void, CStr, OsString};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Once;

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{
    DisableThreadLibraryCalls, GetModuleFileNameW, GetProcAddress, LoadLibraryW,
};
use windows_sys::Win32::System::Performance::QueryPerformanceCounter;
use windows_sys::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows_sys::Win32::System::Threading::{
    CreateMutexW, CreateThread, GetCurrentProcessId, GetCurrentThreadId,
};

use logger::{init_logger, log_line, LogLevel};

const ORIG_DLL_NAME: &str = "libHttpClient.GDK.orig.dll";
const E_FAIL: i32 = 0x8000_4005_u32 as i32;

include!(concat!(env!("OUT_DIR"), "/thunks.rs"));

const _: () = assert!(core::mem::size_of::<[AtomicUsize; EXPORT_COUNT]>() == EXPORT_COUNT * 8);

static ORIG_PROCS: [AtomicUsize; EXPORT_COUNT] = [const { AtomicUsize::new(0) }; EXPORT_COUNT];

static SELF_HMODULE: AtomicUsize = AtomicUsize::new(0);
static SINGLETON_MUTEX_HANDLE: AtomicUsize = AtomicUsize::new(0);
static PRNG_STATE: AtomicU64 = AtomicU64::new(0);
static BOOTSTRAP_ONCE: Once = Once::new();
static PROBE_ONCE: Once = Once::new();

// ---------------------------------------------------------------------------
// MSVC delay-load hooks for `bcryptprimitives.dll!ProcessPrng`
// ---------------------------------------------------------------------------
// When `proxy_libhttpclient.dll` is manual-mapped as an Xbox Title DLL
// (`libHttpClient.GDK.dll`) by loaders such as Vodka/LarpCity, `bcryptprimitives.dll`
// is outside the title host policy. Delay-loading it removes `bcryptprimitives.dll`
// from `IMAGE_DIRECTORY_ENTRY_IMPORT` completely and transparently falls back to a
// lock-free SplitMix64 PRNG (used solely for Rust `HashMap` seed initialization).

const DLI_NOTE_PRE_GET_PROC_ADDRESS: u32 = 2;
const DLI_FAIL_LOAD_LIB: u32 = 3;
const DLI_FAIL_GET_PROC: u32 = 4;

#[repr(C)]
struct DelayLoadProc {
    f_import_by_name: i32,
    name_or_ordinal: usize,
}

#[repr(C)]
struct DelayLoadInfo {
    cb: u32,
    pidd: *const c_void,
    ppfn: *mut *const c_void,
    sz_dll: *const c_char,
    dlp: DelayLoadProc,
    hmod_cur: HMODULE,
    pfn_cur: *const c_void,
    dw_last_error: u32,
}

#[cfg(all(target_arch = "x86_64", target_os = "windows", target_env = "msvc"))]
core::arch::global_asm!(
    ".section .data,\"dw\"",
    ".globl __pfnDliNotifyHook2",
    ".p2align 3",
    "__pfnDliNotifyHook2:",
    "    .quad {notify_hook}",
    ".globl __pfnDliFailureHook2",
    ".p2align 3",
    "__pfnDliFailureHook2:",
    "    .quad {failure_hook}",
    notify_hook = sym delay_load_notify_hook,
    failure_hook = sym delay_load_failure_hook,
);

unsafe fn is_bcryptprimitives_dll(sz_dll: *const c_char) -> bool {
    if sz_dll.is_null() {
        return false;
    }
    CStr::from_ptr(sz_dll)
        .to_str()
        .is_ok_and(|name| name.eq_ignore_ascii_case("bcryptprimitives.dll"))
}

/// Lock-free SplitMix64 fallback for `bcryptprimitives.dll!ProcessPrng` when running
/// inside a title DLL sandbox where `bcryptprimitives.dll` cannot be loaded.
///
/// # Safety
/// Caller must provide a valid writable buffer `pb_data` of length `cb_data` (or `cb_data == 0`).
pub unsafe extern "system" fn fallback_process_prng(pb_data: *mut u8, cb_data: usize) -> i32 {
    if pb_data.is_null() || cb_data == 0 {
        return 1;
    }

    let mut qpc = 0i64;
    QueryPerformanceCounter(&mut qpc);
    let mix = (qpc as u64)
        ^ ((GetCurrentProcessId() as u64) << 32)
        ^ (GetCurrentThreadId() as u64)
        ^ 0x9E37_79B9_7F4A_7C15;

    let mut state = PRNG_STATE
        .fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed)
        .wrapping_add(mix);

    let out = core::slice::from_raw_parts_mut(pb_data, cb_data);
    let mut idx = 0usize;
    while idx < out.len() {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        let bytes = z.to_le_bytes();
        let take = (out.len() - idx).min(8);
        out[idx..idx + take].copy_from_slice(&bytes[..take]);
        idx += take;
    }
    1
}

unsafe extern "system" fn delay_load_notify_hook(
    dli_notify: u32,
    pdli: *mut c_void,
) -> *const c_void {
    if pdli.is_null() {
        return core::ptr::null();
    }
    if dli_notify == DLI_NOTE_PRE_GET_PROC_ADDRESS {
        let info = &*(pdli as *const DelayLoadInfo);
        let self_hmod = SELF_HMODULE.load(Ordering::Acquire) as HMODULE;
        if !self_hmod.is_null()
            && info.hmod_cur == self_hmod
            && is_bcryptprimitives_dll(info.sz_dll)
        {
            return fallback_process_prng as *const c_void;
        }
    }
    core::ptr::null()
}

unsafe extern "system" fn delay_load_failure_hook(
    dli_notify: u32,
    pdli: *mut c_void,
) -> *const c_void {
    if pdli.is_null() {
        return core::ptr::null();
    }
    let info = &*(pdli as *const DelayLoadInfo);
    if !is_bcryptprimitives_dll(info.sz_dll) {
        return core::ptr::null();
    }
    match dli_notify {
        DLI_FAIL_LOAD_LIB => {
            let self_hmod = SELF_HMODULE.load(Ordering::Acquire);
            if self_hmod != 0 {
                self_hmod as *const c_void
            } else {
                core::ptr::dangling::<c_void>()
            }
        }
        DLI_FAIL_GET_PROC => fallback_process_prng as *const c_void,
        _ => core::ptr::null(),
    }
}

/// Claims a process-scoped Win32 named mutex so that if both `mods\gta6_custom_radio.dll`
/// and `<GameRoot>\libHttpClient.GDK.dll` are present in the same process, only the first
/// instance activates hooks and audio while the second stays in clean passthrough mode.
fn claim_process_radio_singleton() -> bool {
    let pid = unsafe { GetCurrentProcessId() };
    let name = format!("Local\\GTA6CustomRadio_Runtime_{pid}");
    match claim_named_mutex(&name) {
        Some(handle) => {
            SINGLETON_MUTEX_HANDLE.store(handle as usize, Ordering::Release);
            true
        }
        None => false,
    }
}

fn claim_named_mutex(name: &str) -> Option<*mut c_void> {
    let wide: Vec<u16> = name.encode_utf16().chain(core::iter::once(0)).collect();
    let handle = unsafe { CreateMutexW(core::ptr::null(), 0, wide.as_ptr()) };
    if handle.is_null() {
        return None;
    }
    let err = unsafe { GetLastError() };
    if err == ERROR_ALREADY_EXISTS {
        unsafe {
            CloseHandle(handle);
        }
        return None;
    }
    Some(handle)
}

/// Returns `true` iff `path`'s file name matches `libHttpClient.GDK.dll` ASCII case-insensitively.
pub fn is_proxy_filename(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("libhttpclient.gdk.dll"))
}

/// Resolves `custom_radio.toml` in priority order:
/// `<dll_dir>\custom_radio.toml` -> `<appdata_dir>\GTA6CustomRadio\custom_radio.toml` ->
/// `<game_root>\custom_radio.toml`, falling back to `<dll_dir>\custom_radio.toml`.
pub fn resolve_config_path(
    dll_dir: &Path,
    appdata_dir: Option<&Path>,
    game_root: Option<&Path>,
) -> PathBuf {
    let dll_cfg = dll_dir.join("custom_radio.toml");
    if dll_cfg.is_file() {
        return dll_cfg;
    }
    if let Some(appdata) = appdata_dir {
        let appdata_cfg = appdata.join("GTA6CustomRadio").join("custom_radio.toml");
        if appdata_cfg.is_file() {
            return appdata_cfg;
        }
    }
    if let Some(root) = game_root {
        let game_cfg = root.join("custom_radio.toml");
        if game_cfg.is_file() {
            return game_cfg;
        }
    }
    dll_cfg
}

/// Safe fallback stub returned when `libHttpClient.GDK.orig.dll` or an export is missing.
///
/// # Safety
/// Safe to invoke via any C ABI function pointer signature that returns an `HRESULT` (`i32`)
/// when ignoring arguments and failing cleanly with `E_FAIL`.
pub unsafe extern "C" fn fallback_efail() -> i32 {
    E_FAIL
}

/// Minimal DLL entry point; stores `HMODULE`, disables thread notifications, and for native
/// mod plugins (`!is_proxy_filename`) spawns a detached bootstrap thread outside loader lock.
extern "system" fn dll_main_impl(
    hinst_dll: HMODULE,
    fdw_reason: u32,
    _lpv_reserved: *mut core::ffi::c_void,
) -> i32 {
    if fdw_reason == DLL_PROCESS_ATTACH {
        SELF_HMODULE.store(hinst_dll as usize, Ordering::Release);
        unsafe {
            DisableThreadLibraryCalls(hinst_dll);
        }
        if let Some(self_path) = self_module_path() {
            if !is_proxy_filename(&self_path) {
                let thread = unsafe {
                    CreateThread(
                        core::ptr::null(),
                        0,
                        Some(native_mod_thread_proc),
                        core::ptr::null_mut(),
                        0,
                        core::ptr::null_mut(),
                    )
                };
                if !thread.is_null() {
                    unsafe {
                        CloseHandle(thread);
                    }
                }
            }
        }
    }
    1
}

unsafe extern "system" fn native_mod_thread_proc(_param: *mut core::ffi::c_void) -> u32 {
    BOOTSTRAP_ONCE.call_once(bootstrap_native_mod);
    0
}

fn bootstrap_native_mod() {
    let self_path = self_module_path();
    let dll_dir = self_path
        .as_deref()
        .and_then(Path::parent)
        .map(Path::to_path_buf);
    let appdata_dir = std::env::var_os("APPDATA").map(PathBuf::from);

    let fallback_log_root = appdata_dir.as_ref().map(|dir| dir.join("GTA6CustomRadio"));
    let logger_ready = dll_dir
        .as_deref()
        .is_some_and(|dir| init_logger(dir, LogLevel::Info).is_ok())
        || fallback_log_root
            .as_deref()
            .is_some_and(|dir| init_logger(dir, LogLevel::Info).is_ok());

    if logger_ready {
        let cfg_path = resolve_runtime_config_path();
        log_line(
            LogLevel::Info,
            &format!(
                "native mod plugin bootstrap starting outside loader lock (module={}, config={})",
                self_path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "<unknown>".to_owned()),
                cfg_path.display()
            ),
        );
        spawn_game_probe_once(cfg_path);
    }
}

fn resolve_runtime_config_path() -> PathBuf {
    let self_path = self_module_path();
    let dll_dir = self_path
        .as_deref()
        .and_then(Path::parent)
        .map(Path::to_path_buf);
    let appdata_dir = std::env::var_os("APPDATA").map(PathBuf::from);
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let effective_dll_dir = dll_dir
        .as_deref()
        .or(exe_dir.as_deref())
        .unwrap_or_else(|| Path::new("."));
    resolve_config_path(
        effective_dll_dir,
        appdata_dir.as_deref(),
        exe_dir.as_deref(),
    )
}

extern "C" fn resolve_and_bootstrap(idx: usize) -> usize {
    BOOTSTRAP_ONCE.call_once(bootstrap);
    let addr = ORIG_PROCS
        .get(idx)
        .map(|slot| slot.load(Ordering::Acquire))
        .unwrap_or(0);
    if addr == 0 {
        fallback_efail as *const () as usize
    } else {
        addr
    }
}

fn self_module_path() -> Option<PathBuf> {
    let hmod = SELF_HMODULE.load(Ordering::Acquire);
    if hmod == 0 {
        return None;
    }
    let mut buf = vec![0u16; 260];
    loop {
        let len = unsafe { GetModuleFileNameW(hmod as HMODULE, buf.as_mut_ptr(), buf.len() as u32) }
            as usize;
        if len == 0 {
            return None;
        }
        if len < buf.len() {
            let os = OsString::from_wide(&buf[..len]);
            return Some(PathBuf::from(os));
        }
        if buf.len() >= 32_768 {
            return None;
        }
        buf.resize(buf.len() * 2, 0);
    }
}

fn self_module_dir() -> Option<PathBuf> {
    self_module_path().and_then(|p| p.parent().map(Path::to_path_buf))
}

fn candidate_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::with_capacity(3);
    let push_unique = |dirs: &mut Vec<PathBuf>, dir: PathBuf| {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };

    if let Some(dir) = self_module_dir() {
        push_unique(&mut dirs, dir);
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        push_unique(&mut dirs, dir);
    }
    if let Ok(dir) = std::env::current_dir() {
        push_unique(&mut dirs, dir);
    }
    dirs
}

fn bootstrap() {
    let dirs = candidate_dirs();
    let mut logger_ready = dirs
        .iter()
        .find(|d| d.is_dir())
        .is_some_and(|log_root| init_logger(log_root, LogLevel::Info).is_ok());
    if !logger_ready {
        if let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) {
            logger_ready = init_logger(&appdata.join("GTA6CustomRadio"), LogLevel::Info).is_ok();
        }
    }
    log_line(
        LogLevel::Info,
        "proxy-libhttpclient bootstrap starting outside loader lock",
    );

    if let Some(table) = dirs.iter().find_map(|dir| try_load_orig_for_dir(dir).ok()) {
        commit_table(&table);
    } else {
        commit_table(&[fallback_efail as *const () as usize; EXPORT_COUNT]);
        log_line(
            LogLevel::Error,
            "libHttpClient.GDK.orig.dll missing or invalid in all candidate paths; routing all 129 exports to E_FAIL",
        );
    }

    if logger_ready {
        let cfg_path = resolve_runtime_config_path();
        log_line(
            LogLevel::Info,
            &format!("proxy runtime using config path {}", cfg_path.display()),
        );
        spawn_game_probe_once(cfg_path);
    }
}

fn spawn_game_probe_once(config_path: PathBuf) {
    PROBE_ONCE.call_once(|| {
        if !claim_process_radio_singleton() {
            log_line(
                LogLevel::Warn,
                "another GTA VI Custom Radio DLL instance is already active in this process; keeping this instance in transparent passthrough mode",
            );
            return;
        }
        if let Err(err) = std::thread::Builder::new()
            .name("gta6-radio-runtime".to_owned())
            .spawn(move || runtime::run_mod_runtime(config_path))
        {
            log_line(
                LogLevel::Warn,
                &format!("failed to spawn custom radio runtime worker: {err}"),
            );
        }
    });
}

#[cfg(test)]
fn format_station_info_line(st: &game_hooks::stations::StationInfo) -> String {
    format!(
        "station idx={} ptr=0x{:016x} settings=0x{:016x} hash=0x{:08x} flags=0x{:08x} wheel_order={} hidden={} ondemand={} protect=0x{:x} hex64={}",
        st.idx,
        st.station_ptr,
        st.settings_ptr,
        st.name_hash,
        st.flags,
        st.wheel_order,
        st.hidden,
        st.ondemand,
        st.protect,
        st.hex64
    )
}

#[cfg(test)]
fn diff_u32_snapshots(prev: &[(usize, u32)], curr: &[(usize, u32)]) -> Vec<(usize, u32, u32)> {
    let mut diffs = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < prev.len() && j < curr.len() {
        let (off_a, val_a) = prev[i];
        let (off_b, val_b) = curr[j];
        if off_a == off_b {
            if val_a != val_b {
                diffs.push((off_a, val_a, val_b));
            }
            i += 1;
            j += 1;
        } else if off_a < off_b {
            i += 1;
        } else {
            j += 1;
        }
    }
    diffs
}

#[cfg(test)]
fn format_mgr_diff_summary(diffs: &[(usize, u32, u32)]) -> String {
    const MAX_PER_LINE: usize = 16;
    let shown = diffs.len().min(MAX_PER_LINE);
    let mut parts = Vec::with_capacity(shown);
    for &(off, old, new) in &diffs[..shown] {
        parts.push(format!("(0x{off:03x}, 0x{old:08x}, 0x{new:08x})"));
    }
    let mut out = parts.join(", ");
    if diffs.len() > MAX_PER_LINE {
        out.push_str(&format!(" (+{} more)", diffs.len() - MAX_PER_LINE));
    }
    out
}

fn has_valid_pe64_header(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut dos = [0u8; 64];
    if file.read_exact(&mut dos).is_err() || &dos[0..2] != b"MZ" {
        return false;
    }
    let e_lfanew = u32::from_le_bytes([dos[0x3C], dos[0x3D], dos[0x3E], dos[0x3F]]) as u64;
    if file.seek(SeekFrom::Start(e_lfanew)).is_err() {
        return false;
    }
    let mut nt = [0u8; 26];
    if file.read_exact(&mut nt).is_err() {
        return false;
    }
    &nt[0..4] == b"PE\0\0" && u16::from_le_bytes([nt[24], nt[25]]) == 0x020B
}

fn try_load_orig_for_dir(dir: &Path) -> Result<[usize; EXPORT_COUNT], i32> {
    let orig_path = dir.join(ORIG_DLL_NAME);
    if !has_valid_pe64_header(&orig_path) {
        log_line(
            LogLevel::Warn,
            &format!(
                "orig DLL missing or invalid PE64 header at {}",
                orig_path.display()
            ),
        );
        return Err(E_FAIL);
    }

    let wide: Vec<u16> = orig_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let hmod = unsafe { LoadLibraryW(wide.as_ptr()) };
    if hmod.is_null() {
        log_line(
            LogLevel::Warn,
            &format!("LoadLibraryW failed for {}", orig_path.display()),
        );
        return Err(E_FAIL);
    }

    let fallback = fallback_efail as *const () as usize;
    let mut table = [fallback; EXPORT_COUNT];
    let mut resolved_count = 0usize;
    for (idx, name_cstr) in EXPORT_NAMES.iter().enumerate() {
        if let Some(proc_fn) = unsafe { GetProcAddress(hmod, name_cstr.as_ptr()) } {
            table[idx] = proc_fn as usize;
            resolved_count += 1;
        } else {
            let name =
                std::str::from_utf8(&name_cstr[..name_cstr.len() - 1]).unwrap_or("<non-utf8>");
            log_line(
                LogLevel::Warn,
                &format!("missing export in orig DLL: {name}; routing to E_FAIL"),
            );
        }
    }

    log_line(
        LogLevel::Info,
        &format!(
            "loaded {} ({resolved_count}/{EXPORT_COUNT} exports resolved)",
            orig_path.display()
        ),
    );
    Ok(table)
}

fn commit_table(table: &[usize; EXPORT_COUNT]) {
    for (idx, &addr) in table.iter().enumerate() {
        ORIG_PROCS[idx].store(addr, Ordering::Release);
    }
}

/// Attempts to load `libHttpClient.GDK.orig.dll` from `dir` and populate the 129-export jump table.
///
/// On missing or invalid backup DLL, routes all 129 slots to `fallback_efail` and returns `Err(E_FAIL)`.
pub fn resolve_orig_for_dir(dir: &Path) -> Result<(), i32> {
    match try_load_orig_for_dir(dir) {
        Ok(table) => {
            commit_table(&table);
            Ok(())
        }
        Err(err) => {
            commit_table(&[fallback_efail as *const () as usize; EXPORT_COUNT]);
            Err(err)
        }
    }
}

/// Returns the currently installed target address for export slot `index` (`0..129`).
pub fn resolved_proc_addr(index: usize) -> usize {
    ORIG_PROCS
        .get(index)
        .map(|slot| slot.load(Ordering::Acquire))
        .unwrap_or(0)
}

/// Invokes export thunk `index` (`0..129`) with zero arguments for offline stub verification.
pub fn invoke_export_stub_for_test(index: usize) -> i32 {
    let thunk = THUNK_FNS
        .get(index)
        .copied()
        .expect("export index out of bounds");
    unsafe { thunk() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_file(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("{name}_{}_{nanos}", std::process::id()))
    }

    #[test]
    fn test_pe64_header_validation_rejects_missing_and_corrupt_files() {
        let missing = unique_temp_file("proxy_missing.dll");
        assert!(!has_valid_pe64_header(&missing));

        let empty = unique_temp_file("proxy_empty.dll");
        File::create(&empty).unwrap();
        assert!(!has_valid_pe64_header(&empty));
        let _ = std::fs::remove_file(&empty);

        let pe32 = unique_temp_file("proxy_pe32.dll");
        let mut buf = vec![0u8; 256];
        buf[0..2].copy_from_slice(b"MZ");
        buf[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        buf[0x80..0x84].copy_from_slice(b"PE\0\0");
        buf[0x80 + 24..0x80 + 26].copy_from_slice(&0x010Bu16.to_le_bytes());
        File::create(&pe32).unwrap().write_all(&buf).unwrap();
        assert!(!has_valid_pe64_header(&pe32));
        let _ = std::fs::remove_file(&pe32);
    }

    #[test]
    fn test_candidate_dirs_deduplicated_and_non_empty() {
        let dirs = candidate_dirs();
        assert!(!dirs.is_empty());
        for (i, d) in dirs.iter().enumerate() {
            assert!(!dirs[i + 1..].contains(d), "duplicate candidate dir: {d:?}");
        }
    }

    #[test]
    fn test_fast_path_thunk_preserves_x64_register_and_stack_args() {
        extern "C" fn target_probe(
            a: u64,
            b: u64,
            c: u64,
            d: u64,
            e: u64,
            f: u64,
            x0: f64,
            x1: f64,
            x2: f64,
            x3: f64,
        ) -> i32 {
            assert_eq!(a, 0x1111_2222_3333_4444);
            assert_eq!(b, 0x5555_6666_7777_8888);
            assert_eq!(c, 0x9999_AAAA_BBBB_CCCC);
            assert_eq!(d, 0xDDDD_EEEE_FFFF_0001);
            assert_eq!(e, 0x1234_5678_9ABC_DEF0);
            assert_eq!(f, 0x0FED_CBA9_8765_4321);
            // Note: on Win64 ABI, args 7..10 (x0..x3) are passed on the stack after `e` & `f`,
            // while args 1..4 use rcx..r9 or xmm0..xmm3 depending on position.
            assert!((x0 - 1.25).abs() < 1e-12);
            assert!((x1 + 2.5).abs() < 1e-12);
            assert!((x2 - 3.75).abs() < 1e-12);
            assert!((x3 - 42.125).abs() < 1e-12);
            0x0042_1337
        }

        extern "C" fn float_first_probe(x0: f64, x1: f64, x2: f64, x3: f64, s5: u64) -> i32 {
            assert!((x0 - 1.5).abs() < 1e-12);
            assert!((x1 + 2.25).abs() < 1e-12);
            assert!((x2 - 3.125).abs() < 1e-12);
            assert!((x3 - 4.0625).abs() < 1e-12);
            assert_eq!(s5, 0xCAFE_BABE_DEAD_BEEF);
            0x0000_7777
        }

        ORIG_PROCS[126].store(target_probe as *const () as usize, Ordering::Release);
        let thunk_int: unsafe extern "C" fn(
            u64,
            u64,
            u64,
            u64,
            u64,
            u64,
            f64,
            f64,
            f64,
            f64,
        ) -> i32 = unsafe { core::mem::transmute(THUNK_FNS[126]) };
        let res1 = unsafe {
            thunk_int(
                0x1111_2222_3333_4444,
                0x5555_6666_7777_8888,
                0x9999_AAAA_BBBB_CCCC,
                0xDDDD_EEEE_FFFF_0001,
                0x1234_5678_9ABC_DEF0,
                0x0FED_CBA9_8765_4321,
                1.25,
                -2.5,
                3.75,
                42.125,
            )
        };
        assert_eq!(res1, 0x0042_1337);

        ORIG_PROCS[127].store(float_first_probe as *const () as usize, Ordering::Release);
        let thunk_flt: unsafe extern "C" fn(f64, f64, f64, f64, u64) -> i32 =
            unsafe { core::mem::transmute(THUNK_FNS[127]) };
        let res2 = unsafe { thunk_flt(1.5, -2.25, 3.125, 4.0625, 0xCAFE_BABE_DEAD_BEEF) };
        assert_eq!(res2, 0x0000_7777);
    }

    #[test]
    fn test_is_proxy_filename_matches_case_insensitively() {
        assert!(is_proxy_filename(Path::new(
            r"C:\Games\GTA6\libHttpClient.GDK.dll"
        )));
        assert!(is_proxy_filename(Path::new("libhttpclient.gdk.dll")));
        assert!(is_proxy_filename(Path::new("LIBHTTPCLIENT.GDK.DLL")));
        assert!(!is_proxy_filename(Path::new(
            r"C:\Games\Launcher\mods\gta6_custom_radio.dll"
        )));
        assert!(!is_proxy_filename(Path::new("libHttpClient.GDK.orig.dll")));
        assert!(!is_proxy_filename(Path::new("")));
    }

    #[test]
    fn test_resolve_config_path_priority_and_fallback() {
        let base = unique_temp_file("proxy_cfg_resolve");
        let dll_dir = base.join("mods");
        let appdata_dir = base.join("appdata");
        let game_root = base.join("game");
        std::fs::create_dir_all(&dll_dir).unwrap();
        std::fs::create_dir_all(appdata_dir.join("GTA6CustomRadio")).unwrap();
        std::fs::create_dir_all(&game_root).unwrap();

        let dll_cfg = dll_dir.join("custom_radio.toml");
        let appdata_cfg = appdata_dir
            .join("GTA6CustomRadio")
            .join("custom_radio.toml");
        let game_cfg = game_root.join("custom_radio.toml");

        // 4. Fallback when none exist
        assert_eq!(
            resolve_config_path(&dll_dir, Some(&appdata_dir), Some(&game_root)),
            dll_cfg
        );

        // 3. Game root when only game_root exists
        std::fs::write(&game_cfg, "").unwrap();
        assert_eq!(
            resolve_config_path(&dll_dir, Some(&appdata_dir), Some(&game_root)),
            game_cfg
        );

        // 2. AppData overrides game_root
        std::fs::write(&appdata_cfg, "").unwrap();
        assert_eq!(
            resolve_config_path(&dll_dir, Some(&appdata_dir), Some(&game_root)),
            appdata_cfg
        );

        // 1. DLL dir overrides AppData and game_root
        std::fs::write(&dll_cfg, "").unwrap();
        assert_eq!(
            resolve_config_path(&dll_dir, Some(&appdata_dir), Some(&game_root)),
            dll_cfg
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_diff_u32_snapshots_and_probe_formatting() {
        let prev = vec![(0x00, 1), (0x04, 0xAAAA), (0x08, 3), (0x10, 9)];
        let curr = vec![(0x00, 1), (0x04, 0xBBBB), (0x0C, 7), (0x10, 10)];
        let diffs = diff_u32_snapshots(&prev, &curr);
        assert_eq!(diffs, vec![(0x04, 0xAAAA, 0xBBBB), (0x10, 9, 10)]);

        let summary = format_mgr_diff_summary(&diffs);
        assert!(summary.contains("0x004"));
        assert!(summary.contains("0x0000aaaa"));
        assert!(summary.contains("0x0000bbbb"));
        assert!(summary.contains("0x010"));

        let st = game_hooks::stations::StationInfo {
            idx: 2,
            station_ptr: 0x1000,
            settings_ptr: 0x2000,
            name_hash: 0x1234_ABCD,
            flags: 0x0000_0014,
            wheel_order: 5,
            hidden: true,
            ondemand: true,
            protect: 0x04,
            hex64: "001122".to_owned(),
        };
        let line = format_station_info_line(&st);
        assert!(line.contains("idx=2"));
        assert!(line.contains("hash=0x1234abcd"));
        assert!(line.contains("flags=0x00000014"));
        assert!(line.contains("wheel_order=5"));
        assert!(line.contains("hidden=true"));
        assert!(line.contains("ondemand=true"));
        assert!(line.contains("protect=0x4"));
        assert!(line.contains("hex64=001122"));
    }

    #[test]
    fn test_fallback_process_prng_and_named_singleton_mutex() {
        let mut a = [0u8; 32];
        let mut b = [0u8; 32];
        assert_eq!(unsafe { fallback_process_prng(a.as_mut_ptr(), a.len()) }, 1);
        assert_eq!(unsafe { fallback_process_prng(b.as_mut_ptr(), b.len()) }, 1);
        assert_ne!(a, [0u8; 32]);
        assert_ne!(a, b);
        assert_eq!(
            unsafe { fallback_process_prng(core::ptr::null_mut(), 0) },
            1
        );

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!(
            "Local\\GTA6CustomRadio_TestMutex_{}_{nanos}",
            std::process::id()
        );
        let first = claim_named_mutex(&name).expect("first claim must succeed");
        assert!(
            claim_named_mutex(&name).is_none(),
            "second claim while held must fail cleanly"
        );
        unsafe {
            CloseHandle(first);
        }
        let third = claim_named_mutex(&name).expect("claim after close must succeed");
        unsafe {
            CloseHandle(third);
        }
    }
}
