// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:ignore aarch svc movz nostdlib ffreestanding openat readelf tempdir
// cspell:ignore ptrace yama musl DT_NEEDED dynsyms backstop seccomp

//! SBI-A5b proof — the aarch64 seccomp PC-range backstop catches a scan-MISSED
//! `svc` site. The aarch64 sibling of `hybrid_backstop.rs`'s in-process non-exec
//! proof.
//!
//! Hybrid mode's primary interception is body-patching (SBI-H1/A5a). But a
//! stripped / inlined binary can hide an `svc #0` site the scan misses — that
//! raw syscall would run un-intercepted. SBI-A5b arms a **seccomp-BPF filter
//! with a PC-range allowlist** (`AUDIT_ARCH_AARCH64`): the injected shim's own
//! `.text` (hooks + trampolines + the untraced re-issue stub) and the emitted
//! hook-page pool are `RET_ALLOW`; every OTHER syscall (a missed site, whose
//! `svc` is still in the TARGET's `.text`) routes non-exec → `RET_TRAP` → the
//! in-process `SIGSYS` handler, which reads the trapped registers from the
//! aarch64 `ucontext.uc_mcontext` (`regs[8]`=nr, `regs[0..5]`=args), re-issues
//! the syscall via the allowlisted untraced `svc` stub, and writes the result
//! back into `regs[0]`.
//!
//! ## In-process non-exec backstop proof
//!
//! A static-pie aarch64 musl fixture issues **TWO** `openat` sites via the exact
//! A64 classified-syscall shape (`movz x8,#56; svc #0`). We PATCH one (A5a H1)
//! and DELIBERATELY LEAVE THE OTHER UNPATCHED, then arm the RET_TRAP PC-range
//! filter and DETACH. Assertions (real captured stderr, post-detach, no tracer):
//!   * the PATCHED openat proceeds (`FIXTURE opened A`) — its original `svc`
//!     re-issues from an ALLOWLISTED shim/hook PC and runs FREE (no trap /
//!     recursion);
//!   * the UNPATCHED openat is caught by the **SIGSYS backstop**
//!     (`backstop caught nr=56`, emitted by the shim's own handler) and
//!     re-issued so it still succeeds (`FIXTURE opened B`);
//!   * the program exits 0.
//!
//! This proves the scan's misses are still caught at the kernel boundary on
//! aarch64. (Unlike the x86_64 H1 hook, the aarch64 A5a non-exec LOG hook is a
//! pure passthrough with no marker of its own, so — unlike `hybrid_backstop.rs`
//! — the patched site is proven via `FIXTURE opened A` rather than an H1 hook
//! log; the backstop-specific assertions are otherwise identical and unweakened.)
//!
//! The fixture's own marker `write`s also trap the backstop (they are raw `svc`
//! in the target `.text`) — that is expected and harmless: they are re-issued
//! and succeed. The proof keys on the openat-specific markers.
//!
//! Host-gated exactly like the A5a exec-route test (needs `yama/ptrace_scope
//! <= 1`, a static-pie aarch64 musl toolchain, and a kernel with seccomp filter
//! support; skips otherwise).

#![cfg(all(target_os = "linux", target_arch = "aarch64"))]
#![allow(clippy::disallowed_methods)]

use std::ffi::CString;
use std::fs;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_static_inject::{TraceeSession, hybrid, scan_syscall_sites_aarch64, spawn_and_inject};

fn ptrace_scope() -> i32 {
    fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope")
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .unwrap_or(0)
}

/// A musl-gcc that can produce a static-pie aarch64 ELF, or `None`.
fn find_musl_gcc() -> Option<String> {
    use ah_process_output::ReliableOutput;
    if let Ok(cc) = std::env::var("MUSL_CC") {
        if Command::new(&cc).arg("--version").reliable_output().is_ok() {
            return Some(cc);
        }
    }
    for cand in [
        "aarch64-unknown-linux-musl-gcc",
        "aarch64-linux-musl-gcc",
        "musl-gcc",
    ] {
        if Command::new(cand)
            .arg("--version")
            .reliable_output()
            .map(|o| o.status.success())
            .unwrap_or(false)
        {
            return Some(cand.to_string());
        }
    }
    None
}

