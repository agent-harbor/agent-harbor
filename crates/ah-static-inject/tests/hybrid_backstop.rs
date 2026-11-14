// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SBI-H3 proof — seccomp PC-range backstop catches a scan-MISSED syscall site.
//!
//! Hybrid mode's primary interception is body-patching (SBI-H1/H2). But a
//! stripped / inlined binary can hide a `0f 05` site the scan misses — that raw
//! syscall would run un-intercepted. SBI-H3 arms a **seccomp-BPF filter with a
//! PC-range allowlist**: the injected shim's own `.text` (hooks + trampolines +
//! the untraced re-issue stub) and the emitted hook-page pool are `RET_ALLOW`;
//! every OTHER syscall (a missed site, whose `syscall` is still in the TARGET's
//! `.text`) routes by nr — non-exec → `RET_TRAP` → in-process `SIGSYS` handler;
//! exec → `RET_USER_NOTIF` (proven separately, see the notif test below).
//!
//! ## In-process non-exec backstop proof
//!
//! A static-pie musl fixture issues **TWO** `openat` sites. We PATCH one (H1)
//! and DELIBERATELY LEAVE THE OTHER UNPATCHED, then arm the RET_TRAP PC-range
//! filter and DETACH. Assertions (real captured stderr, post-detach, no
//! tracer):
//!   * the PATCHED openat fires the H1 hook (`nr=257 caught`) and its original
//!     runs via the emitted allowlisted re-issue (`FIXTURE opened A`);
//!   * the UNPATCHED openat is caught by the **SIGSYS backstop**
//!     (`backstop caught nr=257`) and re-issued so it still succeeds
//!     (`FIXTURE opened B`);
//!   * the program exits 0.
//!
//! This proves the scan's misses are still caught at the kernel boundary.
//!
//! The fixture's own marker `write`s also trap the backstop (they are raw
//! syscalls in the target `.text`) — that is expected and harmless: they are
//! re-issued and succeed. The proof keys on the openat-specific markers.
//!
//! Host-gated exactly like the H1/H2 tests (needs `yama/ptrace_scope <= 1`, a
//! musl toolchain, and a kernel with seccomp filter support; skips otherwise).

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::ffi::CString;
use std::fs;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_static_inject::{TraceeSession, hybrid, notifier, scan_syscall_sites, spawn_and_inject};

fn ptrace_scope() -> i32 {
    fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope")
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .unwrap_or(0)
}

/// A musl-gcc that can produce a `-static-pie` ET_DYN, or `None`.
fn find_musl_gcc() -> Option<String> {
    if let Ok(cc) = std::env::var("MUSL_CC") {
        if Command::new(&cc).arg("--version").reliable_output().is_ok() {
            return Some(cc);
        }
    }
    for cand in ["x86_64-unknown-linux-musl-gcc", "musl-gcc"] {
        if Command::new(cand)
            .arg("--version")
            .reliable_output()
            .map(|o| o.status.success())
            .unwrap_or(false)
        {
            return Some(cand.to_string());
        }
    }
    if let Ok(rd) = glob_nix_musl_wrapper() {
        return Some(rd);
    }
    None
}

fn glob_nix_musl_wrapper() -> Result<String, ()> {
    let out = Command::new("sh")
        .arg("-c")
        .arg("ls /nix/store/*x86_64-unknown-linux-musl-gcc-wrapper*/bin/x86_64-unknown-linux-musl-gcc 2>/dev/null")
        .reliable_output()
        .map_err(|_| ())?;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let p = line.trim();
        if !p.is_empty()
            && Command::new(p)
                .arg("--version")
                .reliable_output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        {
            return Ok(p.to_string());
        }
    }
    Err(())
}

