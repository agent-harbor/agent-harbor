// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:ignore aarch svc movz nostdlib ffreestanding openat readelf tempdir
// cspell:ignore ptrace yama musl DT_NEEDED dynsyms passthrough overlayfs agentharborfs

//! SBI-A5c-1 proof — in-tracee aarch64 H5 file-interpose + SBI-F1 AgentHarborFS
//! byte-forwarding, post-DETACH, on static-pie musl FIXTURES. The aarch64
//! sibling of `hybrid_h5_interpose.rs`'s file-redirect case.
//!
//! A static-pie aarch64 musl fixture opens TWO files with `O_WRONLY|O_CREAT` and
//! writes to each, via single `movz x8,#56; svc #0` (openat), `movz x8,#64; svc`
//! (write) and `movz x8,#57; svc` (close) stubs (the exact A64 classified-syscall
//! shape, with 4 trailing `nop`s giving the 16-byte abs-jump patch its
//! relocatable post-`svc` tail):
//!
//!   * one path UNDER an env-configured interpose PREFIX  → must be REDIRECTED,
//!     its bytes landing in the AgentHarborFS overlay via the real `agentharborfs-proto`
//!     SSZ FsRequest Create/Write/Close wire (NOT on the host FS), and
//!   * one path OUTSIDE the prefix                        → must PASS THROUGH to
//!     the local FS unchanged.
//!
//! Then: inject the aarch64 hybrid shim → scan the tracee `.text` for `svc`
//! sites → body-patch the openat/write/close sites with the A64 H5 non-exec hook
//! → **`PTRACE_DETACH`**. A **real AgentHarborFS interpose FS server** (the in-place
//! remote-session backend) serves the forwarded frames under a confined overlay
//! root, so a forwarded absolute path P lands at `overlay_root/P`.
//!
//! ASSERT (all post-detach, NO tracer attached):
//!   * the redirected file's BYTES are present in the overlay,
//!   * the host path is ABSENT (no leak),
//!   * the non-matching path IS on the local FS (passthrough) and did NOT leak
//!     into the overlay.
//!
//! Host-gated like the x86_64 H5 test: needs `yama/ptrace_scope <= 1` and a
//! musl-gcc that can build a static-pie aarch64 ELF; skips otherwise.

#![cfg(all(target_os = "linux", target_arch = "aarch64"))]
#![allow(clippy::disallowed_methods)]

use std::ffi::CString;
use std::fs;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use ah_remote_session_daemon::inplace::{InPlaceConfig, serve_inplace_fs_connection};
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

/// Build the aarch64 hybrid shim `.so` (installer + AgentHarborFS FsRequest client +
/// vendored A64 bodypatch + freestanding libc shims), `-nostdlib` → zero
/// DT_NEEDED. Same recipe build.rs uses for `AH_HYBRID_SHIM_SO`.
fn build_shim(dir: &Path) -> Option<PathBuf> {
    use ah_process_output::ReliableOutput;
    let csrc = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("csrc");
    let so = dir.join("libah_a5c_shim.so");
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
        .arg(csrc.join("h1_freestanding.c"))
        .reliable_output();
    match out {
        Ok(o) if o.status.success() => Some(so),
        Ok(o) => {
            eprintln!(
                "SKIP: aarch64 H5 shim build failed:\n{}",
                String::from_utf8_lossy(&o.stderr)
            );
            None
        }
        Err(e) => {
            eprintln!("SKIP: cc {cc} not runnable for the aarch64 H5 shim: {e}");
            None
        }
    }
}

/// Assert the shim is zero-DT_NEEDED / zero-undefined-dynsym even after folding
/// in the SBI-F1 AgentHarborFS client.
fn assert_shim_self_contained(so: &Path) {
    use ah_process_output::ReliableOutput;
    if let Ok(out) = Command::new("readelf").arg("-d").arg(so).reliable_output() {
        let t = String::from_utf8_lossy(&out.stdout);
        assert!(
            !t.contains("(NEEDED)"),
            "aarch64 H5 shim has DT_NEEDED:\n{t}"
        );
    }
    if let Ok(out) = Command::new("readelf").arg("--dyn-syms").arg(so).reliable_output() {
        let t = String::from_utf8_lossy(&out.stdout);
        let undef: Vec<&str> = t
            .lines()
            .filter(|l| l.contains(" UND ") && !l.trim_end().ends_with(" UND"))
            .collect();
        assert!(
            undef.is_empty(),
            "aarch64 H5 shim has undefined dynsyms:\n{}",
            undef.join("\n")
        );
    }
}

