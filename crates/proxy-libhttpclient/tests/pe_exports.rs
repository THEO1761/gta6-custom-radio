use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use object::read::pe::PeFile64;
use proxy_libhttpclient::logger::{init_logger, log_line, LogLevel};
use proxy_libhttpclient::{
    fallback_efail, invoke_export_stub_for_test, resolve_orig_for_dir, resolved_proc_addr,
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("{prefix}_{pid}_{nanos}"));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn find_or_build_cdylib(temp_target: &Path) -> PathBuf {
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    let target_root = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root.join("target"));
    let existing = target_root.join(profile).join("proxy_libhttpclient.dll");
    if existing.is_file() {
        return existing;
    }

    let mut cmd = Command::new("cargo");
    cmd.current_dir(workspace_root)
        .args(["build", "--lib", "-p", "proxy-libhttpclient"]);
    if !cfg!(debug_assertions) {
        cmd.arg("--release");
    }
    let status = cmd
        .arg("--target-dir")
        .arg(temp_target)
        .status()
        .expect("failed to invoke cargo build for cdylib");
    assert!(status.success(), "cargo build cdylib failed");
    temp_target.join(profile).join("proxy_libhttpclient.dll")
}

#[test]
fn test_dll_exports_match_stock_129_ordinals() {
    let expected: Vec<(u16, String)> = include_str!("../exports.txt")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let mut parts = line.split_whitespace();
            let ord: u16 = parts.next().unwrap().parse().unwrap();
            let name = parts.next().unwrap().to_string();
            assert!(parts.next().is_none(), "unexpected token in exports.txt");
            (ord, name)
        })
        .collect();
    assert_eq!(expected.len(), 129);

    let temp = TempDir::new("proxy_pe_exports_target");
    let dll_path = find_or_build_cdylib(temp.path());
    let bytes = fs::read(&dll_path).expect("failed to read built proxy_libhttpclient.dll");

    let pe = PeFile64::parse(bytes.as_slice()).expect("failed to parse PE64");
    let export_table = pe
        .export_table()
        .expect("failed to read export table")
        .expect("DLL has no export table");
    let exports = export_table.exports().expect("failed to decode exports");

    let mut actual: Vec<(u16, String)> = exports
        .iter()
        .map(|exp| {
            let name_bytes = exp.name.expect("all 129 exports must be named");
            let name = std::str::from_utf8(name_bytes).unwrap().to_string();
            (exp.ordinal.0, name)
        })
        .collect();
    actual.sort_by_key(|(ord, _)| *ord);

    assert_eq!(actual, expected);

    // Ensure the static PE import directory never pulls in host-only DLLs that are
    // unimplemented in Xbox title manual-mappers (`user32.dll`, `bcryptprimitives.dll`).
    if let Some(import_table) = pe.import_table().expect("failed to read import table") {
        let mut descs = import_table
            .descriptors()
            .expect("failed to iterate import descriptors");
        let mut imported_dlls = Vec::new();
        while let Some(desc) = descs.next().expect("failed to decode import descriptor") {
            let dll_name = import_table
                .name(desc.name.get(object::LittleEndian))
                .expect("failed to read import dll name");
            imported_dlls.push(String::from_utf8_lossy(dll_name).to_ascii_lowercase());
        }
        assert!(
            !imported_dlls.iter().any(|d| d == "bcryptprimitives.dll"),
            "bcryptprimitives.dll must be delay-loaded, never statically imported: {imported_dlls:?}"
        );
        assert!(
            !imported_dlls.iter().any(|d| d == "user32.dll"),
            "user32.dll must be dynamically loaded, never statically imported: {imported_dlls:?}"
        );
    }
}

#[test]
fn test_missing_orig_returns_efail_and_never_jumps_null() {
    const E_FAIL: i32 = 0x8000_4005_u32 as i32;

    let empty_dir = TempDir::new("proxy_missing_orig");
    let res = resolve_orig_for_dir(empty_dir.path());
    assert_eq!(res, Err(E_FAIL));

    let efail_addr = fallback_efail as *const () as usize;
    assert_ne!(efail_addr, 0);
    for idx in 0..129 {
        assert_eq!(
            resolved_proc_addr(idx),
            efail_addr,
            "slot {idx} must route to fallback_efail, never 0x0"
        );
    }

    let direct_ret = unsafe { fallback_efail() };
    assert_eq!(direct_ret, E_FAIL);

    let thunk_ret = invoke_export_stub_for_test(0);
    assert_eq!(thunk_ret, E_FAIL);

    // Also verify corrupt/0-byte libHttpClient.GDK.orig.dll degrades safely to E_FAIL.
    let corrupt_dir = TempDir::new("proxy_corrupt_orig");
    fs::write(corrupt_dir.path().join("libHttpClient.GDK.orig.dll"), b"").unwrap();
    assert_eq!(resolve_orig_for_dir(corrupt_dir.path()), Err(E_FAIL));
    assert_eq!(invoke_export_stub_for_test(128), E_FAIL);
}

#[test]
fn test_logger_writes_custom_radio_log() {
    let temp = TempDir::new("proxy_logger_test");
    init_logger(temp.path(), LogLevel::Info).expect("init_logger failed");
    log_line(LogLevel::Info, "hello");
    log_line(LogLevel::Debug, "hidden-debug");
    log_line(LogLevel::Warn, "warning-line");

    let log_file = temp.path().join("CustomRadio").join("custom_radio.log");
    assert!(log_file.is_file(), "custom_radio.log was not created");
    let contents = fs::read_to_string(&log_file).unwrap();
    assert!(contents.contains("hello"), "log missing Info line");
    assert!(contents.contains("warning-line"), "log missing Warn line");
    assert!(
        !contents.contains("hidden-debug"),
        "log should filter Debug when level is Info"
    );
}
