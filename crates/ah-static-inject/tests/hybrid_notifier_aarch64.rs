// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:ignore aarch svc movz nostdlib ffreestanding execve openat readelf
// cspell:ignore tempdir ptrace yama musl DT_NEEDED dynsyms backstop seccomp
// cspell:ignore passthrough Rewrote addfd interpose

//! SBI-A5c-2 proof — the aarch64 external USER_NOTIF notifier REWRITES a
//! scan-MISSED (deliberately-unpatched) syscall at the kernel boundary. The
//! aarch64 sibling of `hybrid_backstop.rs`'s F3/F2 notifier proofs.
//!
//! Hybrid mode's primary interception is body-patching (SBI-A5a). But a
//! stripped / inlined binary can hide an `svc #0` site the scan misses. For
//! **exec** an in-process `SIGSYS` handler cannot survive the exec tail, so the
//! aarch64 backstop routes a missed `execve`/`execveat` (and the F2 `openat`
//! write set) to `SECCOMP_RET_USER_NOTIF` and exports the listener fd (via
//! `SCM_RIGHTS`) to this EXTERNAL notifier. The notifier services the
//! notification, `PTRACE_SEIZE`s the missed thread and REWRITES it:
//!
//!   * **F3 (missed exec):** render the command, run the allowlist RPC, and on
//!     a route, ptrace-rewrite the blocked execve into the
//!     `ah agent record --passthrough … -- <orig>` Route form (x8=execve,
//!     x0=path, x1=argv, x2=envp point at the rewritten argv staged in the
//!     tracee), redirect `pc` to an allowlisted `svc #0; ret` gadget so the
//!     rewritten exec runs UN-FILTERED, and CANCEL the original notified execve.
//!   * **F2 (missed openat):** a write-intent `openat` under the interpose
//!     PREFIX is REDIRECTED — the notifier opens the redirect target itself and
//!     injects that fd into the tracee via `SECCOMP_IOCTL_NOTIF_ADDFD`
//!     (`FLAG_SEND`), so the tracee's bytes land OUTSIDE the original prefix.
//!
//! Host-gated exactly like the A5a/A5b tests (needs `yama/ptrace_scope <= 1`, a
//! static-pie aarch64 musl toolchain, and a kernel with seccomp USER_NOTIF
//! support; skips otherwise).

#![cfg(all(target_os = "linux", target_arch = "aarch64"))]
#![allow(clippy::disallowed_methods)]

use std::ffi::CString;
use std::fs;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_static_inject::{hybrid, notifier, spawn_and_inject};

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

