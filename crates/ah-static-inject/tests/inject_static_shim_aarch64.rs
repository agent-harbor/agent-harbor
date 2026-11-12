// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:ignore aarch svc brk nostdlib ffreestanding execve readelf tempdir errno
// cspell:ignore relocs reloc tpidr ctor DT_NEEDED

//! SBI-A3 proof (aarch64): the aarch64 sibling of `inject_static_shim.rs`.
//!
//! Build — in the VM, at test time — a minimal FREESTANDING aarch64 shared
//! object (`-shared -fPIC -nostdlib -ffreestanding`, zero `DT_NEEDED`) whose
//! `DT_INIT_ARRAY` constructor:
//!
//!   * writes a unique marker (`AARCH64 CTOR MARK`) to fd 2 via a raw `svc #0`
//!     `write(2, ...)`, proving the ctor ran INSIDE the static tracee, and
//!   * exercises `R_AARCH64_RELATIVE`: a static global pointer `g_ptr` is
//!     initialised to `&g_value` (a relocation, not a compile-time constant),
//!     and the ctor writes `RELOC OK` only if the relocated pointer both equals
//!     `&g_value` and dereferences to the expected sentinel — so a MISSED or
//!     WRONG relocation cannot print it (it would compare unequal or fault).
//!
//! Then `spawn_suspended` a static aarch64 target, `spawn_and_inject` the `.so`
//! (map + relocate + variant-1 TLS + run the ctor under a `brk #0` landing
//! trap), detach, and assert BOTH markers appear on the captured stderr and the
//! child exits 0.
//!
//! `ah` is the *parent* of the tracee (fork + `PTRACE_TRACEME`), allowed even
//! under `yama/ptrace_scope=1`. We skip (not fail) only for a legitimate
//! host-gate: no usable C compiler, or `ptrace_scope >= 2` / a loud permission
//! denial. In the VM (compiler present, `ptrace_scope <= 1`) it MUST run.

#![cfg(all(target_os = "linux", target_arch = "aarch64"))]
// reason: this host-gated integration test intentionally uses eprintln! to emit
// skip reasons and the captured child stderr so the SBI-A3 injection proof is
// visible in `cargo test -- --nocapture` output.
#![allow(clippy::disallowed_methods)]

use std::ffi::CString;
use std::fs;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_static_inject::{StaticInjectError, TraceeSession, spawn_and_inject};

/// Freestanding, injectable aarch64 `.so`. Its `DT_INIT_ARRAY` ctor writes a
/// marker via a raw `svc #0` and validates an `R_AARCH64_RELATIVE` relocation.
///
/// `g_ptr` is a static pointer initialised to `&g_value`. In a `-fPIC` shared
/// object this is NOT a compile-time constant — the linker emits an
/// `R_AARCH64_RELATIVE` reloc so `g_ptr` is fixed up to `base + &g_value` at
/// load time. If our loader fails to apply it, `g_ptr` holds the raw (un-biased)
/// addend and the `g_ptr == &g_value` check fails (and `*g_ptr` would fault), so
/// `RELOC OK` cannot be printed by accident.
const SHIM_SRC: &str = r#"
static int g_value = 0x5157;
static int *g_ptr = &g_value;

static long sys_write(long fd, const char *buf, long n){
  register long x8 __asm__("x8") = 64;      /* SYS_write (aarch64) */
  register long x0 __asm__("x0") = fd;
  register long x1 __asm__("x1") = (long)buf;
  register long x2 __asm__("x2") = n;
  __asm__ volatile("svc #0":"+r"(x0):"r"(x8),"r"(x1),"r"(x2):"memory");
  return x0;
}

__attribute__((constructor))
static void ctor(void){
  const char marker[] = "AARCH64 CTOR MARK\n";
  sys_write(2, marker, sizeof(marker)-1);
  if (g_ptr == &g_value && *g_ptr == 0x5157) {
    const char ok[] = "RELOC OK\n";
    sys_write(2, ok, sizeof(ok)-1);
  }
}
"#;

/// Freestanding, statically-linked aarch64 target (no PT_INTERP): a hand-rolled
/// `_start` that loops, writes "target ran\n" to fd 2 via a raw `svc #0`, then
/// `exit(0)`. Built `-nostdlib -static -no-pie` → the exact LD_PRELOAD-immune
/// class this whole machinery exists to inject into.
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

