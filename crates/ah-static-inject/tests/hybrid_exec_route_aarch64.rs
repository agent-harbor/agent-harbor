// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:ignore aarch svc movz nostdlib ffreestanding execve readelf tempdir
// cspell:ignore ptrace yama musl DT_NEEDED dynsyms passthrough Rcv Snd

//! SBI-A5a proof — in-tracee aarch64 EXEC route policy, post-DETACH, selective
//! rewrite. The aarch64 sibling of `hybrid_exec_route.rs`.
//!
//! Builds a **static-pie aarch64 musl fixture** whose `main` forks two children
//! (via a raw `clone(SIGCHLD)`), each of which `execve`s a distinct command via
//! a single `movz x8,#221; svc #0` stub (the exact A64 classified-syscall shape):
//!
//!   * a "TOOL" command  — `execve(/bin/sh, ["sh","-c","echo TOOL"])`, and
//!   * a "PROBE" command — `execve(<echo>, ["echo","PROBE"])`.
//!
//! Then: inject the aarch64 hybrid shim → scan the tracee `.text` for `svc`
//! sites → body-patch the single execve(221) site with the A64 exec-route hook
//! → **`PTRACE_DETACH`**. A **mock allowlist server** (canonical
//! `ah-command-trace-proto` SSZ) answers `route=true` ONLY for the TOOL command,
//! `route=false` for the PROBE. `AH_CMDTRACE_AH_PATH` points at a stub `ah` that
//! prints `ROUTED <argv>`.
//!
//! ASSERT (all post-detach, NO tracer attached):
//!   * the TOOL exec was **rewritten** in-tracee to the Route (`ah`) argv,
//!   * the PROBE exec ran **unchanged**,
//!   * fail-safe: with the allowlist socket unset, BOTH run Local (passthrough).
//!
//! Host-gated like the x86_64 hybrid test: needs `yama/ptrace_scope <= 1` and a
//! musl-gcc that can build a static-pie aarch64 ELF; skips otherwise.

#![cfg(all(target_os = "linux", target_arch = "aarch64"))]
#![allow(clippy::disallowed_methods)]

use std::ffi::CString;
use std::fs;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;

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

/// Resolve a real `echo`/`sh` binary path.
fn resolve_bin(name: &str, fallbacks: &[&str]) -> String {
    use ah_process_output::ReliableOutput;
    for cand in fallbacks {
        if Path::new(cand).exists() {
            return cand.to_string();
        }
    }
    if let Ok(o) = Command::new("sh").arg("-c").arg(format!("command -v {name}")).reliable_output()
    {
        let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if !p.is_empty() && Path::new(&p).exists() {
            return p;
        }
    }
    fallbacks.first().map(|s| s.to_string()).unwrap_or_else(|| name.to_string())
}

/// Build the fork-two-execs static-pie aarch64 musl fixture. Child A execs the
/// TOOL (`sh -c 'echo TOOL'`), child B execs the PROBE (`echo PROBE`), each via
/// the SAME body-patched `movz x8,#221; svc #0` execve stub — so the selective
/// rewrite is proven with a single patched site distinguished only by the
/// rendered command. The 4 trailing `nop`s give the 16-byte A64 abs-jump patch
/// its relocatable post-`svc` tail.
fn build_fixture(dir: &Path, musl: &str, sh: &str, echo: &str) -> Option<PathBuf> {
    use ah_process_output::ReliableOutput;
    let src = dir.join("a5a_fixture.c");
    let bin = dir.join("a5a_fixture");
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
static long stub_fork(void){{
  register long x0 __asm__("x0") = 17; /* SIGCHLD → fork-like clone */
  register long x1 __asm__("x1") = 0;
  register long x2 __asm__("x2") = 0;
  register long x3 __asm__("x3") = 0;
  register long x4 __asm__("x4") = 0;
  __asm__ volatile("mov x8, #220\n\t svc #0"
    : "+r"(x0) : "r"(x1),"r"(x2),"r"(x3),"r"(x4) : "x8","memory");
  return x0;
}}
static long stub_wait4(long pid){{
  int status=0;
  register long x0 __asm__("x0") = pid;
  register long x1 __asm__("x1") = (long)&status;
  register long x2 __asm__("x2") = 0;
  register long x3 __asm__("x3") = 0;
  __asm__ volatile("mov x8, #260\n\t svc #0"
    : "+r"(x0) : "r"(x1),"r"(x2),"r"(x3) : "x8","memory");
  return x0;
}}
static void stub_exit(long code){{
  register long x0 __asm__("x0") = code;
  __asm__ volatile("mov x8, #93\n\t svc #0" : : "r"(x0) : "x8","memory");
  __builtin_unreachable();
}}

extern char **environ;

static void run_tool(void){{
  char *argv[] = {{(char*)"sh", (char*)"-c", (char*)"echo TOOL", 0}};
  stub_execve("{sh}", argv, environ);
  stub_write(2, "TOOL-EXEC-FAILED\n", 17);
  stub_exit(127);
}}
static void run_probe(void){{
  char *argv[] = {{(char*)"echo", (char*)"PROBE", 0}};
  stub_execve("{echo}", argv, environ);
  stub_write(2, "PROBE-EXEC-FAILED\n", 18);
  stub_exit(127);
}}

int main(void){{
  stub_write(2, "FIXTURE start\n", 14);
  long a = stub_fork();
  if (a == 0) {{ run_tool(); }}
  stub_wait4(a);
  long b = stub_fork();
  if (b == 0) {{ run_probe(); }}
  stub_wait4(b);
  stub_write(2, "FIXTURE done\n", 13);
  return 0;
}}
"#
    );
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

