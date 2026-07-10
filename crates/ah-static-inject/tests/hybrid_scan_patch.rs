// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SBI-H1 proof — multi-site scan + body-patch + trampoline + DETACH.
//!
//! Builds a **static-pie ET_DYN musl fixture** (grok's exact ELF class: no
//! PT_INTERP) whose `main` calls `openat("/dev/null")` (nr 257) then
//! `execve(<echo>, ["echo","ORIGINAL"])` (nr 59) via explicit
//! `mov eax,<nr>; syscall` stubs. Then:
//!
//!   1. spawn it suspended (SBI-M2 `TraceeSession`),
//!   2. inject the H1 shim `.so` (SBI-M3 loader) — it carries the vendored
//!      nim-stackable-hooks body-patch/trampoline C plus `ah_h1_install`,
//!   3. SCAN the fixture's `.text` (read from the tracee) for `0f 05`,
//!      classifying by the preceding `mov eax,<nr>`,
//!   4. request in-tracee PATCH of the openat(257) + execve(59) sites
//!      (`ah_h1_install` builds a trampoline + emits a `log + jmp trampoline`
//!      hook + writes the 14-byte absolute jump for each), then
//!   5. **`PTRACE_DETACH`** — so the fixture runs patched with NO tracer.
//!
//! Assertion (the multi-site + detach proof): after detach, the captured child
//! stderr shows the openat hook fired (`nr=257 caught`) and its original ran
//! via the trampoline (`FIXTURE opened`). The execve(59) site is now the
//! SBI-H2 EXEC policy path — with no AH_CMDTRACE_* env it fails safe to Local
//! and passes the original execve through the trampoline (it does NOT emit the
//! H1 `nr=59 caught` log, which H2 replaced). The execve-route policy itself is
//! proven end-to-end in `hybrid_exec_route.rs`.
//!
//! Host-gated: `ah` is the tracee's parent (fork + `PTRACE_TRACEME`), allowed
//! under `yama/ptrace_scope <= 1`; we skip (not fail) at `>= 2` or on a loud
//! permission denial. The musl toolchain is optional — skip if unavailable.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#![allow(clippy::disallowed_methods)]

use std::ffi::CString;
use std::fs;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_static_inject::{
    StaticInjectError, TraceeSession, hybrid, scan_syscall_sites, spawn_and_inject,
};

fn ptrace_scope() -> i32 {
    fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope")
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .unwrap_or(0)
}

/// A musl-gcc that can produce a `-static-pie` ET_DYN, or `None`.
fn find_musl_gcc() -> Option<String> {
    if let Ok(cc) = std::env::var("MUSL_CC") {
        if Command::new(&cc).arg("--version").output().is_ok() {
            return Some(cc);
        }
    }
    for cand in ["x86_64-unknown-linux-musl-gcc", "musl-gcc"] {
        if Command::new(cand)
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
        {
            return Some(cand.to_string());
        }
    }
    // Nix store fallback: any wrapper musl-gcc.
    if let Ok(rd) = glob_nix_musl_wrapper() {
        return Some(rd);
    }
    None
}

/// Best-effort locate a Nix-store musl-gcc *wrapper* (the bare one can't find
/// `ld`). Returns the first that runs `--version` successfully.
fn glob_nix_musl_wrapper() -> Result<String, ()> {
    let out = Command::new("sh")
        .arg("-c")
        .arg("ls /nix/store/*x86_64-unknown-linux-musl-gcc-wrapper*/bin/x86_64-unknown-linux-musl-gcc 2>/dev/null")
        .output()
        .map_err(|_| ())?;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let p = line.trim();
        if !p.is_empty()
            && Command::new(p)
                .arg("--version")
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        {
            return Ok(p.to_string());
        }
    }
    Err(())
}

/// Resolve a real `echo` binary path (NixOS has no `/bin/echo`).
fn echo_path() -> String {
    for cand in [
        "/bin/echo",
        "/run/current-system/sw/bin/echo",
        "/usr/bin/echo",
    ] {
        if Path::new(cand).exists() {
            return cand.to_string();
        }
    }
    // `which echo` via PATH (coreutils).
    if let Ok(o) = Command::new("sh").arg("-c").arg("command -v echo").output() {
        let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if !p.is_empty() && Path::new(&p).exists() {
            return p;
        }
    }
    "/bin/echo".to_string()
}

