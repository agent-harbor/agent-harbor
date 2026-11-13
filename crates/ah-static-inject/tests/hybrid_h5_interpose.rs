// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SBI-H5 proof — in-tracee NON-EXEC interposition parity (file / connect /
//! sudo), post-DETACH, on static-pie musl FIXTURES (grok's exact ELF class).
//!
//! The exec-only supervisor cannot interpose file / connect / sudo in-process.
//! Hybrid mode's body-patch CAN: the patch at each syscall site IS the
//! interception, so an in-tracee policy runs there post-DETACH with full
//! in-process context. This test proves three H5 policies on fixtures:
//!
//!   1. **File redirect** — a fixture does `openat(O_WRONLY|O_CREAT)` + `write`
//!      to a path under an env-configured interpose PREFIX. The patched openat
//!      is caught in-tracee and the op is FORWARDED to a mock interpose server
//!      (recorded there, NOT written to the local FS); the local syscall is
//!      SKIPPED. A non-matching path lands LOCALLY (passthrough).
//!   2. **Connect redirect** — a fixture `connect`s to a "remote" AF_INET addr.
//!      The patched connect is caught and its sockaddr REWRITTEN IN PLACE to a
//!      mock LOCAL listener (per `AH_H5_CONNECT_REDIRECT`), so the connection
//!      lands on the local MITM.
//!   3. **Sudo rewrite** — a fixture `execve`s `/usr/bin/sudo -n true`. Folded
//!      into the H2 exec policy, it is REWRITTEN to the broker-client form
//!      `<broker> client -n true` (a mock broker records it).
//!
//! Honest grok-applicability note: for the SSH-remote command-routing use case,
//! grok's FS mutations go through its routed SHELL tool (handled by exec
//! routing), its provider MITM uses HTTP(S)_PROXY (not connect-redirect), and it
//! does not sudo — so non-exec in-process interposition is NOT on grok's
//! critical path. H5 enables the --agentharborfs overlay / connect-redirect /
//! sudo-broker parity for static agents that DO need them. It is also honest
//! about the multithreaded-backstop limit: a MISSED non-exec site cannot be
//! SIGSYS-backstopped on multithreaded runtimes, so non-exec parity depends on
//! the patch catching the site (USER_NOTIF-for-non-exec is a future option).
//!
//! Host-gated exactly like the H1/H2 tests (needs `yama/ptrace_scope <= 1` and a
//! musl toolchain; skips otherwise).

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::ffi::CString;
use std::fs;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use ah_remote_session_daemon::inplace::{InPlaceConfig, serve_inplace_fs_connection};
use ah_static_inject::{TraceeSession, hybrid, scan_syscall_sites, spawn_and_inject};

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
    let out = Command::new("sh")
        .arg("-c")
        .arg("ls /nix/store/*x86_64-unknown-linux-musl-gcc-wrapper*/bin/x86_64-unknown-linux-musl-gcc 2>/dev/null")
        .reliable_output()
        .ok()?;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let p = line.trim();
        if !p.is_empty()
            && Command::new(p)
                .arg("--version")
                .reliable_output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        {
            return Some(p.to_string());
        }
    }
    None
}

/// Build the H5 shim `.so` (installer + vendored bodypatch + freestanding libc
/// shims), `-nostdlib` → zero DT_NEEDED. Same recipe as the H1/H2 tests.
fn build_shim(dir: &Path) -> Option<PathBuf> {
    let csrc = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("csrc");
    let so = dir.join("libah_h5_shim.so");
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
        .arg(csrc.join("stackable_linux_bodypatch.c"))
        .arg(csrc.join("h1_freestanding.c"))
        .reliable_output();
    match out {
        Ok(o) if o.status.success() => Some(so),
        Ok(o) => {
            eprintln!(
                "SKIP: H5 shim build failed:\n{}",
                String::from_utf8_lossy(&o.stderr)
            );
            None
        }
        Err(e) => {
            eprintln!("SKIP: cc {cc} not runnable for H5 shim: {e}");
            None
        }
    }
}