/// Build a static-pie aarch64 musl fixture that issues TWO openat sites (A and
/// B) and exits 0. Each openat uses the exact A64 classified-syscall shape
/// `movz x8,#56; svc #0` with 4 trailing `nop`s so the 16-byte A64 abs-jump
/// patch has a relocatable post-`svc` tail (mirrors the A5a fixture).
fn build_fixture(dir: &Path, musl: &str) -> Option<PathBuf> {
    use ah_process_output::ReliableOutput;
    let src = dir.join("a5b_fixture.c");
    let bin = dir.join("a5b_fixture");
    let source = r#"
static long stub_openat_A(long dirfd, const char *path, long flags, long mode){
  register long x0 __asm__("x0") = dirfd;
  register long x1 __asm__("x1") = (long)path;
  register long x2 __asm__("x2") = flags;
  register long x3 __asm__("x3") = mode;
  __asm__ volatile("mov x8, #56\n\t svc #0\n\t nop\n\t nop\n\t nop\n\t nop\n\t"
    : "+r"(x0) : "r"(x1),"r"(x2),"r"(x3) : "x8","memory");
  return x0;
}
static long stub_openat_B(long dirfd, const char *path, long flags, long mode){
  register long x0 __asm__("x0") = dirfd;
  register long x1 __asm__("x1") = (long)path;
  register long x2 __asm__("x2") = flags;
  register long x3 __asm__("x3") = mode;
  __asm__ volatile("mov x8, #56\n\t svc #0\n\t nop\n\t nop\n\t nop\n\t nop\n\t"
    : "+r"(x0) : "r"(x1),"r"(x2),"r"(x3) : "x8","memory");
  return x0;
}
static long stub_write(long fd, const char *b, long n){
  register long x0 __asm__("x0") = fd;
  register long x1 __asm__("x1") = (long)b;
  register long x2 __asm__("x2") = n;
  __asm__ volatile("mov x8, #64\n\t svc #0" : "+r"(x0) : "r"(x1),"r"(x2) : "x8","memory");
  return x0;
}
static void stub_exit(long code){
  register long x0 __asm__("x0") = code;
  __asm__ volatile("mov x8, #94\n\t svc #0" : : "r"(x0) : "x8","memory");
  __builtin_unreachable();
}
int main(void){
  stub_write(2, "FIXTURE start\n", 14);
  long a = stub_openat_A(-100, "/dev/null", 0, 0);
  if (a >= 0) stub_write(2, "FIXTURE opened A\n", 17);
  else        stub_write(2, "FIXTURE failA\n", 14);
  long b = stub_openat_B(-100, "/dev/null", 0, 0);
  if (b >= 0) stub_write(2, "FIXTURE opened B\n", 17);
  else        stub_write(2, "FIXTURE failB\n", 14);
  stub_write(2, "FIXTURE done\n", 13);
  stub_exit(0);
  return 0;
}
"#;
    fs::write(&src, source).expect("write fixture source");

    let out = Command::new(musl)
        .args(["-static-pie", "-fPIE", "-O0", "-fno-stack-protector", "-o"])
        .arg(&bin)
        .arg(&src)
        .reliable_output();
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

fn assert_static_pie(bin: &Path) {
    use ah_process_output::ReliableOutput;
    if let Ok(out) = Command::new("readelf").arg("-l").arg(bin).reliable_output() {
        let t = String::from_utf8_lossy(&out.stdout);
        assert!(
            !t.contains("INTERP"),
            "fixture unexpectedly has PT_INTERP:\n{t}"
        );
    }
}

/// Build the aarch64 H1(A5a)+H3(A5b) shim `.so`: h1_installer_aarch64.c +
/// h3_backstop_aarch64.c + the vendored A64 bodypatch + freestanding libc shims,
/// `-nostdlib` → zero DT_NEEDED / zero undefined dynsym, ET_DYN. Same recipe as
/// build.rs uses for the aarch64 `AH_HYBRID_SHIM_SO`.
fn build_shim(dir: &Path) -> Option<PathBuf> {
    use ah_process_output::ReliableOutput;
    let csrc = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("csrc");
    let so = dir.join("libah_a5b_shim.so");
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
        .arg(csrc.join("h1_installer_aarch64.c"))
        .arg(csrc.join("agentharborfs_fs_client_aarch64.c"))
        .arg(csrc.join("stackable_linux_bodypatch_aarch64.c"))
        .arg(csrc.join("h3_backstop_aarch64.c"))
        .arg(csrc.join("h1_freestanding.c"))
        .reliable_output();
    match out {
        Ok(o) if o.status.success() => Some(so),
        Ok(o) => {
            eprintln!(
                "SKIP: aarch64 H1+H3 shim build failed:\n{}",
                String::from_utf8_lossy(&o.stderr)
            );
            None
        }
        Err(e) => {
            eprintln!("SKIP: cc {cc} not runnable for shim: {e}");
            None
        }
    }
}

/// Assert the shim is a zero-DT_NEEDED / zero-undefined-dynsym ET_DYN.
fn assert_shim_self_contained(so: &Path) {
    use ah_process_output::ReliableOutput;
    if let Ok(out) = Command::new("readelf").arg("-d").arg(so).reliable_output() {
        let t = String::from_utf8_lossy(&out.stdout);
        assert!(!t.contains("(NEEDED)"), "aarch64 shim has DT_NEEDED:\n{t}");
    }
    if let Ok(out) = Command::new("readelf").arg("--dyn-syms").arg(so).reliable_output() {
        let t = String::from_utf8_lossy(&out.stdout);
        let undef: Vec<&str> = t
            .lines()
            .filter(|l| l.contains(" UND ") && !l.trim_end().ends_with(" UND"))
            .collect();
        assert!(
            undef.is_empty(),
            "aarch64 shim has undefined dynsyms:\n{}",
            undef.join("\n")
        );
    }
    eprintln!("aarch64 H1+H3 shim confirmed zero-DT_NEEDED / zero-undefined-dynsym");
}

fn tracee_text_range(pid: i32, fixture: &Path) -> Option<(u64, u64)> {
    let maps = fs::read_to_string(format!("/proc/{pid}/maps")).ok()?;
    let base = fixture.file_name()?.to_str()?;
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
fn h3_seccomp_backstop_catches_unpatched_openat_in_process_aarch64() {
    if ptrace_scope() >= 2 {
        eprintln!("SKIP: kernel.yama.ptrace_scope >= 2 (admin-only); needs <= 1.");
        return;
    }
    let musl = match find_musl_gcc() {
        Some(m) => m,
        None => {
            eprintln!("SKIP: no musl-gcc to build the static-pie aarch64 fixture.");
            return;
        }
    };
    eprintln!("using musl-gcc: {musl}");

    let dir = tempfile::tempdir().expect("tempdir");
    let fixture = match build_fixture(dir.path(), &musl) {
        Some(f) => f,
        None => return,
    };
    assert_static_pie(&fixture);

    let shim = match build_shim(dir.path()) {
        Some(s) => s,
        None => return,
    };
    assert_shim_self_contained(&shim);

    let (read_fd, write_fd) = pipe();

    let argv = vec![CString::new(fixture.to_str().unwrap()).unwrap()];
    let envp: Vec<CString> = Vec::new();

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
        "shim loaded at base=0x{:x} span=0x{:x}",
        loaded.base, loaded.span
    );

    let shim_bytes = fs::read(&shim).expect("read shim bytes");
    let install_vaddr =
        hybrid::resolve_dynsym_vaddr(&shim_bytes, "ah_h1_install").expect("resolve ah_h1_install");
    let install_child = loaded.base + install_vaddr;
    let arm_vaddr =
        hybrid::resolve_dynsym_vaddr(&shim_bytes, "ah_h3_arm_req").expect("resolve ah_h3_arm_req");
    let arm_child = loaded.base + arm_vaddr;
    eprintln!("ah_h1_install child=0x{install_child:x}; ah_h3_arm_req child=0x{arm_child:x}");

    // SCAN the fixture's .text for the two openat sites (A64 `movz x8,#56; svc`).
    let (text_start, text_end) = tracee_text_range(pid, &fixture).expect("fixture .text mapping");
    let image = hybrid::read_tracee_range(&session, text_start, text_end).expect("read .text");
    let sites = scan_syscall_sites_aarch64(&image, text_start);
    let openat: Vec<_> = sites.iter().filter(|s| s.nr == Some(56)).collect();
    eprintln!(
        "scan: {} total svc sites; openat(56)={:?}",
        sites.len(),
        openat.iter().map(|s| format!("0x{:x}", s.addr)).collect::<Vec<_>>(),
    );
    assert!(
        openat.len() >= 2,
        "expected >= 2 openat(56) sites (A + B), got {}",
        openat.len()
    );

    // PATCH ONLY the FIRST openat site; DELIBERATELY LEAVE THE SECOND unpatched
    // (that is the scan "miss" the backstop must catch).
    let patched_site = openat[0].addr;
    let unpatched_site = openat[1].addr;
    eprintln!(
        "patching openat @0x{patched_site:x}; LEAVING openat @0x{unpatched_site:x} UNPATCHED"
    );
    let want: Vec<(u64, i64)> = vec![(patched_site, 56)];
    let outcome = hybrid::install_patches(&session, install_child, &want).expect("install patches");
    eprintln!(
        "install: requested={:?} patched={} last_diagnostic={}",
        outcome.requested, outcome.patched, outcome.last_diagnostic
    );
    assert_eq!(
        outcome.patched, 1,
        "expected exactly ONE site patched; diagnostic={}",
        outcome.last_diagnostic
    );

    // ARM the SBI-A5b backstop in PURE IN-PROCESS mode (want_notif=false → ALL
    // non-allowlisted syscalls, including the unpatched openat, RET_TRAP →
    // SIGSYS handler). The A5a hook-pool range is auto-allowlisted so the
    // patched site's re-issue does not double-trap.
    let arm = hybrid::arm_backstop(&session, arm_child, false, None).expect("arm backstop");
    eprintln!(
        "arm: rc={} listener_fd={} last_stage={} last_errno={} shim.text=[0x{:x},0x{:x})",
        arm.rc, arm.listener_fd, arm.last_stage, arm.last_errno, arm.text_start, arm.text_end
    );
    assert_eq!(
        arm.rc, 0,
        "backstop arm failed: stage={} errno={}",
        arm.last_stage, arm.last_errno
    );
    assert!(
        arm.text_start != 0 && arm.text_end > arm.text_start,
        "backstop did not discover a shim .text range"
    );

    // DETACH — the fixture now runs patched + armed with NO tracer.
    session.detach().expect("detach");

    let code = TraceeSession::wait_child_exit(pid).ok();
    let mut captured = String::new();
    {
        let mut f = std::fs::File::from(read_fd);
        let _ = f.read_to_string(&mut captured);
    }
    eprintln!("child exit={code:?}\ncaptured child stderr:\n{captured}");

    // The PATCHED openat proceeds: its original `svc` re-issues from an
    // ALLOWLISTED shim/hook PC and runs FREE (no trap / recursion), so A opens.
    assert!(
        captured.contains("FIXTURE opened A"),
        "patched openat did not proceed (A): {captured:?}"
    );
    // The UNPATCHED openat is caught by the SIGSYS backstop and re-issued.
    assert!(
        captured.contains("backstop caught nr=56"),
        "unpatched openat was NOT caught by the seccomp backstop: {captured:?}"
    );
    assert!(
        captured.contains("FIXTURE opened B"),
        "unpatched openat did not succeed after backstop re-issue (B): {captured:?}"
    );
    assert!(
        captured.contains("FIXTURE done"),
        "fixture did not run to completion: {captured:?}"
    );
    assert_eq!(
        code,
        Some(0),
        "fixture must exit cleanly post-detach + armed: {captured:?}"
    );
}