/// Build the aarch64 hybrid shim `.so` (installer + vendored A64 bodypatch +
/// freestanding libc shims), `-nostdlib` → zero DT_NEEDED. Same recipe build.rs
/// uses for `AH_HYBRID_SHIM_SO`.
fn build_shim(dir: &Path) -> Option<PathBuf> {
    use ah_process_output::ReliableOutput;
    let csrc = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("csrc");
    let so = dir.join("libah_a5a_shim.so");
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

/// Assert the shim is zero-DT_NEEDED / zero-undefined-dynsym.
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
}

/// A stub `ah` that prints `ROUTED <all-args>` so the test can assert the Route
/// rewrite happened without a real recorder daemon.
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

/// A record of one allowlist RPC the mock server observed.
#[derive(Debug, Clone)]
struct RpcSeen {
    command: Vec<u8>,
    routed: bool,
}

/// Stand up a mock allowlist server. It answers `route=true` iff the requested
/// command CONTAINS `route_needle`, using the canonical `ah-command-trace-proto`
/// SSZ codec — the ground truth the in-tracee hand-rolled encoder must match.
fn spawn_mock_allowlist(
    dir: &Path,
    route_needle: Vec<u8>,
    tx: mpsc::Sender<RpcSeen>,
) -> (PathBuf, std::thread::JoinHandle<()>) {
    let sock = dir.join("allowlist.sock");
    let listener = UnixListener::bind(&sock).expect("bind allowlist sock");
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
            let req: ah_command_trace_proto::Request =
                match ah_command_trace_proto::decode_ssz(&buf) {
                    Ok(r) => r,
                    Err(_) => continue,
                };
            let command = match &req {
                ah_command_trace_proto::Request::AllowlistMatchConsume(r) => r.command.clone(),
                _ => continue,
            };
            let routed = contains(&command, &route_needle);
            let _ = tx.send(RpcSeen {
                command: command.clone(),
                routed,
            });
            let resp = ah_command_trace_proto::Response::AllowlistMatchConsume(
                ah_command_trace_proto::AllowlistMatchConsumeResponse { route: routed },
            );
            let bytes = ah_command_trace_proto::encode_ssz(&resp);
            let _ = stream.write_all(&(bytes.len() as u32).to_le_bytes());
            let _ = stream.write_all(&bytes);
            let _ = stream.flush();
        }
    });
    (sock, handle)
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > hay.len() {
        return false;
    }
    hay.windows(needle.len()).any(|w| w == needle)
}

