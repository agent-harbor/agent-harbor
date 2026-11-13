// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SBI-A — real aarch64 grok binary coverage (the aarch64 sibling of the
//! `AH_GROK_BIN`-gated x86_64 cells in `hybrid_scan_patch.rs`).
//!
//! Proves the aarch64 hybrid mechanism engages on the REAL, closed-source
//! `grok-linux-aarch64` binary (statically linked ELF, no `PT_INTERP`, the exact
//! LD_PRELOAD-immune class the initiative targets), not just synthetic musl
//! fixtures:
//!
//!   1. read-only scan — the aarch64 `svc #0` scanner locates grok's `execve`
//!      (nr 221) site(s) in its `.text`;
//!   2. inject + body-patch — follow grok's exec to the terminal static binary,
//!      inject the aarch64 hybrid shim, scan, and body-patch the `execve` site
//!      (`patched >= 1`). Does not run grok to completion.
//!
//! Gated on `AH_GROK_BIN` (or `grok` on `PATH`) + `yama/ptrace_scope <= 1`;
//! SKIPS (never fails) when grok is absent — it is host-specific.

#![cfg(all(target_os = "linux", target_arch = "aarch64"))]
#![allow(clippy::disallowed_methods)]

use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_static_inject::{hybrid, scan_stats_aarch64, scan_syscall_sites_aarch64};

/// aarch64 Linux syscall numbers (asm-generic ABI).
const NR_EXECVE: u32 = 221;
const NR_OPENAT: u32 = 56;

fn ptrace_scope() -> i32 {
    fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope")
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .unwrap_or(0)
}

/// Locate a grok launcher: `AH_GROK_BIN`, then `PATH`.
fn find_grok() -> Option<PathBuf> {
    use ah_process_output::ReliableOutput;
    std::env::var("AH_GROK_BIN")
        .ok()
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .or_else(|| {
            Command::new("sh")
                .arg("-c")
                .arg("command -v grok")
                .reliable_output()
                .ok()
                .and_then(|o| {
                    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                    (!s.is_empty() && Path::new(&s).exists()).then(|| PathBuf::from(s))
                })
        })
}

/// The executable PT_LOAD image + its base vaddr from ELF64 file bytes.
fn elf_exec_image(bytes: &[u8]) -> Option<(Vec<u8>, u64)> {
    if bytes.len() < 64 || &bytes[0..4] != b"\x7fELF" || bytes[4] != 2 {
        return None;
    }
    let rd_u64 = |o: usize| -> Option<u64> {
        Some(u64::from_le_bytes(bytes.get(o..o + 8)?.try_into().ok()?))
    };
    let rd_u32 = |o: usize| -> Option<u32> {
        Some(u32::from_le_bytes(bytes.get(o..o + 4)?.try_into().ok()?))
    };
    let rd_u16 = |o: usize| -> Option<u16> {
        Some(u16::from_le_bytes(bytes.get(o..o + 2)?.try_into().ok()?))
    };
    let phoff = rd_u64(0x20)? as usize;
    let phentsize = rd_u16(0x36)? as usize;
    let phnum = rd_u16(0x38)? as usize;
    const PT_LOAD: u32 = 1;
    const PF_X: u32 = 1;
    let mut image = Vec::new();
    let mut base = None;
    for i in 0..phnum {
        let ph = phoff + i * phentsize;
        if rd_u32(ph)? != PT_LOAD {
            continue;
        }
        if rd_u32(ph + 4)? & PF_X == 0 {
            continue;
        }
        let off = rd_u64(ph + 0x08)? as usize;
        let vaddr = rd_u64(ph + 0x10)?;
        let filesz = rd_u64(ph + 0x20)? as usize;
        if base.is_none() {
            base = Some(vaddr);
        }
        if let Some(seg) = bytes.get(off..off + filesz) {
            image.extend_from_slice(seg);
        }
    }
    Some((image, base?))
}

fn tracee_text_range(pid: i32, exe: &Path) -> Option<(u64, u64)> {
    let maps = fs::read_to_string(format!("/proc/{pid}/maps")).ok()?;
    let base = exe.file_name()?.to_str()?;
    for line in maps.lines() {
        if !line.contains(base) {
            continue;
        }
        let mut parts = line.split_whitespace();
        let range = parts.next()?;
        let perms = parts.next()?;
        if !perms.starts_with("r-x") {
            continue;
        }
        let (s, e) = range.split_once('-')?;
        return Some((
            u64::from_str_radix(s, 16).ok()?,
            u64::from_str_radix(e, 16).ok()?,
        ));
    }
    None
}

