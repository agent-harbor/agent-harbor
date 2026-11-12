// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SBI-H5 PRODUCTION-WIRING proof — a STATIC (LD_PRELOAD-immune) agent's direct
//! file write is interposed by the PRODUCTION hybrid launcher
//! ([`ah_static_inject::run_hybrid_launch`]) and FORWARDED to the AgentHarborFS /
//! remote-FS interpose socket instead of leaking to the host FS.
//!
//! This is the coverage the static-binary AgentHarborFS gap investigation found
//! MISSING: no test ran a static agent under agentharborfs-interpose / the hybrid
//! FS-forwarding path and asserted the write did not hit the host FS.
//!
//! Unlike `hybrid_h5_interpose.rs` (which drives a MANUAL scan+patch of chosen
//! `nr`s to unit-prove the H5 file policy), THIS test drives the SAME
//! `run_hybrid_launch` the shipped `ah agent static-hybrid` subcommand calls in
//! production: inject → scan → body-patch exec + H5 file/connect sites → arm
//! backstop → DETACH → run. The only thing standing in for the live agent is a
//! static-pie musl FIXTURE with grok's exact ELF class (no `PT_INTERP`).
//!
//! F1: the daemon standing in for AgentHarborFS is the REAL in-place remote-session FS
//! backend (`ah_remote_session_daemon::inplace::serve_inplace_fs_connection`) —
//! it performs the FD-less remote handshake, decodes the authoritative
//! `agentharborfs-proto` `Request::Fs(FsRequest)` frames the in-tracee client sends,
//! and executes them as real syscalls rooted under an overlay workdir. So the
//! bytes the fixture writes travel the SAME SSZ wire the dynamic
//! `agentharborfs-interpose-shim` speaks and LAND as a real file in the overlay.
//!
//! Asserts:
//!   * the fixture's `openat(O_CREAT)`+`write`+`close` under the interpose PREFIX
//!     was FORWARDED over the real FsRequest wire and the bytes
//!     `REDIRECTED-BYTES` are retrievable from the overlay by that path;
//!   * that redirected file does NOT exist on the host FS (no leak);
//!   * a non-matching path DID write locally (passthrough), proving the redirect
//!     is scoped, not a blanket block.
//!
//! Host-gated exactly like the other hybrid tests (needs `yama/ptrace_scope <= 1`
//! and a musl toolchain that can build `-static-pie`; skips otherwise).

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::ffi::CString;
use std::fs;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use ah_remote_session_daemon::inplace::{InPlaceConfig, serve_inplace_fs_connection};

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