/// Assert the shim is zero-DT_NEEDED / zero-undefined-dynsym.
fn assert_shim_self_contained(so: &Path) {
    if let Ok(out) = Command::new("readelf").arg("-d").arg(so).reliable_output() {
        let t = String::from_utf8_lossy(&out.stdout);
        assert!(!t.contains("(NEEDED)"), "H5 shim has DT_NEEDED:\n{t}");
    }
    if let Ok(out) = Command::new("readelf").arg("--dyn-syms").arg(so).reliable_output() {
        let t = String::from_utf8_lossy(&out.stdout);
        let undef: Vec<&str> = t
            .lines()
            .filter(|l| l.contains(" UND ") && !l.trim_end().ends_with(" UND"))
            .collect();
        assert!(
            undef.is_empty(),
            "H5 shim has undefined dynsyms:\n{}",
            undef.join("\n")
        );
    }
}

fn compile_static_pie(musl: &str, src: &Path, bin: &Path) -> bool {
    let out = Command::new(musl)
        .args(["-static-pie", "-fPIE", "-O0", "-fno-stack-protector", "-o"])
        .arg(bin)
        .arg(src)
        .reliable_output();
    match out {
        Ok(o) if o.status.success() => true,
        Ok(o) => {
            eprintln!(
                "SKIP: musl build failed:\n{}",
                String::from_utf8_lossy(&o.stderr)
            );
            false
        }
        Err(e) => {
            eprintln!("SKIP: musl gcc not runnable: {e}");
            false
        }
    }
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

/// Inject the shim, scan the fixture .text, patch the classified sites matching
/// `nrs`, detach, and return captured combined stdout+stderr. Returns `None` on
/// a ptrace-permission skip.
fn run_patched(fixture: &Path, shim: &Path, env: &[String], nrs: &[u32]) -> Option<String> {
    let (read_fd, write_fd) = pipe();
    let argv = vec![CString::new(fixture.to_str().unwrap()).unwrap()];
    let envp: Vec<CString> = env.iter().map(|e| CString::new(e.as_str()).unwrap()).collect();

    let (session, loaded) =
        match spawn_and_inject(fixture, &argv, &envp, shim, Some(write_fd.as_raw_fd())) {
            Ok(pair) => pair,
            Err(e) if e.is_permission_denied() => {
                eprintln!("SKIP: ptrace injection denied on this host: {e}");
                return None;
            }
            Err(e) => panic!("spawn_and_inject failed: {e}"),
        };
    let pid = session.pid();
    // Share stderr+stdout on the capture pipe: dup2(2,1) in the stopped tracee.
    session
        .inject_syscall_checked(33, [2, 1, 0, 0, 0, 0])
        .expect("dup2(2,1) in tracee");
    drop(write_fd);

    let (text_start, text_end) = tracee_text_range(pid, fixture).expect("fixture .text mapping");
    let image = hybrid::read_tracee_range(&session, text_start, text_end).expect("read .text");
    let sites = scan_syscall_sites(&image, text_start);

    let mut want: Vec<(u64, i64)> = Vec::new();
    for &nr in nrs {
        for s in sites.iter().filter(|s| s.nr == Some(nr)) {
            want.push((s.addr, i64::from(nr)));
        }
    }
    assert!(!want.is_empty(), "scan found no sites for nrs={nrs:?}");

    let shim_bytes = fs::read(shim).expect("read shim bytes");
    let install_vaddr =
        hybrid::resolve_dynsym_vaddr(&shim_bytes, "ah_h1_install").expect("resolve ah_h1_install");
    let install_child = loaded.base + install_vaddr;

    let outcome = hybrid::install_patches(&session, install_child, &want).expect("install patches");
    assert_eq!(
        outcome.patched as usize,
        want.len(),
        "expected all {} sites patched; diagnostic={}",
        want.len(),
        outcome.last_diagnostic
    );

    session.detach().expect("detach");
    let _ = TraceeSession::wait_child_exit(pid);

    let mut captured = String::new();
    {
        let mut f = std::fs::File::from(read_fd);
        let _ = f.read_to_string(&mut captured);
    }
    Some(captured)
}

// ---------------------------------------------------------------------------
// 1. FILE REDIRECT
// ---------------------------------------------------------------------------

/// The REAL AgentHarborFS interpose FS server (in-place remote-session backend): it
/// negotiates the FD-less remote handshake, decodes the authoritative
/// `agentharborfs-proto` `Request::Fs(FsRequest)` frames the in-tracee client sends,
/// and executes them as real syscalls rooted under `overlay_root`. So a
/// forwarded absolute path P lands at `overlay_root/P` — inside the overlay,
/// never at the host path P.
fn spawn_real_agentharborfs_server(
    sock: &Path,
    overlay_root: &Path,
) -> std::thread::JoinHandle<()> {
    let listener = UnixListener::bind(sock).expect("bind agentharborfs fs interpose sock");
    let config = Arc::new(InPlaceConfig {
        workdir: overlay_root.to_path_buf(),
        confine: true,
    });
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let stream = match stream {
                Ok(s) => s,
                Err(_) => break,
            };
            let cfg = Arc::clone(&config);
            std::thread::spawn(move || serve_inplace_fs_connection(stream, cfg));
        }
    })
}