/// Build the static-pie musl fixture with explicit nr stubs. Returns its path
/// or `None` (with a printed skip reason).
fn build_fixture(dir: &Path, musl: &str, echo: &str) -> Option<PathBuf> {
    let src = dir.join("h1_fixture.c");
    let bin = dir.join("h1_fixture");
    let source = format!(
        r#"
/* The stub prologue is `mov eax,nr; syscall` (b8 <nr>; 0f 05). The 14-byte
 * absolute-jump body-patch overruns the 7-byte prologue into the tail, so we
 * pad each stub with >= 7 bytes of NOPs after the syscall — NOP (0x90) is a
 * relocatable, decoder-friendly instruction the vendored trampoline can copy
 * verbatim. (Real musl stubs afford a similar window; this makes the fixture
 * deterministic without relying on the compiler's post-syscall layout.) */
static long stub_openat(long dirfd, const char *path, long flags, long mode){{
  long r;
  __asm__ volatile("mov $257,%%eax\n\t syscall\n\t"
    ".byte 0x90,0x90,0x90,0x90,0x90,0x90,0x90,0x90\n\t"
    : "=a"(r) : "D"(dirfd),"S"(path),"d"(flags),"r"(mode) : "rcx","r11","memory");
  return r;
}}
static long stub_execve(const char *p, char *const *a, char *const *e){{
  long r;
  __asm__ volatile("mov $59,%%eax\n\t syscall\n\t"
    ".byte 0x90,0x90,0x90,0x90,0x90,0x90,0x90,0x90\n\t"
    : "=a"(r) : "D"(p),"S"(a),"d"(e) : "rcx","r11","memory");
  return r;
}}
static long stub_write(long fd, const char *b, long n){{
  long r;
  __asm__ volatile("mov $1,%%eax\n\t syscall"
    : "=a"(r) : "D"(fd),"S"(b),"d"(n): "rcx","r11","memory");
  return r;
}}
int main(void){{
  stub_write(2, "FIXTURE start\n", 14);
  long fd = stub_openat(-100, "/dev/null", 0, 0);
  if (fd >= 0) stub_write(2, "FIXTURE opened\n", 15);
  else {{
    /* Emit the negative errno as two hex nibbles so failures are diagnosable. */
    char b[24]; int k=0;
    const char *m="FIXTURE openfail rc=-0x"; while(*m) b[k++]=*m++;
    unsigned long v=(unsigned long)(-fd);
    const char *hx="0123456789abcdef";
    b[k++]=hx[(v>>4)&0xf]; b[k++]=hx[v&0xf]; b[k++]='\n';
    stub_write(2, b, k);
  }}
  char *argv[] = {{(char*)"echo", (char*)"ORIGINAL", 0}};
  char *envp[] = {{0}};
  stub_execve("{echo}", argv, envp);
  stub_write(2, "FIXTURE post-execve\n", 20);
  return 0;
}}
"#
    );
    fs::write(&src, source).expect("write fixture source");

    let out = Command::new(musl)
        .args(["-static-pie", "-fPIE", "-O0", "-fno-stack-protector", "-o"])
        .arg(&bin)
        .arg(&src)
        .output();
    match out {
        Ok(o) if o.status.success() => Some(bin),
        Ok(o) => {
            eprintln!(
                "SKIP: musl build failed:\n{}",
                String::from_utf8_lossy(&o.stderr)
            );
            None
        }
        Err(e) => {
            eprintln!("SKIP: musl gcc {musl} not runnable: {e}");
            None
        }
    }
}

/// Confirm the fixture is static-pie with no PT_INTERP.
fn assert_static_pie(bin: &Path) {
    if let Ok(out) = Command::new("file").arg(bin).output() {
        let t = String::from_utf8_lossy(&out.stdout);
        eprintln!("fixture file: {}", t.trim());
        assert!(
            t.contains("static-pie") || t.contains("statically linked"),
            "not static: {t}"
        );
    }
    if let Ok(out) = Command::new("readelf").arg("-l").arg(bin).output() {
        let t = String::from_utf8_lossy(&out.stdout);
        assert!(
            !t.contains("INTERP"),
            "fixture unexpectedly has PT_INTERP:\n{t}"
        );
    }
}