/// Resolve a real `echo` binary path.
fn echo_path() -> String {
    use ah_process_output::ReliableOutput;
    for cand in [
        "/bin/echo",
        "/usr/bin/echo",
        "/run/current-system/sw/bin/echo",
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

/// Build the aarch64 hybrid shim `.so` (h1_installer + agentharborfs client + vendored
/// A64 bodypatch + h3_backstop + freestanding libc shims), `-nostdlib` → zero
/// DT_NEEDED / zero undefined dynsym, ET_DYN. Same recipe build.rs uses for
/// `AH_HYBRID_SHIM_SO`; the h3_backstop provides `ah_h3_arm_req` + the untraced
/// `svc #0; ret` gadget the F3 rewrite runs the routed exec from.
fn build_shim(dir: &Path) -> Option<PathBuf> {
    use ah_process_output::ReliableOutput;
    let csrc = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("csrc");
    let so = dir.join("libah_a5c2_shim.so");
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
                "SKIP: aarch64 hybrid shim build failed:\n{}",
                String::from_utf8_lossy(&o.stderr)
            );
            None
        }
        Err(e) => {
            eprintln!("SKIP: cc {cc} not runnable for the aarch64 shim: {e}");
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
    eprintln!("aarch64 hybrid shim confirmed zero-DT_NEEDED / zero-undefined-dynsym");
}

fn pipe() -> (OwnedFd, OwnedFd) {
    let mut fds = [0i32; 2];
    let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
    assert_eq!(rc, 0, "pipe() failed");
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}

/// A stub `ah` that prints `ROUTED <all-args>` to stdout so the test can assert
/// the F3 Route rewrite happened without a real recorder daemon.
fn write_stub_ah(dir: &Path) -> PathBuf {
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

/// Build a static-pie aarch64 musl exec fixture whose execve carries an envp
/// with the AH_CMDTRACE_* routing config baked in (non-exec syscalls carry no
/// envp; the notifier reads the routing vars from the exec's OWN envp). The
/// execve site uses the exact `movz x8,#221; svc #0` classified-syscall shape,
/// LEFT UNPATCHED — the deliberate scan "miss" the notifier must catch.
fn build_exec_fixture_with_env(
    dir: &Path,
    musl: &str,
    echo: &str,
    env_pairs: &[(&str, &str)],
) -> Option<PathBuf> {
    use ah_process_output::ReliableOutput;
    let src = dir.join("a5c2_exec_env_fixture.c");
    let bin = dir.join("a5c2_exec_env_fixture");
    let env_inits: String =
        env_pairs.iter().map(|(k, v)| format!("(char*)\"{k}={v}\", ")).collect();
    let source = format!(
        r#"
static long stub_execve(const char *p, char *const *a, char *const *e){{
  register long x0 __asm__("x0") = (long)p;
  register long x1 __asm__("x1") = (long)a;
  register long x2 __asm__("x2") = (long)e;
  __asm__ volatile("mov x8, #221\n\t svc #0\n\t nop\n\t nop\n\t nop\n\t nop\n\t"
    : "+r"(x0) : "r"(x1),"r"(x2) : "x8","memory");
  return x0;
}}
static long stub_write(long fd, const char *b, long n){{
  register long x0 __asm__("x0") = fd;
  register long x1 __asm__("x1") = (long)b;
  register long x2 __asm__("x2") = n;
  __asm__ volatile("mov x8, #64\n\t svc #0" : "+r"(x0) : "r"(x1),"r"(x2) : "x8","memory");
  return x0;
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

/// SBI-A5c-2 F3 — the aarch64 notifier REWRITES a missed (deliberately
/// unpatched) execve.
///
/// A static-pie aarch64 musl fixture execs `<echo> EXECED` with an envp carrying
/// the routing config. We DO NOT patch the execve site (the scan "miss"); the
/// backstop routes it to USER_NOTIF. The external notifier services it: renders
/// the command, the mock allowlist answers route=true, and it ptrace-rewrites
/// the blocked execve into the Route form
/// `<stub-ah> agent record --passthrough … -- <echo> EXECED`, then runs it from
/// an allowlisted `svc` gadget. Assertions: the STUB AH ran (`ROUTED …`,
/// carrying the original argv after `--`), the literal `echo EXECED` did NOT run
/// as itself, and the fixture did not fall through to post-execve.
#[test]
fn f3_user_notif_backstop_rewrites_unpatched_execve_aarch64() {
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
    let pid = session.pid();
    // Route the fixture's stdout to the same capture pipe (spawn_and_inject only
    // dup'd fd 2): aarch64 has no dup2 — dup3(oldfd=2, newfd=1, flags=0) (nr 24)
    // in the tracee so the stub-ah's `ROUTED` is captured.
    session
        .inject_syscall_checked(24, [2, 1, 0, 0, 0, 0])
        .expect("dup3(2,1,0) in tracee");
    drop(write_fd);

    let shim_bytes = fs::read(&shim).expect("read shim bytes");
    let arm_vaddr =
        hybrid::resolve_dynsym_vaddr(&shim_bytes, "ah_h3_arm_req").expect("resolve ah_h3_arm_req");
    let arm_child = loaded.base + arm_vaddr;

    // Deliberately DO NOT patch the execve site — it is the scan "miss".

    // Bind the notifier + spawn the full missed-exec notifier (it performs the
    // ptrace rewrite). agent_pid = pid.
    let sock_path = dir.path().join("a5c2_notify.sock");
    let listener = notifier::bind(&sock_path).expect("bind notifier socket");
    let nh = notifier::spawn_missed_exec_notifier(listener, pid);

    let arm = hybrid::arm_backstop(&session, arm_child, true, Some(sock_path.to_str().unwrap()))
        .expect("arm backstop (notif)");
    eprintln!(
        "arm(notif): rc={} listener_fd={} send_rc={} last_stage={} last_errno={} \
         shim.text=[0x{:x},0x{:x})",
        arm.rc,
        arm.listener_fd,
        arm.send_rc,
        arm.last_stage,
        arm.last_errno,
        arm.text_start,
        arm.text_end
    );
    assert_eq!(arm.rc, 0, "USER_NOTIF backstop arm failed");
    assert_eq!(
        arm.send_rc, 0,
        "listener fd was not exported via SCM_RIGHTS"
    );
    assert!(
        arm.text_start != 0 && arm.text_end > arm.text_start,
        "backstop did not discover a shim .text range for the gadget scan"
    );
    // Publish the shim .text bounds so the notifier can find the allowlisted
    // `svc #0; ret` gadget to run the rewritten exec un-filtered.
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

/// Build a static-pie aarch64 musl fixture that openat(O_WRONLY|O_CREAT|O_TRUNC)s
/// `<target>`, writes `HELLO`, closes, exits 0. The path is baked in so the
/// notifier's prefix check + redirect can act on it. The openat/write/close
/// sites use the classified `movz x8,#<nr>; svc #0` shape, LEFT UNPATCHED.
fn build_openat_fixture(dir: &Path, musl: &str, target: &str) -> Option<PathBuf> {
    use ah_process_output::ReliableOutput;
    let src = dir.join("f2_openat_fixture.c");
    let bin = dir.join("f2_openat_fixture");
    // O_WRONLY|O_CREAT|O_TRUNC = 0x1 | 0x40 | 0x200 = 0x241; mode 0644.
    let source = format!(
        r#"
static long stub_openat(long dirfd, const char *path, long flags, long mode){{
  register long x0 __asm__("x0") = dirfd;
  register long x1 __asm__("x1") = (long)path;
  register long x2 __asm__("x2") = flags;
  register long x3 __asm__("x3") = mode;
  __asm__ volatile("mov x8, #56\n\t svc #0\n\t nop\n\t nop\n\t nop\n\t nop"
    : "+r"(x0) : "r"(x1),"r"(x2),"r"(x3) : "x8","memory");
  return x0;
}}
static long stub_write(long fd, const char *b, long n){{
  register long x0 __asm__("x0") = fd;
  register long x1 __asm__("x1") = (long)b;
  register long x2 __asm__("x2") = n;
  __asm__ volatile("mov x8, #64\n\t svc #0\n\t nop\n\t nop\n\t nop\n\t nop"
    : "+r"(x0) : "r"(x1),"r"(x2) : "x8","memory");
  return x0;
}}
static long stub_close(long fd){{
  register long x0 __asm__("x0") = fd;
  __asm__ volatile("mov x8, #57\n\t svc #0\n\t nop\n\t nop\n\t nop\n\t nop"
    : "+r"(x0) : : "x8","memory");
  return x0;
}}
static long stub_exit(long code){{
  register long x0 __asm__("x0") = code;
  __asm__ volatile("mov x8, #93\n\t svc #0" : : "r"(x0) : "x8","memory");
  return 0;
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

/// SBI-A5c-2 F2 — the aarch64 notifier REDIRECTS a missed (deliberately
/// unpatched) openat under the interpose prefix.
///
/// The fixture opens `<prefix>/data.txt` (write intent) under the configured
/// interpose PREFIX and writes `HELLO`. We DO NOT patch the openat site (the
/// scan "miss"); the backstop routes openat (and the following write/close) to
/// USER_NOTIF. The notifier applies the F2 policy: openat under the prefix is
/// REDIRECTED via ADDFD+SEND (the notifier opens `<redir>/data.txt` itself and
/// injects that fd), so the bytes land THERE and NOT at the original prefix
/// path. write/close are observed + continued — since they act on the already
/// redirected fd, the bytes still reach the redirect target.
///
/// Assertions: the redirect-target file exists with `HELLO`; the original prefix
/// path does NOT exist; the notifier reports a redirect; exit 0.
#[test]
fn f2_user_notif_backstop_redirects_unpatched_openat_aarch64() {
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
    assert_shim_self_contained(&shim);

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
    eprintln!(
        "arm(notif): rc={} listener_fd={} send_rc={} last_stage={} last_errno={}",
        arm.rc, arm.listener_fd, arm.send_rc, arm.last_stage, arm.last_errno
    );
    assert_eq!(arm.rc, 0, "USER_NOTIF backstop arm failed");
    assert_eq!(
        arm.send_rc, 0,
        "listener fd was not exported via SCM_RIGHTS"
    );
    // Publish the shim .text bounds (unused by the ADDFD redirect, but keeps the
    // notifier ready should a missed exec also arise).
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
        "redirect target {redir_path:?} should contain HELLO (notifier redirect); got \
         {redir_contents:?}"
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