/// Build a fixture that opens two files (one under the interpose prefix, one
/// not) with O_WRONLY|O_CREAT and writes to each.
fn build_file_fixture(
    dir: &Path,
    musl: &str,
    redirect_path: &str,
    local_path: &str,
) -> Option<PathBuf> {
    let src = dir.join("h5_file_fixture.c");
    let bin = dir.join("h5_file_fixture");
    // O_WRONLY|O_CREAT = 0x1 | 0x40 = 0x41 ; mode 0644 = 0x1a4.
    let source = format!(
        r#"
static long stub_openat(long dirfd, const char *path, long flags, long mode){{
  register long a3 __asm__("r10") = mode;
  long r;
  __asm__ volatile("mov $257,%%eax\n\t syscall\n\t"
    ".byte 0x90,0x90,0x90,0x90,0x90,0x90,0x90,0x90\n\t"
    : "=a"(r) : "D"(dirfd),"S"(path),"d"(flags),"r"(a3) : "rcx","r11","memory");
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
static void wr2(const char*s){{ long n=0; while(s[n]) n++; stub_write(2,s,n); }}
int main(void){{
  wr2("FIXTURE start\n");
  long f1 = stub_openat(-100, "{redirect}", 0x41, 0x1a4);
  if (f1 >= 0) {{ stub_write(f1, "REDIRECTED-BYTES\n", 17); stub_close(f1); wr2("wrote redirect\n"); }}
  else wr2("redirect open failed\n");
  long f2 = stub_openat(-100, "{local}", 0x41, 0x1a4);
  if (f2 >= 0) {{ stub_write(f2, "LOCAL-BYTES\n", 12); stub_close(f2); wr2("wrote local\n"); }}
  else wr2("local open failed\n");
  wr2("FIXTURE done\n");
  return 0;
}}
"#,
        redirect = redirect_path,
        local = local_path,
    );
    fs::write(&src, source).expect("write file fixture");
    compile_static_pie(musl, &src, &bin).then_some(bin)
}

#[test]
fn h5_file_write_redirected_to_interpose_server_with_local_passthrough() {
    if ptrace_scope() >= 2 {
        eprintln!("SKIP: kernel.yama.ptrace_scope >= 2; needs <= 1.");
        return;
    }
    let musl = match find_musl_gcc() {
        Some(m) => m,
        None => {
            eprintln!("SKIP: no musl-gcc.");
            return;
        }
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let shim = match build_shim(dir.path()) {
        Some(s) => s,
        None => return,
    };
    assert_shim_self_contained(&shim);

    // Redirect prefix + a matching path under it; a non-matching local path.
    // The daemon's overlay store is a SEPARATE confined workdir: a forwarded
    // absolute path P lands at `overlay_root/P`, never at the host path P.
    let prefix = dir.path().join("ws").join("overlay");
    fs::create_dir_all(&prefix).unwrap();
    let overlay_root = dir.path().join("overlay-store");
    fs::create_dir_all(&overlay_root).unwrap();
    let redirect_path = prefix.join("secret.txt");
    let overlay_file =
        overlay_root.join(redirect_path.strip_prefix("/").expect("redirect path is absolute"));
    // The in-place backend opens/creates files but does not mkdir -p; the
    // overlay must already contain the workspace directory skeleton (in
    // production the branch is laid out with the workspace tree). Mirror the
    // redirect file's parent directory into the overlay store.
    fs::create_dir_all(overlay_file.parent().unwrap()).unwrap();
    let local_path = dir.path().join("local.txt");

    let fixture = match build_file_fixture(
        dir.path(),
        &musl,
        redirect_path.to_str().unwrap(),
        local_path.to_str().unwrap(),
    ) {
        Some(f) => f,
        None => return,
    };

    let sock = dir.path().join("fs-interpose.sock");
    let server = spawn_real_agentharborfs_server(&sock, &overlay_root);

    let env = vec![
        format!("PATH={}", std::env::var("PATH").unwrap_or_default()),
        format!("AH_H5_FS_INTERPOSE_SOCKET={}", sock.display()),
        format!("AH_H5_FS_INTERPOSE_PREFIX={}", prefix.display()),
    ];
    // F1: patch openat + write + close so the full byte lifecycle is forwarded
    // (Create → Write → Close) over the real FsRequest wire.
    let captured = match run_patched(&fixture, &shim, &env, &[257, 1, 3]) {
        Some(c) => c,
        None => return,
    };
    eprintln!("=== file-redirect captured ===\n{captured}");

    std::thread::sleep(std::time::Duration::from_millis(100));

    // BYTES LAND IN THE OVERLAY via the real FsRequest Create/Write/Close wire.
    let overlay_bytes = fs::read(&overlay_file).unwrap_or_default();
    assert_eq!(
        overlay_bytes,
        b"REDIRECTED-BYTES\n",
        "the redirected write must land as real bytes in the AgentHarborFS overlay at {}; got {:?}",
        overlay_file.display(),
        String::from_utf8_lossy(&overlay_bytes)
    );

    // The REDIRECT file must NOT exist on the local FS at its original path.
    assert!(
        !redirect_path.exists(),
        "the redirected write must NOT have landed on the local FS"
    );
    // The LOCAL file MUST exist with its bytes (passthrough), and must NOT have
    // leaked into the overlay.
    let local_bytes = fs::read(&local_path).unwrap_or_default();
    assert_eq!(
        local_bytes, b"LOCAL-BYTES\n",
        "the non-matching path must have written locally (passthrough)"
    );
    let local_in_overlay =
        overlay_root.join(local_path.strip_prefix("/").expect("local path is absolute"));
    assert!(
        !local_in_overlay.exists(),
        "the non-matching path must NOT have been forwarded into the overlay: {}",
        local_in_overlay.display()
    );

    drop(server);
}

// ---------------------------------------------------------------------------
// 2. CONNECT REDIRECT
// ---------------------------------------------------------------------------

/// Build a fixture that connects to a fixed AF_INET dest (203.0.113.7:9) and, on
/// success, writes a byte then reads a 1-byte reply, printing it.
fn build_connect_fixture(dir: &Path, musl: &str) -> Option<PathBuf> {
    let src = dir.join("h5_connect_fixture.c");
    let bin = dir.join("h5_connect_fixture");
    // socket(AF_INET=2, SOCK_STREAM=1, 0) = nr 41 ; connect = nr 42.
    // sockaddr_in: family(2 LE) port(BE) addr(BE) + 8 pad = 16 bytes.
    // dest 203.0.113.7:9 -> port 9 = 0x0009 BE ; addr = cb 00 71 07.
    let source = r#"
static long stub_socket(long d, long t, long p){
  long r;
  __asm__ volatile("mov $41,%%eax\n\t syscall"
    : "=a"(r) : "D"(d),"S"(t),"d"(p): "rcx","r11","memory");
  return r;
}
static long stub_connect(long fd, const void *sa, long len){
  long r;
  __asm__ volatile("mov $42,%%eax\n\t syscall\n\t"
    ".byte 0x90,0x90,0x90,0x90,0x90,0x90,0x90,0x90\n\t"
    : "=a"(r) : "D"(fd),"S"(sa),"d"(len): "rcx","r11","memory");
  return r;
}
static long stub_write(long fd, const char *b, long n){
  long r;
  __asm__ volatile("mov $1,%%eax\n\t syscall"
    : "=a"(r) : "D"(fd),"S"(b),"d"(n): "rcx","r11","memory");
  return r;
}
static long stub_read(long fd, char *b, long n){
  long r;
  __asm__ volatile("mov $0,%%eax\n\t syscall"
    : "=a"(r) : "D"(fd),"S"(b),"d"(n): "rcx","r11","memory");
  return r;
}
static void wr2(const char*s){ long n=0; while(s[n]) n++; stub_write(2,s,n); }
int main(void){
  wr2("FIXTURE start\n");
  long fd = stub_socket(2,1,0);
  if (fd < 0) { wr2("socket failed\n"); return 1; }
  unsigned char sa[16];
  for (int i=0;i<16;i++) sa[i]=0;
  sa[0]=2; sa[1]=0;             /* AF_INET */
  sa[2]=0x00; sa[3]=0x09;       /* port 9 (BE) */
  sa[4]=203; sa[5]=0; sa[6]=113; sa[7]=7; /* 203.0.113.7 (BE) */
  long c = stub_connect(fd, sa, 16);
  if (c < 0) { wr2("connect failed\n"); return 2; }
  wr2("connect ok\n");
  stub_write(fd, "X", 1);
  char reply[2]={0,0};
  long r = stub_read(fd, reply, 1);
  if (r == 1) { wr2("reply="); stub_write(2, reply, 1); wr2("\n"); }
  wr2("FIXTURE done\n");
  return 0;
}
"#;
    fs::write(&src, source).expect("write connect fixture");
    compile_static_pie(musl, &src, &bin).then_some(bin)
}

/// Bind a mock TCP listener on 127.0.0.1:<ephemeral>. On accept it reads a byte
/// and replies 'R'. Returns the port + a join handle.
fn spawn_mock_tcp_listener() -> (u16, std::thread::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock tcp");
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut b = [0u8; 1];
            let _ = stream.read(&mut b);
            let _ = stream.write_all(b"R");
            let _ = stream.flush();
        }
    });
    (port, handle)
}

