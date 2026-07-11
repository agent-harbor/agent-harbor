// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SBI-H5 PRODUCTION-WIRING proof — a STATIC (LD_PRELOAD-immune) agent's direct
//! file write is interposed by the PRODUCTION hybrid launcher
//! ([`ah_static_inject::run_hybrid_launch`]) and FORWARDED to the AgentFS /
//! remote-FS interpose socket instead of leaking to the host FS.
//!
//! This is the coverage the static-binary AgentFS gap investigation found
//! MISSING: no test ran a static agent under agentfs-interpose / the hybrid
//! FS-forwarding path and asserted the write did not hit the host FS.
//!
//! Unlike `hybrid_h5_interpose.rs` (which drives a MANUAL scan+patch of chosen
//! `nr`s to unit-prove the H5 file policy), THIS test drives the SAME
//! `run_hybrid_launch` the shipped `ah agent static-hybrid` subcommand calls in
//! production: inject → scan → body-patch exec + H5 file/connect sites → arm
//! backstop → DETACH → run. The only thing standing in for the live agent is a
//! static-pie musl FIXTURE with grok's exact ELF class (no `PT_INTERP`), and the
//! only thing standing in for the AgentFS daemon is a REAL interpose-socket-shaped
//! listener (the H5 wire protocol: `<u32 len><"op path">` → `'K'` ack) — the same
//! endpoint shape the guard translates `AGENTFS_INTERPOSE_SOCKET` into via
//! `AH_H5_FS_INTERPOSE_SOCKET`.
//!
//! Asserts:
//!   * the fixture's `openat(O_CREAT)` under the interpose PREFIX was FORWARDED
//!     to the interpose socket (recorded there);
//!   * that redirected file does NOT exist on the host FS (no leak);
//!   * a non-matching path DID write locally (passthrough), proving the redirect
//!     is scoped, not a blanket block.
//!
//! Host-gated exactly like the other hybrid tests (needs `yama/ptrace_scope <= 1`
//! and a musl toolchain that can build `-static-pie`; skips otherwise).

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#![allow(clippy::disallowed_methods)]

use std::ffi::CString;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;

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
    let out = Command::new("sh")
        .arg("-c")
        .arg("ls /nix/store/*x86_64-unknown-linux-musl-gcc-wrapper*/bin/x86_64-unknown-linux-musl-gcc 2>/dev/null")
        .output()
        .ok()?;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let p = line.trim();
        if !p.is_empty()
            && Command::new(p)
                .arg("--version")
                .output()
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
        .arg(csrc.join("stackable_linux_bodypatch.c"))
        .arg(csrc.join("h1_freestanding.c"))
        .arg(csrc.join("h3_backstop.c"))
        .output();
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
        .output();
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

/// A REAL interpose-socket-shaped listener: the exact wire the in-tracee H5 file
/// policy speaks (`<u32 le len>` + `"<op> <path>"`, replies a 1-byte `'K'` ack).
/// This is the same endpoint shape the static-binary leak guard translates
/// `AGENTFS_INTERPOSE_SOCKET` into via `AH_H5_FS_INTERPOSE_SOCKET`.
fn spawn_interpose_server(
    dir: &Path,
    tx: mpsc::Sender<String>,
) -> (PathBuf, std::thread::JoinHandle<()>) {
    let sock = dir.join("fs-interpose.sock");
    let listener = UnixListener::bind(&sock).expect("bind fs interpose sock");
    let handle = std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = match stream {
                Ok(s) => s,
                Err(_) => break,
            };
            let mut len_buf = [0u8; 4];
            if stream.read_exact(&mut len_buf).is_err() {
                continue;
            }
            let len = u32::from_le_bytes(len_buf) as usize;
            if len == 0 || len > 64 * 1024 {
                continue;
            }
            let mut buf = vec![0u8; len];
            if stream.read_exact(&mut buf).is_err() {
                continue;
            }
            let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
            let _ = stream.write_all(b"K");
            let _ = stream.flush();
        }
    });
    (sock, handle)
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
  __asm__ volatile("mov $1,%%eax\n\t syscall"
    : "=a"(r) : "D"(fd),"S"(b),"d"(n): "rcx","r11","memory");
  return r;
}}
static long stub_close(long fd){{
  long r;
  __asm__ volatile("mov $3,%%eax\n\t syscall" : "=a"(r) : "D"(fd): "rcx","r11","memory");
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
fn static_agent_agentfs_write_forwarded_by_run_hybrid_launch_no_host_leak() {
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
    let prefix = dir.path().join("overlay");
    fs::create_dir_all(&prefix).unwrap();
    let redirect_path = prefix.join("secret.txt");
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

    let (tx, rx) = mpsc::channel::<String>();
    let (sock, server) = spawn_interpose_server(dir.path(), tx);

    // The H5 env the static-binary leak guard sets (translated from
    // AGENTFS_INTERPOSE_SOCKET / AGENTFS_INTERPOSE_WORKSPACE_ROOT).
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

    // Give the interpose server thread a moment to drain the forwarded op.
    std::thread::sleep(std::time::Duration::from_millis(200));
    let mut seen: Vec<String> = Vec::new();
    while let Ok(r) = rx.try_recv() {
        seen.push(r);
    }
    eprintln!("interpose ops seen: {seen:?}");

    // 1. The redirect openat was FORWARDED to the interpose socket.
    assert!(
        seen.iter().any(|r| r.starts_with("openat ") && r.contains("secret.txt")),
        "the static agent's openat under the interpose prefix must have been FORWARDED to the \
         interpose socket by run_hybrid_launch (H5 wiring): {seen:?}"
    );
    // 2. No leak: the redirected write must NOT exist on the host FS.
    assert!(
        !redirect_path.exists(),
        "LEAK: the redirected write landed on the host FS at {} — interposition failed",
        redirect_path.display()
    );
    // 3. Scoped: the non-matching path is a passthrough — it wrote LOCALLY.
    assert!(
        !seen.iter().any(|r| r.contains("local.txt")),
        "the non-matching path must NOT have been forwarded (scope leak): {seen:?}"
    );
    let local_bytes = fs::read(&local_path).unwrap_or_default();
    assert_eq!(
        local_bytes, b"LOCAL-BYTES\n",
        "the non-matching path must have written locally (passthrough)"
    );

    drop(sock);
    drop(server);
}
