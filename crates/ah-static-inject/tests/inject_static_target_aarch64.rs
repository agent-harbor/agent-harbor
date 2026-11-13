// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:ignore aarch svc brk adr adrp getregset setregset regset iovec prstatus
// cspell:ignore pstate nostdlib execve readelf tempdir errno

//! SBI-A2 proof (aarch64): the aarch64 sibling of `inject_static_target.rs`.
//! Build a real statically-linked (no PT_INTERP) aarch64 target, drive it under
//! the ptrace suspended-start driver, and exercise every register / syscall /
//! trap primitive that differs from x86_64:
//!
//!   1. `spawn_suspended` reaches the post-exec stop;
//!   2. GETREGSET round-trip (read pc/sp; `set_regs` then `get_regs` agrees);
//!   3. `inject_syscall` an `mmap` (via `mmap_scratch`) returns a non-negative,
//!      page-aligned address (not an errno);
//!   4. `run_blob_with_trap` runs a hand-assembled A64 blob that does
//!      `write(2, msg, len)` via `svc #0` then `ret`, landing on a planted
//!      `brk #0` trap — assert the captured stderr contains the marker and the
//!      injected `write` returned 14, then detach and confirm the child resumes
//!      and exits 0.
//!
//! This test needs ptrace permission. `ah` is the *parent* of the tracee
//! (fork + `PTRACE_TRACEME`), allowed even under `yama/ptrace_scope=1`. If
//! `ptrace_scope >= 2` or the driver reports a loud permission denial, we skip.

#![cfg(all(target_os = "linux", target_arch = "aarch64"))]
// reason: this host-gated integration test intentionally uses eprintln! to
// emit skip reasons and the captured child stderr so the SBI-A2 injection
// proof is visible in `cargo test -- --nocapture` output.
#![allow(clippy::disallowed_methods)]

use std::ffi::CString;
use std::fs;
use std::io::Read;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_static_inject::{PROT_EXEC, PROT_READ, PROT_WRITE, TraceeSession};

/// The hand-assembled position-independent A64 blob (assembled with the VM's
/// `gcc`/`objcopy`; see the test doc):
///
/// ```text
///   mov  x0, #2          ; fd = 2 (stderr)
///   adr  x1, msg         ; buf = &msg (PC-relative, within blob, no reloc)
///   mov  x2, #14         ; len
///   mov  x8, #64         ; SYS_write (aarch64)
///   svc  #0
///   ret                  ; branch to x30 (the planted brk trap)
/// msg: "SBI inject ok\n" ; 14 bytes at blob offset 0x18
/// ```
///
/// Fully position-independent: the only memory reference is the PC-relative
/// `adr`.
const INJECT_BLOB: &[u8] = &[
    0x40, 0x00, 0x80, 0xd2, // mov  x0, #2
    0xa1, 0x00, 0x00, 0x10, // adr  x1, msg  (+20)
    0xc2, 0x01, 0x80, 0xd2, // mov  x2, #14
    0x08, 0x08, 0x80, 0xd2, // mov  x8, #64  (SYS_write)
    0x01, 0x00, 0x00, 0xd4, // svc  #0
    0xc0, 0x03, 0x5f, 0xd6, // ret
    // "SBI inject ok\n"
    0x53, 0x42, 0x49, 0x20, 0x69, 0x6e, 0x6a, 0x65, 0x63, 0x74, 0x20, 0x6f, 0x6b, 0x0a,
];

const MARKER: &str = "SBI inject ok";

