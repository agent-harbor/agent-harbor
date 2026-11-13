// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:ignore aarch svc movz nostdlib ffreestanding openat readelf sockaddr
// cspell:ignore tempdir ptrace yama musl DT_NEEDED dynsyms backstop seccomp
// cspell:ignore addfd interpose MITM sockfd sockfail connfail

//! SBI-FU1 (aarch64) proof — the external USER_NOTIF notifier REWRITES a
//! scan-MISSED (deliberately-unpatched) `connect` and REDIRECTS a scan-MISSED
//! `write`, POST-DETACH, with NO tracer attached. The aarch64 sibling of the
//! x86_64 SBI-FU1 follow-up (which needs an x86_64 host and is a parallel item).
//!
//! Hybrid mode's primary interception is body-patching (SBI-A5a) + the in-`.text`
//! H5 connect/file policies. But a stripped / inlined binary can hide a `svc #0`
//! site the scan misses. The aarch64 backstop already routes a missed
//! `write`(64) / `connect`(203) to `SECCOMP_RET_USER_NOTIF` (from A5b); SBI-FU1
//! makes the EXTERNAL notifier service them instead of merely observing:
//!
//!   * **connect (REWRITE):** a missed `connect(2)` to an `AF_INET` destination
//!     matching an `AH_H5_CONNECT_REDIRECT` (`FROMIP:PORT=TOIP:PORT`) rule has
//!     its `sockaddr_in` rewritten IN PLACE in the tracee (a MEMORY write, which
//!     a USER_NOTIF `CONTINUE` honours), then the tracee's own `connect`
//!     re-issues to the MITM address. Proven by a mock listener on the TO address
//!     ACCEPTING the connection while the FROM address's listener does NOT.
//!   * **write (REDIRECT):** a missed `write(2)` whose fd resolves (via
//!     `/proc/<pid>/fd`) to a path under `AH_H5_FS_INTERPOSE_PREFIX` has its
//!     bytes forwarded to the filesystem redirect target and answered with a
//!     SYNTHETIC SUCCESS — the original write never runs, so the bytes land at
//!     the redirect sink and are ABSENT from the original path (no host leak).
//!
//! Host-gated exactly like the A5a/A5b/A5c tests (needs `yama/ptrace_scope <= 1`,
//! a static-pie aarch64 musl toolchain, and a kernel with seccomp USER_NOTIF
//! support; skips otherwise).

#![cfg(all(target_os = "linux", target_arch = "aarch64"))]
#![allow(clippy::disallowed_methods)]

use std::ffi::CString;
use std::fs;
use std::io::Read;
use std::net::TcpListener;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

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