/// Build a static-pie musl fixture that issues TWO openat sites (A and B) and
/// exits 0. Distinct markers per open so the proof can tell them apart.
fn build_fixture(dir: &Path, musl: &str) -> Option<PathBuf> {
    let src = dir.join("h3_fixture.c");
    let bin = dir.join("h3_fixture");
    // Two openat stubs at distinct call sites (the scanner finds both). Each is
    // padded with >= 7 NOP bytes so the 14-byte absolute-jump patch has a
    // relocatable window (mirrors the H1 fixture).
    let source = r#"
static long stub_openat_A(long dirfd, const char *path, long flags, long mode){
  long r;
  __asm__ volatile("mov $257,%%eax\n\t syscall\n\t"
    ".byte 0x90,0x90,0x90,0x90,0x90,0x90,0x90,0x90\n\t"
    : "=a"(r) : "D"(dirfd),"S"(path),"d"(flags),"r"(mode) : "rcx","r11","memory");
  return r;
}
static long stub_openat_B(long dirfd, const char *path, long flags, long mode){
  long r;
  __asm__ volatile("mov $257,%%eax\n\t syscall\n\t"
    ".byte 0x90,0x90,0x90,0x90,0x90,0x90,0x90,0x90\n\t"
    : "=a"(r) : "D"(dirfd),"S"(path),"d"(flags),"r"(mode) : "rcx","r11","memory");
  return r;
}
static long stub_write(long fd, const char *b, long n){
  long r;
  __asm__ volatile("mov $1,%%eax\n\t syscall"
    : "=a"(r) : "D"(fd),"S"(b),"d"(n): "rcx","r11","memory");
  return r;
}
static long stub_exit(long code){
  long r;
  __asm__ volatile("mov $231,%%eax\n\t syscall"
    : "=a"(r) : "D"(code): "rcx","r11","memory");
  return r;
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
    if let Ok(out) = Command::new("readelf").arg("-l").arg(bin).reliable_output() {
        let t = String::from_utf8_lossy(&out.stdout);
        assert!(
            !t.contains("INTERP"),
            "fixture unexpectedly has PT_INTERP:\n{t}"
        );
    }
}

/// Build the H1+H3 shim `.so`: h1_installer.c + h3_backstop.c + the vendored
/// bodypatch.c + freestanding libc shims, `-nostdlib` → zero DT_NEEDED / zero
/// undefined dynsym, ET_DYN.
fn build_shim(dir: &Path) -> Option<PathBuf> {
    let csrc = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("csrc");
    let so = dir.join("libah_h1h3_shim.so");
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
        .arg(csrc.join("agentharborfs_fs_client.c"))
        .arg(csrc.join("h3_backstop.c"))
        .arg(csrc.join("stackable_linux_bodypatch.c"))
        .arg(csrc.join("h1_freestanding.c"))
        .reliable_output();
    match out {
        Ok(o) if o.status.success() => Some(so),
        Ok(o) => {
            eprintln!(
                "SKIP: H1+H3 shim build failed:\n{}",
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
    if let Ok(out) = Command::new("readelf").arg("-d").arg(so).reliable_output() {
        let t = String::from_utf8_lossy(&out.stdout);
        assert!(!t.contains("(NEEDED)"), "shim has DT_NEEDED:\n{t}");
    }
    if let Ok(out) = Command::new("readelf").arg("--dyn-syms").arg(so).reliable_output() {
        let t = String::from_utf8_lossy(&out.stdout);
        let undef: Vec<&str> = t
            .lines()
            .filter(|l| l.contains(" UND ") && !l.trim_end().ends_with(" UND"))
            .collect();
        assert!(
            undef.is_empty(),
            "shim has undefined dynsyms:\n{}",
            undef.join("\n")
        );
    }
    eprintln!("H1+H3 shim confirmed zero-DT_NEEDED / zero-undefined-dynsym");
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
fn h3_seccomp_backstop_catches_unpatched_openat_in_process() {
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

    // SCAN the fixture's .text for the two openat sites.
    let (text_start, text_end) = tracee_text_range(pid, &fixture).expect("fixture .text mapping");
    let image = hybrid::read_tracee_range(&session, text_start, text_end).expect("read .text");
    let sites = scan_syscall_sites(&image, text_start);
    let openat: Vec<_> = sites.iter().filter(|s| s.nr == Some(257)).collect();
    eprintln!(
        "scan: {} total 0f 05 sites; openat(257)={:?}",
        sites.len(),
        openat.iter().map(|s| format!("0x{:x}", s.addr)).collect::<Vec<_>>(),
    );
    assert!(
        openat.len() >= 2,
        "expected >= 2 openat(257) sites (A + B), got {}",
        openat.len()
    );

    // PATCH ONLY the FIRST openat site; DELIBERATELY LEAVE THE SECOND unpatched
    // (that is the scan "miss" the backstop must catch).
    let patched_site = openat[0].addr;
    let unpatched_site = openat[1].addr;
    eprintln!(
        "patching openat @0x{patched_site:x}; LEAVING openat @0x{unpatched_site:x} UNPATCHED"
    );
    let want: Vec<(u64, i64)> = vec![(patched_site, 257)];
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

    // ARM the SBI-H3 backstop in PURE IN-PROCESS mode (want_notif=false → ALL
    // non-allowlisted syscalls, including the unpatched openat, RET_TRAP →
    // SIGSYS handler). The H1 hook-pool range is auto-allowlisted so the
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

    // The PATCHED openat fires the H1 hook log and its original runs (A opened).
    assert!(
        captured.contains("nr=257 caught"),
        "patched openat H1 hook did not fire: {captured:?}"
    );
    assert!(
        captured.contains("FIXTURE opened A"),
        "patched openat did not proceed (A): {captured:?}"
    );
    // The UNPATCHED openat is caught by the SIGSYS backstop and re-issued.
    assert!(
        captured.contains("backstop caught nr=257"),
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

/// SBI-H4c blocker-2 arm-only probe on REAL grok: follow to the terminal static
/// grok, inject the hybrid shim, ARM the seccomp backstop (USER_NOTIF, the
/// production path), DETACH, and let grok run to `--version` exit. Before the
/// H4c backstop fix this exits 139 (SIGSEGV); after, it must exit cleanly (grok
/// prints its version and exits 0-ish, no signal). Diagnostic-only: gated on
/// `AH_GROK_BIN` + ptrace_scope <= 1.
#[test]
fn grok_real_binary_arm_only_backstop_does_not_crash() {
    if ptrace_scope() >= 2 {
        eprintln!("SKIP: kernel.yama.ptrace_scope >= 2; needs <= 1.");
        return;
    }
    let launcher: Option<PathBuf> =
        std::env::var("AH_GROK_BIN").ok().map(PathBuf::from).filter(|p| p.exists());
    let launcher = match launcher {
        Some(p) => p,
        None => {
            eprintln!("SKIP: set AH_GROK_BIN to the terminal static grok to run this probe.");
            return;
        }
    };
    let terminal = ah_static_inject::resolve_terminal_elf(&launcher);
    if !ah_static_inject::is_ld_preload_immune(&terminal) {
        eprintln!("SKIP: resolved grok terminal is not static-pie.");
        return;
    }

    // Run grok --version so it exits quickly on its own.
    let argv = vec![
        CString::new(launcher.to_str().unwrap()).unwrap(),
        CString::new("--version").unwrap(),
    ];
    let envp: Vec<CString> = std::env::vars()
        .map(|(k, v)| CString::new(format!("{k}={v}")).unwrap())
        .collect();

    let followed =
        match ah_static_inject::spawn_and_follow_to_terminal_exec(&launcher, &argv, &envp, 32) {
            Ok(f) => f,
            Err(e) if e.is_permission_denied() => {
                eprintln!("SKIP: ptrace denied: {e}");
                return;
            }
            Err(e) => {
                eprintln!("SKIP: could not follow grok to terminal: {e}");
                return;
            }
        };
    let pid = followed.global_pid;
    let wait_pid = followed.root_child_pid;
    let mut session = followed.session;

    let shim = PathBuf::from(env!("AH_HYBRID_SHIM_SO"));
    if !shim.is_file() {
        eprintln!("SKIP: hybrid shim not built.");
        return;
    }
    let loaded = ah_static_inject::inject_runtime(&mut session, &shim).expect("inject");
    let shim_bytes = fs::read(&shim).expect("read shim");
    let arm_vaddr =
        hybrid::resolve_dynsym_vaddr(&shim_bytes, "ah_h3_arm_req").expect("resolve arm");
    let arm_child = loaded.base + arm_vaddr;

    // Bind a notifier so the USER_NOTIF SCM_RIGHTS handoff has a peer.
    let dir = tempfile::tempdir().expect("tempdir");
    let sock = dir.path().join("h4c_arm.sock");
    let listener = notifier::bind(&sock).expect("bind notifier");
    // This probe waits on `wait_pid` itself → reap_exit=false (arm-only; no
    // missed exec, so the notifier never SEIZEs and never races the wait).
    let nh = notifier::spawn_missed_exec_notifier_ex(listener, pid, false);

    let arm = hybrid::arm_backstop(&session, arm_child, true, sock.to_str()).expect("arm backstop");
    eprintln!(
        "arm: rc={} listener_fd={} send_rc={} last_stage={} last_errno={} shim.text=[0x{:x},0x{:x})",
        arm.rc,
        arm.listener_fd,
        arm.send_rc,
        arm.last_stage,
        arm.last_errno,
        arm.text_start,
        arm.text_end
    );
    assert_eq!(
        arm.rc, 0,
        "arm failed: stage={} errno={}",
        arm.last_stage, arm.last_errno
    );

    session.detach().expect("detach");
    let code = TraceeSession::wait_child_exit(wait_pid);
    let _ = nh.join();
    eprintln!("grok --version armed-run wait result = {code:?}");
    // Under bwrap the monitor propagates the terminal grok's status; a SIGSEGV
    // in grok surfaces either as the monitor being Signaled or exiting 139.
    match code {
        Ok(c) => assert!(
            c != 139 && c != 134,
            "grok exited {c} (crash-derived) with the backstop armed"
        ),
        Err(e) => panic!("grok did not exit cleanly with the backstop armed: {e}"),
    }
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
    if let Ok(o) = Command::new("sh").arg("-c").arg("command -v echo").reliable_output() {
        let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if !p.is_empty() && Path::new(&p).exists() {
            return p;
        }
    }
    "/bin/echo".to_string()
}

/// Build a static-pie musl fixture whose `main` issues a single `execve` site
/// (of `echo EXECED`) that we leave UNPATCHED — the seccomp USER_NOTIF backstop
/// must observe it.
fn build_exec_fixture(dir: &Path, musl: &str, echo: &str) -> Option<PathBuf> {
    let src = dir.join("h3_exec_fixture.c");
    let bin = dir.join("h3_exec_fixture");
    let source = format!(
        r#"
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
  stub_write(2, "FIXTURE pre-exec\n", 17);
  char *argv[] = {{(char*)"echo", (char*)"EXECED", 0}};
  char *envp[] = {{0}};
  stub_execve("{echo}", argv, envp);
  stub_write(2, "FIXTURE post-execve\n", 20);
  return 0;
}}
"#
    );
    fs::write(&src, source).expect("write exec fixture source");
    let out = Command::new(musl)
        .args(["-static-pie", "-fPIE", "-O0", "-fno-stack-protector", "-o"])
        .arg(&bin)
        .arg(&src)
        .reliable_output();
    match out {
        Ok(o) if o.status.success() => Some(bin),
        Ok(o) => {
            eprintln!(
                "SKIP: exec fixture build failed:\n{}",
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

/// SBI-H3 — USER_NOTIF exec backstop proof.
///
/// A static-pie musl fixture with an execve site LEFT UNPATCHED; the backstop is
/// armed with `SECCOMP_FILTER_FLAG_NEW_LISTENER` (execve → RET_USER_NOTIF), and
/// the listener fd is exported (via `SCM_RIGHTS`) to a Rust notifier. After
/// DETACH, the fixture hits the unpatched execve; the kernel routes it to
/// USER_NOTIF and BLOCKS until the notifier services it. We assert the notifier
/// OBSERVES the missed execve at the kernel boundary (`nr == 59`), then respond
/// CONTINUE so the exec proceeds — proving the exec tail is backstopped even
/// though an in-process handler could not survive the exec.
#[test]
fn h3_user_notif_backstop_observes_unpatched_execve() {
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
    let fixture = match build_exec_fixture(dir.path(), &musl, &echo) {
        Some(f) => f,
        None => return,
    };
    assert_static_pie(&fixture);

    let shim = match build_shim(dir.path()) {
        Some(s) => s,
        None => return,
    };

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

    let shim_bytes = fs::read(&shim).expect("read shim bytes");
    let arm_vaddr =
        hybrid::resolve_dynsym_vaddr(&shim_bytes, "ah_h3_arm_req").expect("resolve ah_h3_arm_req");
    let arm_child = loaded.base + arm_vaddr;

    // We do NOT patch the execve site — it is the deliberate scan "miss" the
    // USER_NOTIF backstop must catch. (No install_patches call; the hook pool
    // is empty, which is fine — arm auto-discovers it as absent.)

    // Set up the notifier socket + a thread that (1) receives the exported
    // listener fd, then (2) blocks on NOTIF_RECV until the missed execve fires
    // post-detach, records its nr, and responds CONTINUE.
    let sock_path = dir.path().join("h3_notify.sock");
    let listener = notifier::bind(&sock_path).expect("bind notifier socket");

    let (tx, rx) = std::sync::mpsc::channel::<i32>();
    let notifier_thread = std::thread::spawn(move || {
        use std::os::fd::AsRawFd;
        // 1. Receive the seccomp listener fd from the shim (sent during arm).
        let listener_fd = match notifier::receive_listener_fd(&listener) {
            Ok(fd) => fd,
            Err(e) => {
                eprintln!("notifier: receive_listener_fd failed: {e}");
                let _ = tx.send(-1);
                return;
            }
        };
        eprintln!(
            "notifier: received seccomp listener fd = {}",
            listener_fd.as_raw_fd()
        );
        // 2. Block until the missed EXECVE fires (post-detach), observe it. The
        //    production filter now routes the H5 non-exec set (write/close/…) to
        //    USER_NOTIF too, so the fixture's pre-exec marker `write` notifies
        //    FIRST — skip non-exec notifications (respond CONTINUE so they run)
        //    until the execve arrives.
        loop {
            match notifier::recv_one(listener_fd.as_raw_fd()) {
                Ok(obs) => {
                    eprintln!(
                        "notifier: OBSERVED missed syscall nr={} pid={} id={}",
                        obs.nr, obs.pid, obs.id
                    );
                    if obs.nr == 59 || obs.nr == 322 {
                        let _ = tx.send(obs.nr);
                        // Respond CONTINUE so the kernel runs the original exec.
                        if let Err(e) = notifier::respond_continue(listener_fd.as_raw_fd(), obs.id)
                        {
                            eprintln!("notifier: respond_continue failed: {e}");
                        }
                        break;
                    }
                    // Non-exec miss (a marker write/etc.) — let it run and keep
                    // waiting for the execve.
                    if let Err(e) = notifier::respond_continue(listener_fd.as_raw_fd(), obs.id) {
                        eprintln!("notifier: respond_continue (non-exec) failed: {e}");
                        let _ = tx.send(-1);
                        break;
                    }
                }
                Err(e) => {
                    eprintln!("notifier: recv_one failed: {e}");
                    let _ = tx.send(-1);
                    break;
                }
            }
        }
    });

    // ARM with USER_NOTIF + export the listener fd to the notifier socket. The
    // shim connects to the socket and sends the fd during this call.
    let arm = hybrid::arm_backstop(&session, arm_child, true, Some(sock_path.to_str().unwrap()))
        .expect("arm backstop (notif)");
    eprintln!(
        "arm(notif): rc={} listener_fd={} send_rc={} last_stage={} last_errno={}",
        arm.rc, arm.listener_fd, arm.send_rc, arm.last_stage, arm.last_errno
    );
    assert_eq!(
        arm.rc, 0,
        "USER_NOTIF backstop arm failed: stage={} errno={}",
        arm.last_stage, arm.last_errno
    );
    assert!(
        arm.listener_fd >= 0,
        "arm with NEW_LISTENER did not return a valid listener fd"
    );
    assert_eq!(
        arm.send_rc, 0,
        "listener fd was not exported to the notifier via SCM_RIGHTS"
    );

    // DETACH — the fixture runs, hits the unpatched execve → USER_NOTIF blocks
    // until the notifier responds.
    session.detach().expect("detach");

    // The notifier must observe the missed execve (nr == 59).
    let observed_nr = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("notifier did not observe the missed execve within 10s");
    assert_eq!(
        observed_nr, 59,
        "notifier observed the wrong syscall nr (expected execve=59)"
    );

    let code = TraceeSession::wait_child_exit(pid).ok();
    let _ = notifier_thread.join();

    let mut captured = String::new();
    {
        let mut f = std::fs::File::from(read_fd);
        let _ = f.read_to_string(&mut captured);
    }
    eprintln!("child exit={code:?}\ncaptured child stderr:\n{captured}");

    // The load-bearing proof: the notifier OBSERVED the missed execve at the
    // kernel boundary (asserted above). The fixture reached the exec point.
    assert!(
        captured.contains("FIXTURE pre-exec"),
        "fixture did not reach the exec site: {captured:?}"
    );
    // After CONTINUE the real `echo EXECED` runs (stdout, not on this fd-2
    // pipe); the fixture must NOT fall through to post-execve (exec succeeded).
    assert!(
        !captured.contains("FIXTURE post-execve"),
        "execve unexpectedly returned (should have exec'd echo): {captured:?}"
    );
}

// ===========================================================================
// SBI-F3 — the notifier REWRITES a missed (unpatched) execve to the Route form.
// ===========================================================================

/// A stub `ah` that prints `ROUTED <all-args>` to stdout so the test can assert
/// the F3 Route rewrite happened without a real recorder daemon.
fn write_stub_ah(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let ah = dir.join("stub-ah");
    fs::write(
        &ah,
        "#!/bin/sh\nprintf 'ROUTED'\nfor a in \"$@\"; do printf ' %s' \"$a\"; done\nprintf '\\n'\n",
    )
    .expect("write stub ah");
    let mut perm = fs::metadata(&ah).unwrap().permissions();
    perm.set_mode(0o755);
    fs::set_permissions(&ah, perm).unwrap();
    ah
}

/// Mock `AllowlistMatchConsume` server: answers `route=true` for EVERY request
/// (the F3 fixture issues exactly the one command we want routed), over the
/// canonical `ah-command-trace-proto` SSZ wire.
fn spawn_mock_allowlist_always_route(dir: &Path) -> (PathBuf, std::thread::JoinHandle<()>) {
    use std::io::Write as _;
    use std::os::unix::net::UnixListener;
    let sock = dir.join("allow.sock");
    let listener = UnixListener::bind(&sock).expect("bind allowlist sock");
    let handle = std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut stream) = conn else { break };
            let mut lenb = [0u8; 4];
            if std::io::Read::read_exact(&mut stream, &mut lenb).is_err() {
                continue;
            }
            let len = u32::from_le_bytes(lenb) as usize;
            let mut body = vec![0u8; len];
            if std::io::Read::read_exact(&mut stream, &mut body).is_err() {
                continue;
            }
            let resp = ah_command_trace_proto::Response::AllowlistMatchConsume(
                ah_command_trace_proto::AllowlistMatchConsumeResponse { route: true },
            );
            let bytes = ah_command_trace_proto::encode_ssz(&resp);
            let rl = u32::try_from(bytes.len()).unwrap().to_le_bytes();
            let _ = stream.write_all(&rl);
            let _ = stream.write_all(&bytes);
            let _ = stream.flush();
        }
    });
    (sock, handle)
}

/// Build a static-pie musl exec fixture whose execve carries an envp with the
/// AH_CMDTRACE_* routing config baked in (non-exec syscalls carry no envp; the
/// notifier reads the routing vars from the exec's OWN envp).
fn build_exec_fixture_with_env(
    dir: &Path,
    musl: &str,
    echo: &str,
    env_pairs: &[(&str, &str)],
) -> Option<PathBuf> {
    let src = dir.join("h3_exec_env_fixture.c");
    let bin = dir.join("h3_exec_env_fixture");
    let env_inits: String =
        env_pairs.iter().map(|(k, v)| format!("(char*)\"{k}={v}\", ")).collect();
    let source = format!(
        r#"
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
  stub_write(2, "FIXTURE pre-exec\n", 17);
  char *argv[] = {{(char*)"echo", (char*)"EXECED", 0}};
  char *envp[] = {{ {env_inits} 0 }};
  stub_execve("{echo}", argv, envp);
  stub_write(2, "FIXTURE post-execve\n", 20);
  return 0;
}}
"#
    );
    fs::write(&src, source).expect("write exec-env fixture source");
    let out = Command::new(musl)
        .args(["-static-pie", "-fPIE", "-O0", "-fno-stack-protector", "-o"])
        .arg(&bin)
        .arg(&src)
        .reliable_output();
    match out {
        Ok(o) if o.status.success() => Some(bin),
        Ok(o) => {
            eprintln!(
                "SKIP: exec-env fixture build failed:\n{}",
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

/// SBI-F3 — the notifier REWRITES a missed (deliberately unpatched) execve.
///
/// A static-pie musl fixture execs `<echo> EXECED` with an envp carrying the
/// routing config. We DO NOT patch the execve site (the scan "miss"); the
/// backstop routes it to USER_NOTIF. The external notifier services it: it
/// renders the command, the mock allowlist answers route=true, and it
/// ptrace-rewrites the blocked execve into the Route form
/// `<stub-ah> agent record --passthrough … -- <echo> EXECED`, then CONTINUEs.
/// Assertions: the STUB AH ran (`ROUTED …`, carrying the original argv after
/// `--`), the literal `echo EXECED` did NOT run as itself, and the fixture did
/// not fall through to post-execve.
#[test]
fn h3_user_notif_backstop_rewrites_unpatched_execve() {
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
    let stub_ah = write_stub_ah(dir.path());
    let (allow_sock, _srv) = spawn_mock_allowlist_always_route(dir.path());
    let sess_sock = dir.path().join("sess.sock");

    let env_pairs = vec![
        ("AH_CMDTRACE_ALLOWLIST_SOCKET", allow_sock.to_str().unwrap()),
        ("AH_CMDTRACE_SESSION_SOCKET", sess_sock.to_str().unwrap()),
        ("AH_CMDTRACE_AH_PATH", stub_ah.to_str().unwrap()),
    ];
    let fixture = match build_exec_fixture_with_env(dir.path(), &musl, &echo, &env_pairs) {
        Some(f) => f,
        None => return,
    };
    assert_static_pie(&fixture);

    let shim = match build_shim(dir.path()) {
        Some(s) => s,
        None => return,
    };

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
    let pid = session.pid();
    // Route the fixture's stdout to the same capture pipe (spawn_and_inject only
    // dup'd fd 2): dup2(2,1) in the tracee so the stub-ah's `ROUTED` is captured.
    session
        .inject_syscall_checked(33, [2, 1, 0, 0, 0, 0])
        .expect("dup2(2,1) in tracee");
    drop(write_fd);

    let shim_bytes = fs::read(&shim).expect("read shim bytes");
    let arm_vaddr =
        hybrid::resolve_dynsym_vaddr(&shim_bytes, "ah_h3_arm_req").expect("resolve ah_h3_arm_req");
    let arm_child = loaded.base + arm_vaddr;

    // Deliberately DO NOT patch the execve site — it is the scan "miss".

    // Bind the notifier + spawn the full missed-exec notifier (it performs the
    // ptrace rewrite). agent_pid = pid.
    let sock_path = dir.path().join("h3_notify.sock");
    let listener = notifier::bind(&sock_path).expect("bind notifier socket");
    let nh = notifier::spawn_missed_exec_notifier(listener, pid);

    let arm = hybrid::arm_backstop(&session, arm_child, true, Some(sock_path.to_str().unwrap()))
        .expect("arm backstop (notif)");
    eprintln!(
        "arm(notif): rc={} listener_fd={} send_rc={} last_stage={} last_errno={}",
        arm.rc, arm.listener_fd, arm.send_rc, arm.last_stage, arm.last_errno
    );
    assert_eq!(arm.rc, 0, "USER_NOTIF backstop arm failed");
    assert_eq!(
        arm.send_rc, 0,
        "listener fd was not exported via SCM_RIGHTS"
    );
    // Publish the shim .text bounds so the notifier can find an allowlisted
    // syscall gadget to run the rewritten exec un-filtered.
    nh.set_shim_text(arm.text_start, arm.text_end);

    session.detach().expect("detach");
    // The notifier OWNS the wait (reap_exit=true) so its per-syscall PTRACE_SEIZE
    // stops do not race a second waiter — get the exit code from its stats.
    let stats = nh.join();
    let code = stats.exit_code;

    let mut captured = String::new();
    {
        let mut f = std::fs::File::from(read_fd);
        let _ = f.read_to_string(&mut captured);
    }
    eprintln!("child exit={code:?} notifier stats={stats:?}\ncaptured child output:\n{captured}");

    assert!(
        captured.contains("FIXTURE pre-exec"),
        "fixture did not reach the exec site: {captured:?}"
    );
    // The notifier rewrote the missed exec → the STUB AH ran.
    assert!(
        captured.contains("ROUTED"),
        "notifier did not rewrite the missed exec to the Route form (no ROUTED): {captured:?}"
    );
    assert!(
        captured.contains("agent record --passthrough"),
        "Route argv should carry `agent record --passthrough`: {captured:?}"
    );
    // The original argv is preserved after `--`.
    assert!(
        captured.contains("-- ") && captured.contains(&echo),
        "Route should preserve the original program after `--`: {captured:?}"
    );
    // The literal echo did NOT run as itself (it was rewritten). `echo EXECED`
    // would print a bare `EXECED` line; the routed form prints it only as an
    // argv token AFTER `ROUTED`. So there must be no bare EXECED without ROUTED.
    assert!(
        !captured.lines().any(|l| l.trim() == "EXECED"),
        "the original `echo EXECED` must NOT have run as itself: {captured:?}"
    );
    assert!(
        !captured.contains("FIXTURE post-execve"),
        "execve unexpectedly returned (should have exec'd the route): {captured:?}"
    );
    assert_eq!(
        stats.routed, 1,
        "notifier should report exactly one routed miss"
    );
}

// ===========================================================================
// SBI-F2 — the notifier REDIRECTS a missed (unpatched) openat under the
// interpose prefix so the bytes land OUTSIDE the original prefix path.
// ===========================================================================

/// Build a static-pie musl fixture that openat(O_WRONLY|O_CREAT|O_TRUNC)s
/// `<target>`, writes `HELLO`, closes, exits 0. The path is baked in so the
/// notifier's prefix check + redirect can act on it.
fn build_openat_fixture(dir: &Path, musl: &str, target: &str) -> Option<PathBuf> {
    let src = dir.join("f2_openat_fixture.c");
    let bin = dir.join("f2_openat_fixture");
    // O_WRONLY|O_CREAT|O_TRUNC = 0x1 | 0x40 | 0x200 = 0x241; mode 0644.
    let source = format!(
        r#"
static long stub_openat(long dirfd, const char *path, long flags, long mode){{
  long r;
  register long r10 __asm__("r10") = mode;   /* openat mode is r10 */
  __asm__ volatile("mov $257,%%eax\n\t syscall\n\t"
    ".byte 0x90,0x90,0x90,0x90,0x90,0x90,0x90,0x90\n\t"
    : "=a"(r) : "D"(dirfd),"S"(path),"d"(flags),"r"(r10) : "rcx","r11","memory");
  return r;
}}
static long stub_write(long fd, const char *b, long n){{
  long r;
  __asm__ volatile("mov $1,%%eax\n\t syscall\n\t"
    ".byte 0x90,0x90,0x90,0x90,0x90,0x90,0x90,0x90\n\t"
    : "=a"(r) : "D"(fd),"S"(b),"d"(n): "rcx","r11","memory");
  return r;
}}
static long stub_close(long fd){{
  long r;
  __asm__ volatile("mov $3,%%eax\n\t syscall\n\t"
    ".byte 0x90,0x90,0x90,0x90,0x90,0x90,0x90,0x90\n\t"
    : "=a"(r) : "D"(fd): "rcx","r11","memory");
  return r;
}}
static long stub_exit(long code){{
  long r;
  __asm__ volatile("mov $231,%%eax\n\t syscall"
    : "=a"(r) : "D"(code): "rcx","r11","memory");
  return r;
}}
int main(void){{
  stub_write(2, "FIXTURE start\n", 14);
  long fd = stub_openat(-100, "{target}", 0x241, 0644);
  if (fd < 0) {{ stub_write(2, "FIXTURE openfail\n", 17); stub_exit(1); }}
  stub_write((long)fd, "HELLO", 5);
  stub_close(fd);
  stub_write(2, "FIXTURE wrote\n", 14);
  stub_exit(0);
  return 0;
}}
"#
    );
    fs::write(&src, source).expect("write openat fixture source");
    let out = Command::new(musl)
        .args(["-static-pie", "-fPIE", "-O0", "-fno-stack-protector", "-o"])
        .arg(&bin)
        .arg(&src)
        .reliable_output();
    match out {
        Ok(o) if o.status.success() => Some(bin),
        Ok(o) => {
            eprintln!(
                "SKIP: openat fixture build failed:\n{}",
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

/// SBI-F2 — the notifier REDIRECTS a missed (deliberately unpatched) openat.
///
/// The fixture opens `<prefix>/data.txt` (write intent) under the configured
/// interpose PREFIX and writes `HELLO`. We DO NOT patch the openat site (the
/// scan "miss"); the backstop routes openat (and the following write/close) to
/// USER_NOTIF. The notifier applies the F2 policy: openat under the prefix is
/// ptrace-REDIRECTED to `<prefix>.ah-interpose/data.txt` (the redirect target),
/// so the bytes land THERE and NOT at the original prefix path. write/close are
/// observed + continued (documented deferral) — since they act on the already
/// redirected fd, the bytes still reach the redirect target.
///
/// Assertions: the redirect-target file exists with `HELLO`; the original
/// prefix path does NOT exist; the notifier reports a redirect; exit 0.
#[test]
fn f2_user_notif_backstop_redirects_unpatched_openat() {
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

    let dir = tempfile::tempdir().expect("tempdir");
    // Interpose prefix + redirect target dirs (must exist for the open to land).
    let prefix = dir.path().join("ws");
    let redir = dir.path().join("ws.ah-interpose");
    fs::create_dir_all(&prefix).unwrap();
    fs::create_dir_all(&redir).unwrap();
    let orig_path = prefix.join("data.txt");
    let redir_path = redir.join("data.txt");

    let fixture = match build_openat_fixture(dir.path(), &musl, orig_path.to_str().unwrap()) {
        Some(f) => f,
        None => return,
    };
    assert_static_pie(&fixture);

    let shim = match build_shim(dir.path()) {
        Some(s) => s,
        None => return,
    };

    let (read_fd, write_fd) = pipe();
    let argv = vec![CString::new(fixture.to_str().unwrap()).unwrap()];
    // The fixture's OWN environ must carry the interpose config: the notifier
    // reads /proc/<pid>/environ for the prefix/socket. A dummy socket suffices
    // (the redirect is a path rewrite, not a socket forward, in this proof).
    let envp: Vec<CString> = vec![
        CString::new(format!(
            "AH_H5_FS_INTERPOSE_PREFIX={}",
            prefix.to_str().unwrap()
        ))
        .unwrap(),
        CString::new("AH_H5_FS_INTERPOSE_SOCKET=/tmp/f2-unused.sock").unwrap(),
        CString::new(format!(
            "AH_H5_FS_INTERPOSE_REDIR={}",
            redir.to_str().unwrap()
        ))
        .unwrap(),
    ];

    let (session, loaded) =
        match spawn_and_inject(&fixture, &argv, &envp, &shim, Some(write_fd.as_raw_fd())) {
            Ok(pair) => pair,
            Err(e) if e.is_permission_denied() => {
                eprintln!("SKIP: ptrace injection denied on this host: {e}");
                return;
            }
            Err(e) => panic!("spawn_and_inject failed: {e}"),
        };
    let pid = session.pid();
    drop(write_fd);

    let shim_bytes = fs::read(&shim).expect("read shim bytes");
    let arm_vaddr =
        hybrid::resolve_dynsym_vaddr(&shim_bytes, "ah_h3_arm_req").expect("resolve ah_h3_arm_req");
    let arm_child = loaded.base + arm_vaddr;

    // Deliberately DO NOT patch the openat site — the scan "miss".

    let sock_path = dir.path().join("f2_notify.sock");
    let listener = notifier::bind(&sock_path).expect("bind notifier socket");
    let nh = notifier::spawn_missed_exec_notifier(listener, pid);

    let arm = hybrid::arm_backstop(&session, arm_child, true, Some(sock_path.to_str().unwrap()))
        .expect("arm backstop (notif)");
    assert_eq!(arm.rc, 0, "USER_NOTIF backstop arm failed");
    assert_eq!(
        arm.send_rc, 0,
        "listener fd was not exported via SCM_RIGHTS"
    );
    // Publish the shim .text bounds so the notifier can find the allowlisted
    // `syscall;ret` gadget to run the redirected openat + write/close.
    nh.set_shim_text(arm.text_start, arm.text_end);

    session.detach().expect("detach");
    // Notifier owns the wait (reap_exit=true) — no second waiter to race its
    // per-syscall PTRACE_SEIZE stops.
    let stats = nh.join();
    let code = stats.exit_code;

    let mut captured = String::new();
    {
        let mut f = std::fs::File::from(read_fd);
        let _ = f.read_to_string(&mut captured);
    }
    eprintln!("child exit={code:?} notifier stats={stats:?}\ncaptured child stderr:\n{captured}");

    // The notifier creates the redirect file with the tracee's requested mode
    // (which the raw-asm fixture may leave sparse); ensure it is readable for the
    // content assertion regardless.
    if redir_path.exists() {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&redir_path, fs::Permissions::from_mode(0o644));
    }

    assert!(
        captured.contains("FIXTURE wrote"),
        "fixture did not complete the write path: {captured:?}"
    );
    // The bytes landed at the REDIRECT target, not the original prefix path.
    let redir_contents = fs::read_to_string(&redir_path).ok();
    assert_eq!(
        redir_contents.as_deref(),
        Some("HELLO"),
        "redirect target {redir_path:?} should contain HELLO (notifier redirect); got {redir_contents:?}"
    );
    assert!(
        !orig_path.exists(),
        "original prefix path {orig_path:?} must NOT exist (the open was redirected)"
    );
    assert!(
        stats.routed >= 1,
        "notifier should report the openat redirect"
    );
    assert_eq!(code, Some(0), "fixture must exit cleanly: {captured:?}");
}