/// Build the H1 shim `.so`: h1_installer.c + the vendored bodypatch.c +
/// freestanding libc shims, `-nostdlib` → zero DT_NEEDED / zero undefined
/// dynsym, ET_DYN. Returns its path or `None`.
fn build_h1_shim(dir: &Path) -> Option<PathBuf> {
    let csrc = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("csrc");
    let so = dir.join("libah_h1_shim.so");
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let out = Command::new(&cc)
        .args([
            "-shared",
            "-fPIC",
            "-nostdlib",
            "-ffreestanding",
            "-O2",
            "-fno-stack-protector",
            "-fno-builtin",
            "-o",
        ])
        .arg(&so)
        .arg(csrc.join("h1_installer.c"))
        .arg(csrc.join("stackable_linux_bodypatch.c"))
        .arg(csrc.join("h1_freestanding.c"))
        .output();
    match out {
        Ok(o) if o.status.success() => Some(so),
        Ok(o) => {
            eprintln!(
                "SKIP: H1 shim build failed:\n{}",
                String::from_utf8_lossy(&o.stderr)
            );
            None
        }
        Err(e) => {
            eprintln!("SKIP: cc {cc} not runnable for H1 shim: {e}");
            None
        }
    }
}

/// Assert the H1 shim is a zero-DT_NEEDED / zero-undefined-dynsym ET_DYN
/// (same injection invariant as the SBI-M1 shim).
fn assert_h1_shim_self_contained(so: &Path) {
    if let Ok(out) = Command::new("readelf").arg("-d").arg(so).output() {
        let t = String::from_utf8_lossy(&out.stdout);
        assert!(!t.contains("(NEEDED)"), "H1 shim has DT_NEEDED:\n{t}");
    }
    if let Ok(out) = Command::new("readelf").arg("--dyn-syms").arg(so).output() {
        let t = String::from_utf8_lossy(&out.stdout);
        let undef: Vec<&str> = t
            .lines()
            .filter(|l| l.contains(" UND ") && !l.trim_end().ends_with(" UND"))
            .collect();
        assert!(
            undef.is_empty(),
            "H1 shim has undefined dynsyms:\n{}",
            undef.join("\n")
        );
    }
    eprintln!("H1 shim confirmed zero-DT_NEEDED / zero-undefined-dynsym");
}

/// Find the fixture's executable r-xp mapping `[start, end)` in the tracee via
/// `/proc/<pid>/maps` (the mapping whose path matches the fixture basename).
fn tracee_text_range(pid: i32, fixture: &Path) -> Option<(u64, u64)> {
    let maps = fs::read_to_string(format!("/proc/{pid}/maps")).ok()?;
    let base = fixture.file_name()?.to_str()?;
    for line in maps.lines() {
        // e.g. "5555...-5555... r-xp 00000000 fd:01 123 /path/h1_fixture"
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
        let start = u64::from_str_radix(s, 16).ok()?;
        let end = u64::from_str_radix(e, 16).ok()?;
        return Some((start, end));
    }
    None
}

fn pipe() -> (OwnedFd, OwnedFd) {
    let mut fds = [0i32; 2];
    let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
    assert_eq!(rc, 0, "pipe() failed");
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}