/// Freestanding, statically-linked aarch64 target that needs no libc: a
/// hand-rolled `_start` that loops, writes "target ran\n" to fd 2 via a raw
/// `svc #0`, then `exit(0)`. Built `-nostdlib -static -no-pie` so it is a real
/// static ELF with no PT_INTERP — the exact class LD_PRELOAD cannot touch.
const TARGET_SRC: &str = r#"
static long sys_write(long fd, const char *buf, long n){
  register long x8 __asm__("x8") = 64;      /* SYS_write */
  register long x0 __asm__("x0") = fd;
  register long x1 __asm__("x1") = (long)buf;
  register long x2 __asm__("x2") = n;
  __asm__ volatile("svc #0":"+r"(x0):"r"(x8),"r"(x1),"r"(x2):"memory");
  return x0;
}
static void sys_exit(int code){
  register long x8 __asm__("x8") = 93;       /* SYS_exit */
  register long x0 __asm__("x0") = code;
  __asm__ volatile("svc #0"::"r"(x8),"r"(x0):"memory");
  __builtin_unreachable();
}
void _start(void){
  volatile long acc = 0;
  for(long i=0;i<1000;i++) acc += i;
  const char msg[] = "target ran\n";
  sys_write(2, msg, sizeof(msg)-1);
  sys_exit(0);
}
"#;

fn ptrace_scope() -> i32 {
    fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope")
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .unwrap_or(0)
}

/// Build the static target; returns its path, or `None` (with a printed
/// skip reason) if no usable C compiler is available.
fn build_static_target(dir: &Path) -> Option<PathBuf> {
    use ah_process_output::ReliableOutput;
    let src = dir.join("sbi_target_aarch64.c");
    let bin = dir.join("sbi_target_aarch64");
    fs::write(&src, TARGET_SRC).expect("write target source");

    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let out = Command::new(&cc)
        .args([
            "-static",
            "-nostdlib",
            "-no-pie",
            "-fno-stack-protector",
            "-O0",
            "-o",
        ])
        .arg(&bin)
        .arg(&src)
        .reliable_output();

    match out {
        Ok(o) if o.status.success() => Some(bin),
        Ok(o) => {
            eprintln!(
                "SKIP: could not build static target with {cc}: {}",
                String::from_utf8_lossy(&o.stderr)
            );
            None
        }
        Err(e) => {
            eprintln!("SKIP: C compiler {cc} not runnable: {e}");
            None
        }
    }
}

/// Confirm via `readelf`/`file` that the built target is really static with no
/// PT_INTERP. Best-effort: only asserts when the tool is available.
fn assert_no_pt_interp(bin: &Path) {
    use ah_process_output::ReliableOutput;
    if let Ok(out) = Command::new("readelf").arg("-l").arg(bin).reliable_output() {
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            !text.contains("INTERP") && !text.to_lowercase().contains("interpreter"),
            "target unexpectedly has a PT_INTERP (dynamic); readelf -l said:\n{text}"
        );
        eprintln!("target has NO PT_INTERP (confirmed via readelf -l)");
    }
    if let Ok(out) = Command::new("file").arg(bin).reliable_output() {
        let text = String::from_utf8_lossy(&out.stdout);
        eprintln!("file: {}", text.trim());
        assert!(
            text.contains("statically linked") || text.contains("static-pie"),
            "file(1) did not report a static binary: {text}"
        );
    }
}

/// Round `v` up to the next multiple of `align` (align must be a power of 2).
fn round_up(v: u64, align: u64) -> u64 {
    (v + align - 1) & !(align - 1)
}