#[test]
fn h5_connect_redirected_to_local_mitm_listener() {
    if ptrace_scope() >= 2 {
        eprintln!("SKIP: kernel.yama.ptrace_scope >= 2; needs <= 1.");
        return;
    }
    let musl = match find_musl_gcc() {
        Some(m) => m,
        None => {
            eprintln!("SKIP: no musl-gcc.");
            return;
        }
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let shim = match build_shim(dir.path()) {
        Some(s) => s,
        None => return,
    };
    let fixture = match build_connect_fixture(dir.path(), &musl) {
        Some(f) => f,
        None => return,
    };

    let (port, listener) = spawn_mock_tcp_listener();
    eprintln!("mock MITM listener on 127.0.0.1:{port}");

    // Redirect the fixture's fixed dest 203.0.113.7:9 -> 127.0.0.1:<port>.
    let env = vec![
        format!("PATH={}", std::env::var("PATH").unwrap_or_default()),
        format!("AH_H5_CONNECT_REDIRECT=203.0.113.7:9=127.0.0.1:{port}"),
    ];
    let captured = match run_patched(&fixture, &shim, &env, &[42]) {
        Some(c) => c,
        None => return,
    };
    eprintln!("=== connect-redirect captured ===\n{captured}");

    // The connect landed on the local MITM (203.0.113.7:9 is unroutable, so a
    // successful reply proves the sockaddr was rewritten to the local listener).
    assert!(
        captured.contains("connect ok"),
        "the redirected connect must have succeeded on the local MITM: {captured:?}"
    );
    assert!(
        captured.contains("reply=R"),
        "the MITM listener must have answered (proving the redirect target): {captured:?}"
    );
    let _ = listener.join();
}

// ---------------------------------------------------------------------------
// 3. SUDO REWRITE
// ---------------------------------------------------------------------------

/// Build a fixture that execve's `/usr/bin/sudo -n true` via a single execve(59)
/// stub. The path need not exist — the broker rewrite happens BEFORE the exec.
fn build_sudo_fixture(dir: &Path, musl: &str, sudo_path: &str) -> Option<PathBuf> {
    let src = dir.join("h5_sudo_fixture.c");
    let bin = dir.join("h5_sudo_fixture");
    let source = format!(
        r#"
static long stub_execve(const char *p, char *const *a, char *const *e){{
  long r;
  __asm__ volatile("mov $59,%%eax\n\t syscall\n\t"
    ".byte 0x90,0x90,0x90,0x90,0x90,0x90,0x90,0x90\n\t"
    : "=a"(r) : "D"(p),"S"(a),"d"(e): "rcx","r11","memory");
  return r;
}}
static long stub_write(long fd, const char *b, long n){{
  long r;
  __asm__ volatile("mov $1,%%eax\n\t syscall"
    : "=a"(r) : "D"(fd),"S"(b),"d"(n): "rcx","r11","memory");
  return r;
}}
extern char **environ;
static void wr2(const char*s){{ long n=0; while(s[n]) n++; stub_write(2,s,n); }}
int main(void){{
  wr2("FIXTURE start\n");
  char *argv[] = {{(char*)"sudo", (char*)"-n", (char*)"true", 0}};
  stub_execve("{sudo}", argv, environ);
  wr2("SUDO-EXEC-FELL-THROUGH\n");
  return 0;
}}
"#,
        sudo = sudo_path,
    );
    fs::write(&src, source).expect("write sudo fixture");
    compile_static_pie(musl, &src, &bin).then_some(bin)
}

/// A stub broker client that prints `BROKER <all-args>` to stdout.
fn write_stub_broker(dir: &Path) -> PathBuf {
    let broker = dir.join("stub-broker");
    fs::write(
        &broker,
        "#!/bin/sh\nprintf 'BROKER'\nfor a in \"$@\"; do printf ' %s' \"$a\"; done\nprintf '\\n'\n",
    )
    .expect("write stub broker");
    let mut perm = fs::metadata(&broker).unwrap().permissions();
    perm.set_mode(0o755);
    fs::set_permissions(&broker, perm).unwrap();
    broker
}

#[test]
fn h5_sudo_execve_rewritten_to_broker_client() {
    if ptrace_scope() >= 2 {
        eprintln!("SKIP: kernel.yama.ptrace_scope >= 2; needs <= 1.");
        return;
    }
    let musl = match find_musl_gcc() {
        Some(m) => m,
        None => {
            eprintln!("SKIP: no musl-gcc.");
            return;
        }
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let shim = match build_shim(dir.path()) {
        Some(s) => s,
        None => return,
    };

    // Use a real sudo path if present, else a plausible absolute path — the
    // rewrite keys on basename `sudo` and happens BEFORE the exec, so the path
    // existing is not required for the broker rewrite.
    let sudo_path = ["/usr/bin/sudo", "/run/wrappers/bin/sudo", "/bin/sudo"]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .unwrap_or("/usr/bin/sudo");
    let fixture = match build_sudo_fixture(dir.path(), &musl, sudo_path) {
        Some(f) => f,
        None => return,
    };
    let broker = write_stub_broker(dir.path());

    // Broker armed + interception enabled.
    let env = vec![
        format!("PATH={}", std::env::var("PATH").unwrap_or_default()),
        "AH_SUDO_INTERCEPT=1".to_string(),
        "AH_SUDO_SOCKET=/tmp/h5-sudo-broker.sock".to_string(),
        format!("AH_SUDO_BROKER_CLIENT={}", broker.display()),
    ];
    let captured = match run_patched(&fixture, &shim, &env, &[59]) {
        Some(c) => c,
        None => return,
    };
    eprintln!("=== sudo-rewrite captured ===\n{captured}");

    // The sudo exec was rewritten to the broker client form
    // `<broker> client -n true` (argv[1..] forwarded; broker prepends nothing).
    assert!(
        captured.contains("BROKER client -n true"),
        "sudo exec must have been rewritten to the broker client form: {captured:?}"
    );
    assert!(
        !captured.contains("SUDO-EXEC-FELL-THROUGH"),
        "the sudo exec must not have fallen through (it was rewritten): {captured:?}"
    );

    // Fail-safe: with interception OFF, the sudo exec is NOT rewritten.
    let env_off = vec![
        format!("PATH={}", std::env::var("PATH").unwrap_or_default()),
        format!("AH_SUDO_BROKER_CLIENT={}", broker.display()),
        // No AH_SUDO_INTERCEPT / AH_SUDO_SOCKET.
    ];
    let captured2 = match run_patched(&fixture, &shim, &env_off, &[59]) {
        Some(c) => c,
        None => return,
    };
    eprintln!("=== sudo-rewrite OFF captured ===\n{captured2}");
    assert!(
        !captured2.contains("BROKER"),
        "with interception OFF, nothing should route to the broker: {captured2:?}"
    );

    // Silence the unused-import warning when the ptrace path is skipped.
    let _ = UnixStream::connect("/nonexistent-h5");
}