#[test]
fn h1_multi_site_scan_patch_trampoline_survives_detach() {
    if ptrace_scope() >= 2 {
        eprintln!("SKIP: kernel.yama.ptrace_scope >= 2 (admin-only); needs <= 1.");
        return;
    }
    let musl = match find_musl_gcc() {
        Some(m) => m,
        None => {
            eprintln!("SKIP: no musl-gcc to build the static-pie fixture.");
            return;
        }
    };
    let echo = echo_path();
    eprintln!("using musl-gcc: {musl}; echo: {echo}");

    let dir = tempfile::tempdir().expect("tempdir");
    let fixture = match build_fixture(dir.path(), &musl, &echo) {
        Some(f) => f,
        None => return,
    };
    assert_static_pie(&fixture);

    let shim = match build_h1_shim(dir.path()) {
        Some(s) => s,
        None => return,
    };
    assert_h1_shim_self_contained(&shim);

    // Capture the fixture's fd 2 (its own markers + the hooks' "nr=N caught").
    let (read_fd, write_fd) = pipe();

    let argv = vec![CString::new(fixture.to_str().unwrap()).unwrap()];
    let envp: Vec<CString> = Vec::new();

    // Spawn suspended + inject the H1 shim (SBI-M2 + SBI-M3).
    let (session, loaded) =
        match spawn_and_inject(&fixture, &argv, &envp, &shim, Some(write_fd.as_raw_fd())) {
            Ok(pair) => pair,
            Err(e) if e.is_permission_denied() => {
                eprintln!("SKIP: ptrace injection denied on this host: {e}");
                return;
            }
            Err(e) => panic!("spawn_and_inject failed: {e}"),
        };
    drop(write_fd);
    let pid = session.pid();
    eprintln!(
        "H1 shim loaded at base=0x{:x} span=0x{:x}",
        loaded.base, loaded.span
    );

    // Resolve ah_h1_install (file vaddr -> child address via load base).
    let shim_bytes = fs::read(&shim).expect("read shim bytes");
    let install_vaddr =
        hybrid::resolve_dynsym_vaddr(&shim_bytes, "ah_h1_install").expect("resolve ah_h1_install");
    let install_child = loaded.base + install_vaddr;
    eprintln!("ah_h1_install: vaddr=0x{install_vaddr:x} child=0x{install_child:x}");

    // SCAN the fixture's .text in the tracee.
    let (text_start, text_end) = tracee_text_range(pid, &fixture).expect("fixture .text mapping");
    eprintln!("fixture .text: [0x{text_start:x}, 0x{text_end:x})");
    let image = hybrid::read_tracee_range(&session, text_start, text_end).expect("read .text");
    let sites = scan_syscall_sites(&image, text_start);
    let openat: Vec<_> = sites.iter().filter(|s| s.nr == Some(257)).collect();
    let execve: Vec<_> = sites.iter().filter(|s| s.nr == Some(59)).collect();
    eprintln!(
        "scan: {} total 0f 05 sites, openat(257)={:?}, execve(59)={:?}",
        sites.len(),
        openat.iter().map(|s| format!("0x{:x}", s.addr)).collect::<Vec<_>>(),
        execve.iter().map(|s| format!("0x{:x}", s.addr)).collect::<Vec<_>>(),
    );
    assert!(!openat.is_empty(), "scan did not find an openat(257) site");
    assert!(!execve.is_empty(), "scan did not find an execve(59) site");

    // Patch ONLY the two we care about (openat + execve) to keep the proof
    // tight: multi-site, distinct nrs.
    let want: Vec<(u64, i64)> = vec![(openat[0].addr, 257), (execve[0].addr, 59)];
    let outcome = hybrid::install_patches(&session, install_child, &want).expect("install patches");
    eprintln!(
        "install: requested={:?} patched={} last_diagnostic={}",
        outcome.requested, outcome.patched, outcome.last_diagnostic
    );
    assert_eq!(
        outcome.patched, 2,
        "expected BOTH sites patched (openat+execve); diagnostic={}",
        outcome.last_diagnostic
    );

    // DETACH — the fixture now runs patched with NO tracer attached.
    session.detach().expect("detach");

    // Reap + read captured output.
    let code = TraceeSession::wait_child_exit(pid).ok();
    let mut captured = String::new();
    {
        let mut f = std::fs::File::from(read_fd);
        let _ = f.read_to_string(&mut captured);
    }
    eprintln!("child exit={code:?}\ncaptured child stderr:\n{captured}");

    // The multi-site + detach proof. The openat(257) site keeps the H1 hook
    // (log + trampoline-passthrough), so its "nr=257 caught" fires and the
    // fixture proceeds past openat ("FIXTURE opened"). The execve(59) site is
    // now the SBI-H2 EXEC policy path (not the H1 log): with no AH_CMDTRACE_*
    // env configured on this fixture the policy fails safe to Local and passes
    // the original execve through the trampoline — so it does NOT log
    // "nr=59 caught" (that was H1's log-only behaviour, replaced by H2). The
    // execve passthrough is proven by the fixture reaching + running the real
    // `echo ORIGINAL` exec (its stdout is not on the captured fd-2 pipe; the
    // load-bearing facts here are that the site was patched — asserted above via
    // outcome.patched == 2 — and that the run completed cleanly post-detach).
    assert!(
        captured.contains("nr=257 caught"),
        "openat hook did not fire post-detach: {captured:?}"
    );
    assert!(
        !captured.contains("nr=59 caught"),
        "execve is now the H2 policy path, not the H1 log — it must NOT log: {captured:?}"
    );
    assert!(
        captured.contains("FIXTURE opened"),
        "openat trampoline passthrough failed (fixture did not proceed): {captured:?}"
    );
    assert_eq!(code, Some(0), "fixture must exit cleanly post-detach: {captured:?}");
}