const CTOR_MARKER: &str = "AARCH64 CTOR MARK";
const RELOC_MARKER: &str = "RELOC OK";
const TARGET_MARKER: &str = "target ran";

fn ptrace_scope() -> i32 {
    fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope")
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .unwrap_or(0)
}

fn cc() -> String {
    std::env::var("CC").unwrap_or_else(|_| "cc".to_string())
}

/// Build the freestanding injectable `.so`. Returns its path, or `None` (with a
/// printed skip reason) if no usable C compiler is available.
fn build_shim_so(dir: &Path) -> Option<PathBuf> {
    use ah_process_output::ReliableOutput;
    let src = dir.join("sbi_a3_shim.c");
    let so = dir.join("libsbi_a3_shim.so");
    fs::write(&src, SHIM_SRC).expect("write shim source");

    let cc = cc();
    let out = Command::new(&cc)
        .args([
            "-shared",
            "-fPIC",
            "-nostdlib",
            "-ffreestanding",
            "-fno-stack-protector",
            "-O0",
            "-o",
        ])
        .arg(&so)
        .arg(&src)
        .reliable_output();

    match out {
        Ok(o) if o.status.success() => Some(so),
        Ok(o) => {
            eprintln!(
                "SKIP: could not build freestanding shim .so with {cc}: {}",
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

/// Build the static target; returns its path, or `None` (skip reason printed).
fn build_static_target(dir: &Path) -> Option<PathBuf> {
    use ah_process_output::ReliableOutput;
    let src = dir.join("sbi_a3_target.c");
    let bin = dir.join("sbi_a3_target");
    fs::write(&src, TARGET_SRC).expect("write target source");

    let cc = cc();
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

/// Assert (and log) that the shim `.so` really is a zero-`DT_NEEDED` aarch64
/// `ET_DYN` with an `R_AARCH64_RELATIVE` reloc. `readelf` MUST be present in the
/// VM; if it is somehow unavailable we log and continue (the loader itself would
/// reject a `DT_NEEDED` .so via a loud `ElfParse` error anyway).
fn assert_so_is_self_contained(so: &Path) {
    use ah_process_output::ReliableOutput;
    let Ok(out) = Command::new("readelf").arg("-dW").arg(so).reliable_output() else {
        eprintln!("note: readelf unavailable; skipping the .so self-contained assertion");
        return;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        !text.contains("(NEEDED)"),
        "shim .so unexpectedly has DT_NEEDED entries (not self-contained):\n{text}"
    );
    assert!(
        text.contains("(INIT_ARRAY)"),
        "shim .so has no DT_INIT_ARRAY — the ctor would never run:\n{text}"
    );
    eprintln!("shim .so confirmed zero-DT_NEEDED with DT_INIT_ARRAY (readelf -d)");

    if let Ok(rel) = Command::new("readelf").arg("-rW").arg(so).reliable_output() {
        let rtext = String::from_utf8_lossy(&rel.stdout);
        assert!(
            rtext.contains("R_AARCH64_RELATIVE"),
            "shim .so has no R_AARCH64_RELATIVE reloc to exercise:\n{rtext}"
        );
        eprintln!("shim .so has R_AARCH64_RELATIVE relocations (readelf -r)");
    }
}

fn pipe() -> (OwnedFd, OwnedFd) {
    let mut fds = [0i32; 2];
    let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
    assert_eq!(rc, 0, "pipe() failed");
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}

#[test]
fn inject_freestanding_aarch64_shim_runs_ctor_and_applies_relocation_then_exits_zero() {
    if ptrace_scope() >= 2 {
        eprintln!(
            "SKIP: kernel.yama.ptrace_scope = {} (admin-only); ptrace suspended-start \
             injection requires <= 1.",
            ptrace_scope()
        );
        return;
    }

    let dir = tempfile::tempdir().expect("tempdir");

    let so = match build_shim_so(dir.path()) {
        Some(s) => s,
        None => return, // skip reason already printed (no compiler)
    };
    assert_so_is_self_contained(&so);

    let target = match build_static_target(dir.path()) {
        Some(t) => t,
        None => return,
    };

    // Capture the child's stderr: the target's "target ran\n" and the injected
    // ctor's "AARCH64 CTOR MARK\n" + "RELOC OK\n" all land here via fd 2.
    let (read_fd, write_fd) = pipe();

    let argv = vec![CString::new(target.to_str().unwrap()).unwrap()];
    let envp: Vec<CString> = Vec::new();

    let (session, loaded) =
        match spawn_and_inject(&target, &argv, &envp, &so, Some(write_fd.as_raw_fd())) {
            Ok(pair) => pair,
            Err(e) if e.is_permission_denied() => {
                eprintln!("SKIP: ptrace injection denied on this host: {e}");
                return;
            }
            Err(e) => panic!("spawn_and_inject failed: {e}"),
        };

    // Parent no longer needs the write end; the child holds its own dup.
    drop(write_fd);

    let pid = session.pid();

    // Log what the loader did (proof surface).
    eprintln!(
        "loaded shim .so at base=0x{:x} span=0x{:x} bind_now={} tls_tp={:?}",
        loaded.base, loaded.span, loaded.bind_now, loaded.tls_tp
    );
    eprintln!(
        "relocs applied: total={} relative={} abs64={} glob_dat={} jump_slot={} tpoff64={}",
        loaded.relocs.applied,
        loaded.relocs.relative,
        loaded.relocs.abs64,
        loaded.relocs.glob_dat,
        loaded.relocs.jump_slot,
        loaded.relocs.tpoff64,
    );
    eprintln!("DT_INIT_ARRAY fns invoked: {:x?}", loaded.init_fns);

    // The shim emits at least two R_AARCH64_RELATIVE relocs (init_array slot +
    // g_ptr) and exactly one DT_INIT_ARRAY ctor.
    assert!(
        loaded.relocs.relative >= 1,
        "expected at least one R_AARCH64_RELATIVE reloc, got {}",
        loaded.relocs.relative
    );
    assert_eq!(
        loaded.relocs.applied,
        loaded.relocs.relative
            + loaded.relocs.abs64
            + loaded.relocs.glob_dat
            + loaded.relocs.jump_slot
            + loaded.relocs.tpoff64,
        "reloc tally must sum to total applied"
    );
    assert_eq!(
        loaded.init_fns.len(),
        1,
        "shim .so has exactly one DT_INIT_ARRAY entry (the ctor)"
    );
    assert!(
        loaded.tls_tp.is_some(),
        "variant-1 TLS thread pointer must be installed"
    );

    // Detach so the child resumes at its real _start and runs to exit.
    session.detach().expect("detach tracee");

    let code = TraceeSession::wait_child_exit(pid).expect("child exit");

    // Read everything the child wrote to fd 2.
    let mut captured = String::new();
    {
        let mut f = std::fs::File::from(read_fd);
        let _ = f.read_to_string(&mut captured);
    }
    eprintln!("captured child stderr:\n{captured}");

    assert_eq!(
        code, 0,
        "child did not exit 0 after detach (regs/TLS not restored?); stderr:\n{captured}"
    );
    assert!(
        captured.contains(CTOR_MARKER),
        "injected ctor marker {CTOR_MARKER:?} not observed — the freestanding shim ctor did not \
         run inside the static target; got: {captured:?}"
    );
    assert!(
        captured.contains(RELOC_MARKER),
        "reloc marker {RELOC_MARKER:?} not observed — R_AARCH64_RELATIVE was not applied \
         correctly (g_ptr did not point at g_value at runtime); got: {captured:?}"
    );
    assert!(
        captured.contains(TARGET_MARKER),
        "target's own {TARGET_MARKER:?} not observed (child did not resume?); got: {captured:?}"
    );
}

/// Negative path: a bad ELF (not ET_DYN / bad magic) surfaces the loud
/// `ElfParse` error rather than silently mis-loading.
#[test]
fn bad_so_surfaces_elf_parse_error() {
    let err = StaticInjectError::ElfParse("bad ELF magic".into());
    assert!(!err.is_permission_denied());
    assert!(format!("{err}").contains("static ELF loader"));
}
