use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=exports.txt");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let exports_path = manifest_dir.join("exports.txt");

    let raw = fs::read_to_string(&exports_path).expect("failed to read exports.txt");
    let mut entries: Vec<(u16, String)> = Vec::with_capacity(129);
    for (line_no, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let ord_str = parts.next().expect("missing ordinal");
        let name = parts.next().expect("missing export name");
        assert!(
            parts.next().is_none(),
            "unexpected extra tokens on line {}",
            line_no + 1
        );
        let ord: u16 = ord_str.parse().expect("invalid ordinal integer");
        assert_eq!(
            ord as usize,
            entries.len() + 1,
            "exports.txt ordinals must be contiguous 1..=129"
        );
        assert!(
            name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
            "invalid export identifier: {name}"
        );
        entries.push((ord, name.to_string()));
    }
    assert_eq!(entries.len(), 129, "exports.txt must contain 129 exports");

    let mut def = String::from("LIBRARY \"libHttpClient.GDK.dll\"\nEXPORTS\n");
    for (idx, (ord, name)) in entries.iter().enumerate() {
        writeln!(def, "    {name}=proxy_thunk_{idx} @{ord}").unwrap();
    }
    let def_path = out_dir.join("proxy.def");
    fs::write(&def_path, def).expect("failed to write proxy.def");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        println!("cargo:rustc-cdylib-link-arg=/DEF:{}", def_path.display());
        println!("cargo:rustc-cdylib-link-arg=/IGNORE:4070");
        println!("cargo:rustc-cdylib-link-arg=/DELAYLOAD:bcryptprimitives.dll");
        println!("cargo:rustc-cdylib-link-arg=delayimp.lib");
    }

    let mut thunks = String::new();
    writeln!(thunks, "pub const EXPORT_COUNT: usize = {};", entries.len()).unwrap();
    writeln!(thunks, "pub static EXPORT_NAMES: [&[u8]; EXPORT_COUNT] = [").unwrap();
    for (_, name) in &entries {
        writeln!(thunks, "    b\"{name}\\0\",").unwrap();
    }
    writeln!(thunks, "];").unwrap();

    writeln!(thunks, "extern \"C\" {{").unwrap();
    for idx in 0..entries.len() {
        writeln!(thunks, "    fn proxy_thunk_{idx}() -> i32;").unwrap();
    }
    writeln!(thunks, "}}").unwrap();

    writeln!(
        thunks,
        "static THUNK_FNS: [unsafe extern \"C\" fn() -> i32; EXPORT_COUNT] = ["
    )
    .unwrap();
    for idx in 0..entries.len() {
        writeln!(thunks, "    proxy_thunk_{idx},").unwrap();
    }
    writeln!(thunks, "];").unwrap();

    writeln!(thunks, "#[cfg(target_arch = \"x86_64\")]").unwrap();
    writeln!(thunks, "core::arch::global_asm!(").unwrap();
    writeln!(thunks, "    \".text\",").unwrap();
    writeln!(thunks, "    \".globl DllMain\",").unwrap();
    writeln!(thunks, "    \".p2align 4\",").unwrap();
    writeln!(thunks, "    \"DllMain:\",").unwrap();
    writeln!(thunks, "    \"    jmp {{dll_main_fn}}\",").unwrap();
    writeln!(thunks, "    \".p2align 4\",").unwrap();
    writeln!(thunks, "    \"proxy_cold_common:\",").unwrap();
    // Entry rsp % 16 == 8; subtracting 0x98 aligns rsp to 16 bytes before `call`
    // and leaves caller shadow space + stack arguments untouched for tail `jmp rax`.
    writeln!(thunks, "    \"    sub rsp, 0x98\",").unwrap();
    writeln!(thunks, "    \"    movaps xmmword ptr [rsp + 0x20], xmm0\",").unwrap();
    writeln!(thunks, "    \"    movaps xmmword ptr [rsp + 0x30], xmm1\",").unwrap();
    writeln!(thunks, "    \"    movaps xmmword ptr [rsp + 0x40], xmm2\",").unwrap();
    writeln!(thunks, "    \"    movaps xmmword ptr [rsp + 0x50], xmm3\",").unwrap();
    writeln!(thunks, "    \"    mov qword ptr [rsp + 0x60], rcx\",").unwrap();
    writeln!(thunks, "    \"    mov qword ptr [rsp + 0x68], rdx\",").unwrap();
    writeln!(thunks, "    \"    mov qword ptr [rsp + 0x70], r8\",").unwrap();
    writeln!(thunks, "    \"    mov qword ptr [rsp + 0x78], r9\",").unwrap();
    writeln!(thunks, "    \"    mov qword ptr [rsp + 0x80], r10\",").unwrap();
    writeln!(thunks, "    \"    mov qword ptr [rsp + 0x88], r11\",").unwrap();
    writeln!(thunks, "    \"    mov ecx, eax\",").unwrap();
    writeln!(thunks, "    \"    call {{resolve_fn}}\",").unwrap();
    writeln!(thunks, "    \"    movaps xmm0, xmmword ptr [rsp + 0x20]\",").unwrap();
    writeln!(thunks, "    \"    movaps xmm1, xmmword ptr [rsp + 0x30]\",").unwrap();
    writeln!(thunks, "    \"    movaps xmm2, xmmword ptr [rsp + 0x40]\",").unwrap();
    writeln!(thunks, "    \"    movaps xmm3, xmmword ptr [rsp + 0x50]\",").unwrap();
    writeln!(thunks, "    \"    mov rcx, qword ptr [rsp + 0x60]\",").unwrap();
    writeln!(thunks, "    \"    mov rdx, qword ptr [rsp + 0x68]\",").unwrap();
    writeln!(thunks, "    \"    mov r8, qword ptr [rsp + 0x70]\",").unwrap();
    writeln!(thunks, "    \"    mov r9, qword ptr [rsp + 0x78]\",").unwrap();
    writeln!(thunks, "    \"    mov r10, qword ptr [rsp + 0x80]\",").unwrap();
    writeln!(thunks, "    \"    mov r11, qword ptr [rsp + 0x88]\",").unwrap();
    writeln!(thunks, "    \"    add rsp, 0x98\",").unwrap();
    writeln!(thunks, "    \"    jmp rax\",").unwrap();

    for idx in 0..entries.len() {
        let offset = idx * 8;
        writeln!(thunks, "    \".globl proxy_thunk_{idx}\",").unwrap();
        writeln!(thunks, "    \".p2align 4\",").unwrap();
        writeln!(thunks, "    \"proxy_thunk_{idx}:\",").unwrap();
        writeln!(thunks, "    \"    lea rax, [rip + {{orig_procs}}]\",").unwrap();
        writeln!(thunks, "    \"    mov rax, qword ptr [rax + {offset}]\",").unwrap();
        writeln!(thunks, "    \"    test rax, rax\",").unwrap();
        writeln!(thunks, "    \"    jz 2f\",").unwrap();
        writeln!(thunks, "    \"    jmp rax\",").unwrap();
        writeln!(thunks, "    \"2:\",").unwrap();
        writeln!(thunks, "    \"    mov eax, {idx}\",").unwrap();
        writeln!(thunks, "    \"    jmp proxy_cold_common\",").unwrap();
    }

    writeln!(thunks, "    dll_main_fn = sym dll_main_impl,").unwrap();
    writeln!(thunks, "    orig_procs = sym ORIG_PROCS,").unwrap();
    writeln!(thunks, "    resolve_fn = sym resolve_and_bootstrap,").unwrap();
    writeln!(thunks, ");").unwrap();

    let thunks_path = out_dir.join("thunks.rs");
    fs::write(&thunks_path, thunks).expect("failed to write thunks.rs");
}