/// Build the aarch64 hybrid shim `.so` (same recipe as `hybrid_notifier_aarch64`),
/// `-nostdlib` → zero DT_NEEDED / zero undefined dynsym, ET_DYN.
fn build_shim(dir: &Path) -> Option<PathBuf> {
    use ah_process_output::ReliableOutput;
    let csrc = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("csrc");
    let so = dir.join("libah_fu1_shim.so");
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

/// Try to accept ONE completed connection within `dur`; returns whether one
/// arrived. Non-blocking poll so a "no connection expected" assertion cannot
/// hang.
fn accept_within(listener: &TcpListener, dur: Duration) -> bool {
    listener.set_nonblocking(true).ok();
    let deadline = Instant::now() + dur;
    loop {
        match listener.accept() {
            Ok(_) => return true,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return false,
        }
    }
}

/// Build a static-pie aarch64 musl fixture that `socket(AF_INET,SOCK_STREAM)` +
/// `connect`s to `127.0.0.1:from_port` (the connect site is the classified
/// `mov x8,#203; svc #0` shape, LEFT UNPATCHED — the deliberate scan miss). The
/// destination is baked in; the notifier rewrites it per AH_H5_CONNECT_REDIRECT.
fn build_connect_fixture(dir: &Path, musl: &str, from_port: u16) -> Option<PathBuf> {
    use ah_process_output::ReliableOutput;
    let src = dir.join("fu1_connect_fixture.c");
    let bin = dir.join("fu1_connect_fixture");
    let source = format!(
        r#"
static long stub_socket(long d,long t,long p){{
  register long x0 __asm__("x0")=d;
  register long x1 __asm__("x1")=t;
  register long x2 __asm__("x2")=p;
  __asm__ volatile("mov x8,#198\n\t svc #0\n\t nop\n\t nop\n\t nop\n\t nop"
    : "+r"(x0):"r"(x1),"r"(x2):"x8","memory");
  return x0;
}}
static long stub_connect(long fd,const void*sa,long len){{
  register long x0 __asm__("x0")=fd;
  register long x1 __asm__("x1")=(long)sa;
  register long x2 __asm__("x2")=len;
  __asm__ volatile("mov x8,#203\n\t svc #0\n\t nop\n\t nop\n\t nop\n\t nop"
    : "+r"(x0):"r"(x1),"r"(x2):"x8","memory");
  return x0;
}}
static long stub_write(long fd,const char*b,long n){{
  register long x0 __asm__("x0")=fd;
  register long x1 __asm__("x1")=(long)b;
  register long x2 __asm__("x2")=n;
  __asm__ volatile("mov x8,#64\n\t svc #0\n\t nop\n\t nop\n\t nop\n\t nop"
    : "+r"(x0):"r"(x1),"r"(x2):"x8","memory");
  return x0;
}}
static long stub_exit(long c){{
  register long x0 __asm__("x0")=c;
  __asm__ volatile("mov x8,#93\n\t svc #0" : : "r"(x0):"x8","memory");
  return 0;
}}
int main(void){{
  stub_write(2,"FIXTURE start\n",14);
  long fd = stub_socket(2,1,0); /* AF_INET, SOCK_STREAM */
  if(fd<0){{ stub_write(2,"FIXTURE sockfail\n",17); stub_exit(1); }}
  unsigned char sa[16];
  for(int i=0;i<16;i++) sa[i]=0;
  sa[0]=2; sa[1]=0;                              /* AF_INET */
  sa[2]=(unsigned char)(({from_port}>>8)&0xff);  /* sin_port BE hi */
  sa[3]=(unsigned char)({from_port}&0xff);       /* sin_port BE lo */
  sa[4]=127; sa[5]=0; sa[6]=0; sa[7]=1;          /* 127.0.0.1 */
  long rc = stub_connect(fd, sa, 16);
  if(rc==0) stub_write(2,"FIXTURE connected\n",18);
  else stub_write(2,"FIXTURE connfail\n",17);
  stub_exit(0);
  return 0;
}}
"#
    );
    fs::write(&src, source).expect("write connect fixture source");
    let out = Command::new(musl)
        .args(["-static-pie", "-fPIE", "-O0", "-fno-stack-protector", "-o"])
        .arg(&bin)
        .arg(&src)
        .reliable_output();
    match out {
        Ok(o) if o.status.success() => Some(bin),
        Ok(o) => {
            eprintln!(
                "SKIP: connect fixture build failed:\n{}",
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

/// SBI-FU1 connect — the aarch64 notifier REWRITES a missed (deliberately
/// unpatched) connect, redirecting the tracee's connection to the MITM address.
///
/// Two mock TCP listeners bind to ephemeral ports FROM and TO on 127.0.0.1. The
/// fixture connects to FROM. With `AH_H5_CONNECT_REDIRECT=127.0.0.1:FROM=
/// 127.0.0.1:TO`, the notifier rewrites the sockaddr in place so the tracee's own
/// connect lands on TO. Assertions: the TO listener ACCEPTS a connection; the
/// FROM listener does NOT; the fixture saw connect succeed; exactly one routed.
#[test]
fn fu1_notifier_rewrites_unpatched_connect_aarch64() {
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

    // Two listeners on ephemeral ports: FROM (the fixture's intended dest, must
    // NOT be connected) and TO (the MITM, must be connected after the rewrite).
    let from_listener = TcpListener::bind("127.0.0.1:0").expect("bind FROM listener");
    let to_listener = TcpListener::bind("127.0.0.1:0").expect("bind TO listener");
    let from_port = from_listener.local_addr().unwrap().port();
    let to_port = to_listener.local_addr().unwrap().port();
    eprintln!("connect redirect: FROM 127.0.0.1:{from_port} -> TO 127.0.0.1:{to_port}");

    let dir = tempfile::tempdir().expect("tempdir");
    let fixture = match build_connect_fixture(dir.path(), &musl, from_port) {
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
    // The fixture's OWN environ carries the redirect rule (non-exec syscalls
    // carry no envp; the notifier reads /proc/<pid>/environ).
    let envp: Vec<CString> = vec![
        CString::new(format!(
            "AH_H5_CONNECT_REDIRECT=127.0.0.1:{from_port}=127.0.0.1:{to_port}"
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

    // Deliberately DO NOT patch the connect site — the scan "miss".

    let sock_path = dir.path().join("fu1_connect_notify.sock");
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
    // Publish the shim .text bounds (the connect rewrite does not need a gadget,
    // but keeps the notifier ready for any missed exec).
    nh.set_shim_text(arm.text_start, arm.text_end);

    session.detach().expect("detach");
    let stats = nh.join();
    let code = stats.exit_code;

    let mut captured = String::new();
    {
        let mut f = std::fs::File::from(read_fd);
        let _ = f.read_to_string(&mut captured);
    }
    eprintln!("child exit={code:?} notifier stats={stats:?}\ncaptured child stderr:\n{captured}");

    // The connection landed on TO (the MITM), NOT on FROM.
    let to_accepted = accept_within(&to_listener, Duration::from_secs(3));
    let from_accepted = accept_within(&from_listener, Duration::from_millis(500));
    assert!(
        to_accepted,
        "the TO (MITM) listener must have accepted the redirected connection"
    );
    assert!(
        !from_accepted,
        "the FROM listener must NOT have been connected (connect was redirected)"
    );
    assert!(
        captured.contains("FIXTURE connected"),
        "fixture's connect should have succeeded (to the MITM): {captured:?}"
    );
    assert!(
        !captured.contains("FIXTURE connfail"),
        "fixture connect failed: {captured:?}"
    );
    assert_eq!(
        stats.routed, 1,
        "notifier should report exactly one routed (connect) miss"
    );
    assert_eq!(code, Some(0), "fixture must exit cleanly: {captured:?}");
}

/// Build a static-pie aarch64 musl fixture that opens `<target>`
/// (O_WRONLY|O_CREAT|O_TRUNC), writes `payload`, closes, exits 0. The openat and
/// write sites use the classified `mov x8,#<nr>; svc #0` shape, LEFT UNPATCHED.
fn build_write_fixture(dir: &Path, musl: &str, target: &str, payload: &str) -> Option<PathBuf> {
    use ah_process_output::ReliableOutput;
    let src = dir.join("fu1_write_fixture.c");
    let bin = dir.join("fu1_write_fixture");
    let plen = payload.len();
    let source = format!(
        r#"
static long stub_openat(long dirfd,const char*path,long flags,long mode){{
  register long x0 __asm__("x0")=dirfd;
  register long x1 __asm__("x1")=(long)path;
  register long x2 __asm__("x2")=flags;
  register long x3 __asm__("x3")=mode;
  __asm__ volatile("mov x8,#56\n\t svc #0\n\t nop\n\t nop\n\t nop\n\t nop"
    : "+r"(x0):"r"(x1),"r"(x2),"r"(x3):"x8","memory");
  return x0;
}}
static long stub_write(long fd,const char*b,long n){{
  register long x0 __asm__("x0")=fd;
  register long x1 __asm__("x1")=(long)b;
  register long x2 __asm__("x2")=n;
  __asm__ volatile("mov x8,#64\n\t svc #0\n\t nop\n\t nop\n\t nop\n\t nop"
    : "+r"(x0):"r"(x1),"r"(x2):"x8","memory");
  return x0;
}}
static long stub_close(long fd){{
  register long x0 __asm__("x0")=fd;
  __asm__ volatile("mov x8,#57\n\t svc #0\n\t nop\n\t nop\n\t nop\n\t nop"
    : "+r"(x0)::"x8","memory");
  return x0;
}}
static long stub_exit(long c){{
  register long x0 __asm__("x0")=c;
  __asm__ volatile("mov x8,#93\n\t svc #0" : : "r"(x0):"x8","memory");
  return 0;
}}
int main(void){{
  stub_write(2,"FIXTURE start\n",14);
  long fd = stub_openat(-100,"{target}",0x241,0644);  /* O_WRONLY|O_CREAT|O_TRUNC */
  if(fd<0){{ stub_write(2,"FIXTURE openfail\n",17); stub_exit(1); }}
  long w = stub_write((long)fd,"{payload}",{plen});
  if(w!={plen}){{ stub_write(2,"FIXTURE shortwrite\n",19); }}
  stub_close(fd);
  stub_write(2,"FIXTURE wrote\n",14);
  stub_exit(0);
  return 0;
}}
"#
    );
    fs::write(&src, source).expect("write write-fixture source");
    let out = Command::new(musl)
        .args(["-static-pie", "-fPIE", "-O0", "-fno-stack-protector", "-o"])
        .arg(&bin)
        .arg(&src)
        .reliable_output();
    match out {
        Ok(o) if o.status.success() => Some(bin),
        Ok(o) => {
            eprintln!(
                "SKIP: write fixture build failed:\n{}",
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

/// SBI-FU1 write — the aarch64 notifier REDIRECTS a missed (deliberately
/// unpatched) write whose fd points under the interpose prefix.
///
/// The fixture opens `<prefix>/data.txt` (the openat passes through unchanged —
/// no interpose SOCKET is configured, so F2 does not ADDFD-redirect it; the fd
/// therefore names the ORIGINAL path) and writes `PAYLOAD`. The notifier sees the
/// missed write, resolves the fd to `<prefix>/data.txt`, forwards the bytes to
/// the redirect target `<redir>/data.txt`, and answers with a synthetic success —
/// the original write never runs.
///
/// Assertions: the redirect target contains PAYLOAD; the original prefix path
/// does NOT contain PAYLOAD (bytes absent → no host leak); exactly one routed;
/// exit 0. This EXERCISES the notifier write-redirect path specifically (the fd
/// names the original file, so no F2 openat redirect is doing the work).
#[test]
fn fu1_notifier_redirects_unpatched_write_aarch64() {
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
    let prefix = dir.path().join("ws");
    let redir = dir.path().join("ws.ah-interpose");
    fs::create_dir_all(&prefix).unwrap();
    fs::create_dir_all(&redir).unwrap();
    let orig_path = prefix.join("data.txt");
    let redir_path = redir.join("data.txt");
    let payload = "REDIRECTED-BYTES";

    let fixture = match build_write_fixture(dir.path(), &musl, orig_path.to_str().unwrap(), payload)
    {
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
    // Configure the interpose PREFIX + REDIR base but DELIBERATELY NO SOCKET: the
    // openat is NOT F2-redirected (fd names the original path), isolating the
    // notifier's WRITE redirect path as the thing under test.
    let envp: Vec<CString> = vec![
        CString::new(format!(
            "AH_H5_FS_INTERPOSE_PREFIX={}",
            prefix.to_str().unwrap()
        ))
        .unwrap(),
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

    // Deliberately DO NOT patch the openat/write sites — the scan "miss".

    let sock_path = dir.path().join("fu1_write_notify.sock");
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
    nh.set_shim_text(arm.text_start, arm.text_end);

    session.detach().expect("detach");
    let stats = nh.join();
    let code = stats.exit_code;

    let mut captured = String::new();
    {
        let mut f = std::fs::File::from(read_fd);
        let _ = f.read_to_string(&mut captured);
    }
    eprintln!("child exit={code:?} notifier stats={stats:?}\ncaptured child stderr:\n{captured}");

    if redir_path.exists() {
        let _ = fs::set_permissions(&redir_path, fs::Permissions::from_mode(0o644));
    }

    assert!(
        captured.contains("FIXTURE wrote"),
        "fixture did not complete the write path: {captured:?}"
    );
    // The bytes landed at the REDIRECT target.
    let redir_contents = fs::read_to_string(&redir_path).ok();
    assert_eq!(
        redir_contents.as_deref(),
        Some(payload),
        "redirect target {redir_path:?} should contain the payload (notifier write redirect); \
         got {redir_contents:?}"
    );
    // The bytes are ABSENT from the original prefix path (no host leak). The
    // openat created the file (O_CREAT) but the write was redirected away, so it
    // must be empty / not contain the payload.
    let orig_contents = fs::read_to_string(&orig_path).unwrap_or_default();
    assert!(
        !orig_contents.contains(payload),
        "original prefix path {orig_path:?} must NOT contain the payload (write was redirected); \
         got {orig_contents:?}"
    );
    assert_eq!(
        stats.routed, 1,
        "notifier should report exactly one routed (write) miss"
    );
    assert_eq!(code, Some(0), "fixture must exit cleanly: {captured:?}");
}