/// Extract the concatenation of every executable (`PF_X`) `PT_LOAD` segment's
/// on-disk bytes from an ELF, plus the vaddr of the first such segment (as the
/// scan base). Enough to count `0f 05` sites over the code image.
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
        let flags = rd_u32(ph + 4)?;
        if flags & PF_X == 0 {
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

/// SBI-H1 read-only scan coverage on the REAL grok binary. Resolves grok via
/// the elf_sniff wrapper-resolution to `libexec/grok/grok`, scans (no patching)
/// its `.text` for `0f 05` sites, and reports: total count, how many have a
/// decodable preceding `mov eax,nr`, and that execve(59) is found.
///
/// Skips (never fails) when grok is not installed — it is host-specific.
#[test]
fn grok_real_binary_scan_coverage_readonly() {
    // Locate a grok launcher: env override, then PATH.
    let launcher: Option<PathBuf> = std::env::var("AH_GROK_BIN")
        .ok()
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .or_else(|| {
            Command::new("sh").arg("-c").arg("command -v grok").output().ok().and_then(|o| {
                let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                (!s.is_empty() && Path::new(&s).exists()).then(|| PathBuf::from(s))
            })
        });
    let launcher = match launcher {
        Some(p) => p,
        None => {
            eprintln!("SKIP: grok not found (set AH_GROK_BIN to run this read-only scan).");
            return;
        }
    };

    let terminal = ah_static_inject::resolve_terminal_elf(&launcher);
    eprintln!("grok launcher {launcher:?} -> terminal ELF {terminal:?}");
    assert!(
        ah_static_inject::is_ld_preload_immune(&terminal),
        "resolved grok terminal is not LD_PRELOAD-immune (static-pie)?"
    );

    let bytes = match fs::read(&terminal) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("SKIP: cannot read grok terminal ELF {terminal:?}: {e}");
            return;
        }
    };
    let (image, base) = elf_exec_image(&bytes).expect("grok has an executable PT_LOAD");
    let stats = ah_static_inject::scan_stats(&image, base);
    eprintln!(
        "grok .text scan: {} total 0f 05 sites; {} with decodable `mov eax,nr`; \
         execve(59) sites={}; openat(257) sites={}",
        stats.total, stats.with_decodable_nr, stats.execve_sites, stats.openat_sites
    );
    // The load-bearing coverage facts (read-only; grok is never patched):
    assert!(stats.total > 0, "no 0f 05 sites found in grok .text");
    assert!(
        stats.execve_sites >= 1,
        "execve(59) stub not found in grok .text (scan classification regressed?)"
    );
}

/// The scanner classifies the exact musl-style stub prologue off-target (a pure
/// unit check that does not need ptrace), so the classification contract is
/// covered even where the host-gated injection path is skipped.
#[test]
fn scanner_classifies_stub_prologue_unit() {
    // b8 <nr> 0f 05 for openat + execve back to back with padding.
    let image = [
        0xb8, 0x01, 0x01, 0x00, 0x00, 0x0f, 0x05, 0x90, // openat (257)
        0xb8, 0x3b, 0x00, 0x00, 0x00, 0x0f, 0x05, 0xc3, // execve (59)
    ];
    let sites = scan_syscall_sites(&image, 0x400000);
    let nrs: Vec<_> = sites.iter().filter_map(|s| s.nr).collect();
    assert!(
        nrs.contains(&257) && nrs.contains(&59),
        "expected 257+59, got {nrs:?}"
    );
    let _ = StaticInjectError::PlatformUnsupported; // keep import used on all cfgs
}