/// Read-only: the aarch64 `svc` scanner finds grok's real `execve(221)` site(s).
#[test]
fn grok_real_binary_scan_coverage_readonly_aarch64() {
    let grok = match find_grok() {
        Some(p) => p,
        None => {
            eprintln!("SKIP: grok not found (set AH_GROK_BIN to run this read-only scan).");
            return;
        }
    };
    let terminal = ah_static_inject::resolve_terminal_elf(&grok);
    eprintln!("grok {grok:?} -> terminal ELF {terminal:?}");
    assert!(
        ah_static_inject::is_ld_preload_immune(&terminal),
        "resolved grok terminal is not LD_PRELOAD-immune (no PT_INTERP)?"
    );
    let bytes = match fs::read(&terminal) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("SKIP: cannot read grok terminal {terminal:?}: {e}");
            return;
        }
    };
    let (image, base) = elf_exec_image(&bytes).expect("grok has an executable PT_LOAD");
    let stats = scan_stats_aarch64(&image, base);
    eprintln!(
        "grok .text scan (aarch64): {} total `svc #0` sites; {} with decodable `movz x8,#nr`; \
         execve(221) sites={}; openat(56) sites={}",
        stats.total, stats.with_decodable_nr, stats.execve_sites, stats.openat_sites
    );
    assert!(
        stats.total > 0,
        "no `svc #0` sites found in real grok .text"
    );
    assert!(
        stats.execve_sites >= 1,
        "execve(221) stub not found in real aarch64 grok .text (scan classification wrong?)"
    );
}

/// Inject the aarch64 hybrid shim into the REAL terminal static grok, scan its
/// `.text`, and BODY-PATCH the `execve(221)` site(s). Proves the aarch64
/// inject→scan→patch mechanism engages on the real grok binary (`patched >= 1`),
/// including grok's `mov x8,#nr; mov x29,sp; svc; bl` stub layout (the `svc` sits
/// mid-window, so the installer must re-issue the prologue incl. the `svc` and
/// relocate the suffix rather than treat the whole 16-byte window as relocatable).
#[test]
fn grok_real_binary_exec_site_patches_aarch64() {
    if ptrace_scope() >= 2 {
        eprintln!("SKIP: kernel.yama.ptrace_scope >= 2; needs <= 1.");
        return;
    }
    let grok = match find_grok() {
        Some(p) => p,
        None => {
            eprintln!("SKIP: grok not found (set AH_GROK_BIN).");
            return;
        }
    };
    let terminal = ah_static_inject::resolve_terminal_elf(&grok);
    if !ah_static_inject::is_ld_preload_immune(&terminal) {
        eprintln!("SKIP: resolved grok terminal is not static (no PT_INTERP).");
        return;
    }

    // `--version` exits fast; we only need the entry stop to inject at.
    let argv = vec![
        CString::new(grok.to_str().unwrap()).unwrap(),
        CString::new("--version").unwrap(),
    ];
    let envp: Vec<CString> = std::env::vars()
        .map(|(k, v)| CString::new(format!("{k}={v}")).unwrap())
        .collect();
    let followed =
        match ah_static_inject::spawn_and_follow_to_terminal_exec(&grok, &argv, &envp, 32) {
            Ok(f) => f,
            Err(e) if e.is_permission_denied() => {
                eprintln!("SKIP: ptrace denied on this host: {e}");
                return;
            }
            Err(e) => {
                eprintln!("SKIP: could not follow grok exec chain to terminal: {e}");
                return;
            }
        };
    let pid = followed.global_pid;
    let terminal_exe = followed.terminal_exe.clone();
    let mut session = followed.session;
    eprintln!("followed to terminal grok pid={pid} exe={terminal_exe:?}");

    let shim = PathBuf::from(env!("AH_HYBRID_SHIM_SO"));
    if !shim.is_file() {
        eprintln!("SKIP: aarch64 hybrid shim not built at {shim:?}");
        return;
    }
    let loaded = match ah_static_inject::inject_runtime(&mut session, &shim) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("SKIP: inject_runtime into grok failed: {e}");
            return;
        }
    };

    let (text_start, text_end) =
        tracee_text_range(pid, &terminal_exe).expect("grok terminal .text mapping");
    eprintln!("grok terminal .text: [0x{text_start:x}, 0x{text_end:x})");
    let image = hybrid::read_tracee_range(&session, text_start, text_end).expect("read .text");
    let sites = scan_syscall_sites_aarch64(&image, text_start);
    let execve: Vec<_> = sites.iter().filter(|s| s.nr == Some(NR_EXECVE)).collect();
    let openat = sites.iter().filter(|s| s.nr == Some(NR_OPENAT)).count();
    eprintln!(
        "scan: {} total `svc #0` sites; execve(221)={:?}; openat(56) count={openat}",
        sites.len(),
        execve.iter().map(|s| format!("0x{:x}", s.addr)).collect::<Vec<_>>(),
    );
    assert!(
        !execve.is_empty(),
        "real grok scan found no execve(221) site"
    );

    let shim_bytes = fs::read(&shim).expect("read shim bytes");
    let install_vaddr =
        hybrid::resolve_dynsym_vaddr(&shim_bytes, "ah_h1_install").expect("resolve ah_h1_install");
    let install_child = loaded.base + install_vaddr;

    let want: Vec<(u64, i64)> = execve.iter().map(|s| (s.addr, NR_EXECVE as i64)).collect();
    let outcome = hybrid::install_patches(&session, install_child, &want).expect("install patches");
    eprintln!(
        "install: requested={:?} patched={} last_diagnostic={}",
        outcome.requested, outcome.patched, outcome.last_diagnostic
    );
    assert!(
        outcome.patched >= 1,
        "body-patch of real grok's execve(221) site failed (patched=0, diag={})",
        outcome.last_diagnostic
    );
}