fn compile_static_pie(musl: &str, src: &Path, bin: &Path) -> bool {
    use ah_process_output::ReliableOutput;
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

/// Build a static-pie aarch64 musl fixture that opens two files (one under the
/// interpose prefix, one not) with `O_WRONLY|O_CREAT` and writes to each, via the
/// A64 openat(56)/write(64)/close(57) syscall stubs (each with a 4-`nop` tail so
/// the 16-byte abs-jump patch has a relocatable post-`svc` window).
fn build_file_fixture(
    dir: &Path,
    musl: &str,
    redirect_path: &str,
    local_path: &str,
) -> Option<PathBuf> {
    let src = dir.join("a5c_file_fixture.c");
    let bin = dir.join("a5c_file_fixture");
    // O_WRONLY|O_CREAT = 0x1 | 0x40 = 0x41 ; mode 0644 = 0x1a4.
    let source = format!(
        r#"
static long stub_openat(long dirfd, const char *path, long flags, long mode){{
  register long x0 __asm__("x0") = dirfd;
  register long x1 __asm__("x1") = (long)path;
  register long x2 __asm__("x2") = flags;
  register long x3 __asm__("x3") = mode;
  __asm__ volatile("mov x8, #56\n\t svc #0\n\t nop\n\t nop\n\t nop\n\t nop\n\t"
    : "+r"(x0) : "r"(x1),"r"(x2),"r"(x3) : "x8","memory");
  return x0;
}}
static long stub_write(long fd, const char *b, long n){{
  register long x0 __asm__("x0") = fd;
  register long x1 __asm__("x1") = (long)b;
  register long x2 __asm__("x2") = n;
  __asm__ volatile("mov x8, #64\n\t svc #0\n\t nop\n\t nop\n\t nop\n\t nop\n\t"
    : "+r"(x0) : "r"(x1),"r"(x2) : "x8","memory");
  return x0;
}}
static long stub_close(long fd){{
  register long x0 __asm__("x0") = fd;
  __asm__ volatile("mov x8, #57\n\t svc #0\n\t nop\n\t nop\n\t nop\n\t nop\n\t"
    : "+r"(x0) : : "x8","memory");
  return x0;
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
    // Merge the child's stdout (fd 1) onto the capture pipe (fd 2). aarch64 has
    // no dup2; use dup3(oldfd=2, newfd=1, flags=0) (nr 24).
    session
        .inject_syscall_checked(24, [2, 1, 0, 0, 0, 0])
        .expect("dup3(2,1,0) in tracee");
    drop(write_fd);

    let (text_start, text_end) = tracee_text_range(pid, fixture).expect("fixture .text mapping");
    let image = hybrid::read_tracee_range(&session, text_start, text_end).expect("read .text");
    let sites = scan_syscall_sites_aarch64(&image, text_start);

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

#[test]
fn a5c_file_write_redirected_to_interpose_server_with_local_passthrough_aarch64() {
    if ptrace_scope() >= 2 {
        eprintln!("SKIP: kernel.yama.ptrace_scope >= 2; needs <= 1.");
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
    // overlay must already contain the workspace directory skeleton. Mirror the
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
    let captured = match run_patched(&fixture, &shim, &env, &[56, 64, 57]) {
        Some(c) => c,
        None => return,
    };
    eprintln!("=== aarch64 file-redirect captured ===\n{captured}");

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
// CONNECT REDIRECT (aarch64) — the sibling of hybrid_h5_interpose.rs's
// `h5_connect_redirected_to_local_mitm_listener`. A body-patched connect(203)
// to a redirect-matched AF_INET dest has its sockaddr_in REWRITTEN IN PLACE by
// the in-.text H5 non-exec hook (ah_h5_connect_policy) to a local MITM address
// per AH_H5_CONNECT_REDIRECT; the passthrough then re-issues connect there.
// ---------------------------------------------------------------------------

/// Build a static-pie aarch64 musl fixture that connects to a fixed AF_INET dest
/// (203.0.113.7:9 — TEST-NET-3, unroutable, so a reply can ONLY come from the
/// redirect target) and, on success, writes a byte then reads a 1-byte reply,
/// printing it. The connect(203) stub carries a 4-`nop` tail so the 16-byte
/// abs-jump patch has a relocatable post-`svc` window; socket/write/read stubs
/// are plain (not patched).
fn build_connect_fixture(dir: &Path, musl: &str) -> Option<PathBuf> {
    let src = dir.join("a5c_connect_fixture.c");
    let bin = dir.join("a5c_connect_fixture");
    // socket(AF_INET=2, SOCK_STREAM=1, 0) = nr 198 ; connect = nr 203 ;
    // write = 64 ; read = 63. sockaddr_in: family(2 LE) port(BE) addr(BE) + pad.
    let source = r#"
static long stub_socket(long d, long t, long p){
  register long x0 __asm__("x0") = d;
  register long x1 __asm__("x1") = t;
  register long x2 __asm__("x2") = p;
  __asm__ volatile("mov x8, #198\n\t svc #0\n\t"
    : "+r"(x0) : "r"(x1),"r"(x2) : "x8","memory");
  return x0;
}
static long stub_connect(long fd, const void *sa, long len){
  register long x0 __asm__("x0") = fd;
  register long x1 __asm__("x1") = (long)sa;
  register long x2 __asm__("x2") = len;
  __asm__ volatile("mov x8, #203\n\t svc #0\n\t nop\n\t nop\n\t nop\n\t nop\n\t"
    : "+r"(x0) : "r"(x1),"r"(x2) : "x8","memory");
  return x0;
}
static long stub_write(long fd, const char *b, long n){
  register long x0 __asm__("x0") = fd;
  register long x1 __asm__("x1") = (long)b;
  register long x2 __asm__("x2") = n;
  __asm__ volatile("mov x8, #64\n\t svc #0\n\t"
    : "+r"(x0) : "r"(x1),"r"(x2) : "x8","memory");
  return x0;
}
static long stub_read(long fd, char *b, long n){
  register long x0 __asm__("x0") = fd;
  register long x1 __asm__("x1") = (long)b;
  register long x2 __asm__("x2") = n;
  __asm__ volatile("mov x8, #63\n\t svc #0\n\t"
    : "+r"(x0) : "r"(x1),"r"(x2) : "x8","memory");
  return x0;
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
fn a5c_connect_redirected_to_local_mitm_listener_aarch64() {
    if ptrace_scope() >= 2 {
        eprintln!("SKIP: kernel.yama.ptrace_scope >= 2; needs <= 1.");
        return;
    }
    let musl = match find_musl_gcc() {
        Some(m) => m,
        None => {
            eprintln!("SKIP: no musl-gcc to build the static-pie aarch64 connect fixture.");
            return;
        }
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let shim = match build_shim(dir.path()) {
        Some(s) => s,
        None => return,
    };
    assert_shim_self_contained(&shim);

    let fixture = match build_connect_fixture(dir.path(), &musl) {
        Some(f) => f,
        None => return,
    };

    // TO: a mock MITM listener on 127.0.0.1:<port> that ACCEPTS + replies 'R'.
    // FROM (203.0.113.7:9) is TEST-NET-3 and has no listener — a reply is only
    // possible if the sockaddr was rewritten to the TO address.
    let (port, listener) = spawn_mock_tcp_listener();
    eprintln!("mock MITM listener on 127.0.0.1:{port}");

    let env = vec![
        format!("PATH={}", std::env::var("PATH").unwrap_or_default()),
        format!("AH_H5_CONNECT_REDIRECT=203.0.113.7:9=127.0.0.1:{port}"),
    ];
    // Patch only the connect(203) site; the redirect happens in-.text.
    let captured = match run_patched(&fixture, &shim, &env, &[203]) {
        Some(c) => c,
        None => return,
    };
    eprintln!("=== aarch64 connect-redirect captured ===\n{captured}");

    // The connect landed on the local MITM (203.0.113.7:9 is unroutable, so a
    // successful reply proves the sockaddr was rewritten to the local listener).
    assert!(
        captured.contains("connect ok"),
        "the redirected connect must have succeeded on the local MITM: {captured:?}"
    );
    assert!(
        captured.contains("reply=R"),
        "the MITM listener (the redirect TO target) must have answered — proving \
         the sockaddr was rewritten in place and FROM never accepted: {captured:?}"
    );
    let _ = listener.join();
}