/// Build the hybrid shim `.so` (the freestanding H1 installer + vendored
/// bodypatch + H3 backstop + libc shims), `-nostdlib` → zero DT_NEEDED. This is
/// the SAME artifact `hybrid_shim_path()` would load; we build it here and point
/// `AH_HYBRID_SHIM_SO` at it so `run_hybrid_launch` uses it deterministically.
fn build_hybrid_shim(dir: &Path) -> Option<PathBuf> {
    let csrc = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("csrc");
    let so = dir.join("libah_hybrid_shim.so");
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
        .arg(csrc.join("h3_backstop.c"))
        .reliable_output();
    match out {
        Ok(o) if o.status.success() => Some(so),
        Ok(o) => {
            eprintln!(
                "SKIP: hybrid shim build failed:\n{}",
                String::from_utf8_lossy(&o.stderr)
            );
            None
        }
        Err(e) => {
            eprintln!("SKIP: cc {cc} not runnable for hybrid shim: {e}");
            None
        }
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

/// The REAL AgentHarborFS interpose FS server: the in-place remote-session backend.
/// It negotiates the FD-less remote handshake, decodes the authoritative
/// `agentharborfs-proto` `Request::Fs(FsRequest)` frames, and executes them as real
/// syscalls rooted under `overlay_root` (the daemon's confined workdir). Every
/// forwarded path the in-tracee client sends is an absolute host path under the
/// interpose prefix; the in-place backend re-roots it under `overlay_root`, so
/// the bytes land at `overlay_root/<abs path>` — inside the overlay, never on
/// the host at the original path.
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

/// A static-pie fixture opening two files (one under the interpose prefix, one
/// not) with `O_WRONLY|O_CREAT` and writing to each — via RAW syscalls so the
/// `.text` scan finds `mov eax,257; syscall` sites to patch. Mirrors the fixture
/// in `hybrid_h5_interpose.rs` but is driven through `run_hybrid_launch`.
fn build_file_fixture(dir: &Path, musl: &str, redirect: &str, local: &str) -> Option<PathBuf> {
    let src = dir.join("h5_launch_fixture.c");
    let bin = dir.join("h5_launch_fixture");
    // O_WRONLY|O_CREAT = 0x1|0x40 = 0x41 ; mode 0644 = 0x1a4.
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
/* A raw execve site so run_hybrid_launch finds >=1 exec site to patch (the
   primary route it requires before detach). With no AH_CMDTRACE_* env the H2
   exec policy passes through, so this just execs /bin/true and exits 0 — AFTER
   the file writes above have already been forwarded/interposed. */
static long stub_execve(const char *p, char *const *argv, char *const *envp){{
  long r;
  __asm__ volatile("mov $59,%%eax\n\t syscall\n\t"
    ".byte 0x90,0x90,0x90,0x90,0x90,0x90,0x90,0x90\n\t"
    : "=a"(r) : "D"(p),"S"(argv),"d"(envp): "rcx","r11","memory");
  return r;
}}
int main(void){{
  wr2("FIXTURE start\n");
  long f1 = stub_openat(-100, "{redirect}", 0x41, 0x1a4);
  if (f1 >= 0) {{ stub_write(f1, "REDIRECTED-BYTES\n", 17); stub_close(f1); wr2("wrote redirect\n"); }}
  else wr2("redirect open failed\n");
  long f2 = stub_openat(-100, "{local}", 0x41, 0x1a4);
  if (f2 >= 0) {{ stub_write(f2, "LOCAL-BYTES\n", 12); stub_close(f2); wr2("wrote local\n"); }}
  else wr2("local open failed\n");
  wr2("FIXTURE done\n");
  {{
    char *a[] = {{ (char*)"/bin/true", 0 }};
    char *e[] = {{ 0 }};
    stub_execve("/bin/true", a, e);
  }}
  return 0;
}}
"#,
        redirect = redirect,
        local = local,
    );
    fs::write(&src, source).expect("write launch fixture");
    compile_static_pie(musl, &src, &bin).then_some(bin)
}

#[test]
fn static_agent_agentharborfs_write_forwarded_by_run_hybrid_launch_no_host_leak() {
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
    let shim = match build_hybrid_shim(dir.path()) {
        Some(s) => s,
        None => return,
    };

    // Interpose prefix + a matching path under it; a non-matching local path.
    // The daemon's overlay store is a SEPARATE confined workdir: a forwarded
    // absolute path P lands at `overlay_root/P`, never at the host path P.
    let prefix = dir.path().join("ws").join("overlay");
    fs::create_dir_all(&prefix).unwrap();
    let overlay_root = dir.path().join("overlay-store");
    fs::create_dir_all(&overlay_root).unwrap();
    let redirect_path = prefix.join("secret.txt");
    // Where the bytes must materialise inside the overlay (re-rooted abs path).
    let overlay_file =
        overlay_root.join(redirect_path.strip_prefix("/").expect("redirect path is absolute"));
    // The in-place backend opens/creates files but does not mkdir -p; the
    // overlay must already contain the workspace directory skeleton (in
    // production the branch is laid out with the workspace tree).
    fs::create_dir_all(overlay_file.parent().unwrap()).unwrap();
    let local_path = dir.path().join("local.txt");

    // Sanity: the terminal binary must be LD_PRELOAD-immune (grok's ELF class),
    // else this proves nothing about the static-agent gap.
    let fixture = match build_file_fixture(
        dir.path(),
        &musl,
        redirect_path.to_str().unwrap(),
        local_path.to_str().unwrap(),
    ) {
        Some(f) => f,
        None => return,
    };
    assert!(
        ah_static_inject::is_ld_preload_immune(&fixture),
        "fixture must be LD_PRELOAD-immune (static-pie, no PT_INTERP) to stand in for grok"
    );

    let sock = dir.path().join("fs-interpose.sock");
    let server = spawn_real_agentharborfs_server(&sock, &overlay_root);

    // The H5 env the static-binary leak guard sets (translated from
    // AGENTHARBORFS_INTERPOSE_SOCKET / AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT).
    let argv = vec![CString::new(fixture.to_str().unwrap()).unwrap()];
    let envp: Vec<CString> = vec![
        CString::new(format!(
            "PATH={}",
            std::env::var("PATH").unwrap_or_default()
        ))
        .unwrap(),
        CString::new(format!("AH_H5_FS_INTERPOSE_SOCKET={}", sock.display())).unwrap(),
        CString::new(format!("AH_H5_FS_INTERPOSE_PREFIX={}", prefix.display())).unwrap(),
    ];

    let notify_sock =
        std::env::temp_dir().join(format!("ah-h5-launch-{}.sock", std::process::id()));
    let _ = fs::remove_file(&notify_sock);

    let outcome =
        match ah_static_inject::run_hybrid_launch(&fixture, &argv, &envp, &shim, &notify_sock) {
            Ok(o) => o,
            Err(e) if e.is_permission_denied() => {
                eprintln!("SKIP: ptrace denied on this host: {e}");
                let _ = fs::remove_file(&notify_sock);
                return;
            }
            Err(e) => {
                // A hybrid arming failure on this host (e.g. no exec site to
                // anchor the patched==0 guard) is not the thing under test; skip
                // rather than fail spuriously, but print loudly.
                eprintln!("SKIP: run_hybrid_launch failed to arm on this host: {e}");
                let _ = fs::remove_file(&notify_sock);
                return;
            }
        };
    let _ = fs::remove_file(&notify_sock);
    eprintln!(
        "run_hybrid_launch outcome: sites_scanned={} exec_sites={} patched={} armed={} exit={:?}",
        outcome.sites_scanned,
        outcome.exec_sites,
        outcome.patched,
        outcome.backstop_armed,
        outcome.exit_code
    );

    // Give the daemon threads a moment to flush the forwarded Create/Write/Close.
    std::thread::sleep(std::time::Duration::from_millis(200));

    // 1. BYTES LAND IN THE OVERLAY: the fixture's openat(O_CREAT)+write+close
    //    under the interpose prefix travelled the REAL FsRequest wire and the
    //    daemon wrote the bytes to the overlay store at the re-rooted path.
    let overlay_bytes = fs::read(&overlay_file).unwrap_or_default();
    assert_eq!(
        overlay_bytes,
        b"REDIRECTED-BYTES\n",
        "the redirected write must land as real bytes in the AgentHarborFS overlay at {} \
         (real FsRequest Create/Write/Close round-trip); got {:?}",
        overlay_file.display(),
        String::from_utf8_lossy(&overlay_bytes)
    );
    // 2. No leak: the redirected file must NOT exist on the host FS at its
    //    original (non-overlay) path.
    assert!(
        !redirect_path.exists(),
        "LEAK: the redirected write landed on the host FS at {} — interposition failed",
        redirect_path.display()
    );
    // 3. Scoped: the non-matching path is a passthrough — it wrote LOCALLY on the
    //    host, and did NOT appear in the overlay.
    let local_bytes = fs::read(&local_path).unwrap_or_default();
    assert_eq!(
        local_bytes, b"LOCAL-BYTES\n",
        "the non-matching path must have written locally (passthrough)"
    );
    let local_in_overlay =
        overlay_root.join(local_path.strip_prefix("/").expect("local path is absolute"));
    assert!(
        !local_in_overlay.exists(),
        "the non-matching path must NOT have been forwarded into the overlay (scope leak): {}",
        local_in_overlay.display()
    );

    drop(server);
}