/// Run the fixture through inject → scan → patch(execve, exec-route) → DETACH,
/// with the given environment vector, capturing its combined stdout+stderr.
fn run_patched(fixture: &Path, shim: &Path, env: &[String]) -> Option<String> {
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
    // Point the child's stdout (fd 1) at the same pipe as fd 2 (already dup'd by
    // spawn_and_inject) so ROUTED/TOOL/PROBE (printed to stdout) are captured.
    // aarch64 has no dup2; use dup3(oldfd=2, newfd=1, flags=0) (nr 24).
    let pid = session.pid();
    session
        .inject_syscall_checked(24, [2, 1, 0, 0, 0, 0])
        .expect("dup3(2,1,0) in tracee");

    drop(write_fd);

    let (text_start, text_end) = tracee_text_range(pid, fixture).expect("fixture .text mapping");
    let image = hybrid::read_tracee_range(&session, text_start, text_end).expect("read .text");
    let sites = scan_syscall_sites_aarch64(&image, text_start);
    let execve: Vec<(u64, i64)> =
        sites.iter().filter(|s| s.nr == Some(221)).map(|s| (s.addr, 221i64)).collect();
    assert!(!execve.is_empty(), "scan did not find an execve(221) site");

    let shim_bytes = fs::read(shim).expect("read shim bytes");
    let install_vaddr =
        hybrid::resolve_dynsym_vaddr(&shim_bytes, "ah_h1_install").expect("resolve ah_h1_install");
    let install_child = loaded.base + install_vaddr;

    let outcome =
        hybrid::install_patches(&session, install_child, &execve).expect("install patches");
    assert_eq!(
        outcome.patched as usize,
        execve.len(),
        "expected all execve site(s) patched; diagnostic={}",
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
fn a5a_exec_route_selectively_rewrites_tool_and_passes_probe_post_detach_aarch64() {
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
    let sh = resolve_bin("sh", &["/bin/sh", "/run/current-system/sw/bin/sh"]);
    let echo = resolve_bin(
        "echo",
        &[
            "/bin/echo",
            "/usr/bin/echo",
            "/run/current-system/sw/bin/echo",
        ],
    );
    eprintln!("musl-gcc: {musl}; sh: {sh}; echo: {echo}");

    let dir = tempfile::tempdir().expect("tempdir");
    let fixture = match build_fixture(dir.path(), &musl, &sh, &echo) {
        Some(f) => f,
        None => return,
    };
    let shim = match build_shim(dir.path()) {
        Some(s) => s,
        None => return,
    };
    assert_shim_self_contained(&shim);

    let stub_ah = write_stub_ah(dir.path());

    // The rendered TOOL command: `<sh> -c 'echo TOOL'`. Route on `echo TOOL`.
    let route_needle = b"echo TOOL".to_vec();
    let (tx, rx) = mpsc::channel::<RpcSeen>();
    let (sock, server) = spawn_mock_allowlist(dir.path(), route_needle, tx);

    // --- Case 1: allowlist ON — TOOL routes, PROBE passes through. ---
    let env_on = vec![
        format!("PATH={}", std::env::var("PATH").unwrap_or_default()),
        format!("AH_CMDTRACE_ALLOWLIST_SOCKET={}", sock.display()),
        "AH_CMDTRACE_SESSION_SOCKET=/tmp/a5a-session.sock".to_string(),
        format!("AH_CMDTRACE_AH_PATH={}", stub_ah.display()),
    ];
    let captured = match run_patched(&fixture, &shim, &env_on) {
        Some(c) => c,
        None => return,
    };
    eprintln!("=== case1 (allowlist ON) captured ===\n{captured}");

    assert!(
        captured.contains("ROUTED"),
        "TOOL exec should have been rewritten to the Route (ah) program: {captured:?}"
    );
    assert!(
        captured.contains("agent record --passthrough --cmd"),
        "Route argv should carry `agent record --passthrough --cmd`: {captured:?}"
    );
    assert!(
        captured.contains(&format!("-- {sh} -c echo TOOL")),
        "Route trailing argv should be the real exec target + args: {captured:?}"
    );
    assert!(
        !captured.lines().any(|l| l.trim() == "TOOL"),
        "the TOOL command must NOT have run as itself (it was routed): {captured:?}"
    );

    assert!(
        captured.lines().any(|l| l.trim() == "PROBE"),
        "PROBE exec should have run locally (unchanged): {captured:?}"
    );

    let mut seen: Vec<RpcSeen> = Vec::new();
    while let Ok(r) = rx.try_recv() {
        seen.push(r);
    }
    eprintln!(
        "allowlist RPCs seen: {:?}",
        seen.iter()
            .map(|r| (String::from_utf8_lossy(&r.command).into_owned(), r.routed))
            .collect::<Vec<_>>()
    );
    assert!(
        seen.iter().any(|r| contains(&r.command, b"echo TOOL") && r.routed),
        "the TOOL command must have round-tripped and routed: {seen:?}"
    );
    assert!(
        seen.iter().any(|r| contains(&r.command, b"PROBE") && !r.routed),
        "the PROBE command must have round-tripped and NOT routed: {seen:?}"
    );

    // --- Case 2: fail-safe — no allowlist socket → BOTH execs run Local. ---
    let env_off = vec![
        format!("PATH={}", std::env::var("PATH").unwrap_or_default()),
        "AH_CMDTRACE_SESSION_SOCKET=/tmp/a5a-session.sock".to_string(),
        format!("AH_CMDTRACE_AH_PATH={}", stub_ah.display()),
    ];
    let captured2 = match run_patched(&fixture, &shim, &env_off) {
        Some(c) => c,
        None => return,
    };
    eprintln!("=== case2 (allowlist OFF, fail-safe) captured ===\n{captured2}");
    assert!(
        !captured2.contains("ROUTED"),
        "with no allowlist socket, NOTHING should route (fail-safe Local): {captured2:?}"
    );
    assert!(
        captured2.lines().any(|l| l.trim() == "TOOL"),
        "fail-safe: the TOOL command must run locally: {captured2:?}"
    );
    assert!(
        captured2.lines().any(|l| l.trim() == "PROBE"),
        "fail-safe: the PROBE command must run locally: {captured2:?}"
    );

    drop(sock);
    drop(server);
}