#[test]
fn inject_pic_blob_into_static_target_aarch64_prints_marker_then_child_exits_zero() {
    if ptrace_scope() >= 2 {
        eprintln!(
            "SKIP: kernel.yama.ptrace_scope = {} (admin-only); ptrace suspended-start \
             injection requires <= 1. This is the host-gated path.",
            ptrace_scope()
        );
        return;
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let target = match build_static_target(dir.path()) {
        Some(t) => t,
        None => return, // skip reason already printed
    };
    assert_no_pt_interp(&target);

    // Pipe to capture the child's stderr (both the target's own "target ran\n"
    // and the injected blob's marker land here via fd 2).
    let (read_fd, write_fd) = nix_pipe();

    let argv = vec![CString::new(target.to_str().unwrap()).unwrap()];
    let envp: Vec<CString> = Vec::new();

    let session =
        match TraceeSession::spawn_suspended(&target, &argv, &envp, Some(write_fd.as_raw_fd())) {
            Ok(s) => s,
            Err(e) if e.is_permission_denied() => {
                eprintln!("SKIP: ptrace injection denied on this host: {e}");
                return;
            }
            Err(e) => panic!("spawn_suspended failed: {e}"),
        };

    // Parent no longer needs the write end; the child holds its own dup.
    drop(write_fd);

    let pid = session.pid();

    // --- (2) GETREGSET round-trip -------------------------------------------
    // The post-exec entry pc/sp must be non-zero, and a set_regs/get_regs
    // round-trip must observe an edit to a caller-saved scratch register (x9).
    let entry = session.get_regs().expect("GETREGSET at entry");
    assert_ne!(entry.pc, 0, "entry pc should be non-zero (_start)");
    assert_ne!(entry.sp, 0, "entry sp should be non-zero");
    eprintln!("entry pc=0x{:x} sp=0x{:x}", entry.pc, entry.sp);

    let mut edited = entry;
    edited.regs[9] = 0xDEAD_BEEF_CAFE_F00D;
    session.set_regs(edited).expect("SETREGSET round-trip");
    let read_back = session.get_regs().expect("GETREGSET round-trip");
    assert_eq!(
        read_back.regs[9], 0xDEAD_BEEF_CAFE_F00D,
        "SETREGSET/GETREGSET did not round-trip x9"
    );
    // Restore the true entry registers so the syscall/blob steps run cleanly.
    session.set_regs(session.original_regs()).expect("restore entry regs");

    // --- (3) inject_syscall: mmap a scratch RWX page ------------------------
    let page = 0x1000_u64;
    let scratch = session
        .mmap_scratch(page, PROT_READ | PROT_WRITE | PROT_EXEC)
        .expect("mmap scratch page in child");
    assert!(scratch != 0 && scratch != u64::MAX, "bad scratch addr");
    assert_eq!(
        scratch % page,
        0,
        "mmap returned a non-page-aligned address 0x{scratch:x}"
    );
    eprintln!("mmap scratch page at 0x{scratch:x}");

    // --- (4) run_blob_with_trap under a brk #0 landing trap -----------------
    // The trap word goes just past the blob (still inside the RWX page),
    // 16-aligned for tidiness. run_blob_with_trap internally asserts the stop
    // pc == trap_addr (aarch64 brk leaves pc AT the trap), so a successful
    // return already proves the brk-trap landing.
    let trap_addr = scratch + round_up(INJECT_BLOB.len() as u64, 16);
    let outcome = session
        .run_blob_with_trap(scratch, INJECT_BLOB, trap_addr)
        .expect("run injected blob under brk trap");

    // write(2, ..., 14) returns 14 in x0 on success.
    assert_eq!(outcome.rax, 14, "injected write(2,..,14) returned x0 != 14");

    // Detach so the child resumes at its real _start and runs to exit.
    session.detach().expect("detach tracee");

    // Reap the child and assert a clean exit 0 (proves regs were restored).
    let code = TraceeSession::wait_child_exit(pid).expect("child exit");
    assert_eq!(
        code, 0,
        "child did not exit 0 after detach (regs not restored?)"
    );

    // Now read everything the child wrote to fd 2.
    let mut captured = String::new();
    {
        let mut f = std::fs::File::from(read_fd);
        let _ = f.read_to_string(&mut captured);
    }

    eprintln!("captured child stderr:\n{captured}");
    assert!(
        captured.contains(MARKER),
        "injected marker {MARKER:?} not observed in child stderr; got: {captured:?}"
    );
    assert!(
        captured.contains("target ran"),
        "target's own output not observed (child did not resume?); got: {captured:?}"
    );
}

// --- small pipe helper (avoids pulling nix into dev-deps just for this) ---

fn nix_pipe() -> (OwnedFd, OwnedFd) {
    use std::os::fd::FromRawFd;
    let mut fds = [0i32; 2];
    let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
    assert_eq!(rc, 0, "pipe() failed");
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}
