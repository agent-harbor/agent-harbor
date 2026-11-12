// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:ignore aarch svc movz nostdlib ffreestanding execve readelf tempdir
// cspell:ignore ptrace yama musl DT_NEEDED dynsyms passthrough cmdtrace Rcv Snd

//! SBI-A5 capstone proof — the PRODUCTION single-pass aarch64 hybrid launcher,
//! end-to-end. The aarch64 sibling of `hybrid_launch_h5_fs.rs`, but exercising
//! the EXEC-ROUTE primary path through the SAME
//! [`ah_static_inject::run_hybrid_launch`] the shipped `ah agent static-hybrid`
//! subcommand calls in production.
//!
//! It drives the whole flow as ONE pass on aarch64:
//!
//!   1. spawn a `#!`-wrapper script that `exec`s a static-pie aarch64 binary
//!      which then `exec`s a tool — so `run_hybrid_launch` must FOLLOW the exec
//!      chain (`bin/sh wrapper.sh → dash → exec terminal`) past the dynamic
//!      wrapper to the FIRST LD_PRELOAD-immune (no `PT_INTERP`) binary (the
//!      static-pie terminal), exactly as it follows grok's `bin/grok → bwrap →
//!      grok-launcher → libexec/grok/grok`;
//!   2. inject the aarch64 hybrid shim at THAT exec stop;
//!   3. scan the terminal's `.text` for `svc` sites and body-patch the single
//!      `execve` site with the A64 exec-route hook;
//!   4. arm the aarch64 seccomp PC-range backstop (`AUDIT_ARCH_AARCH64`) with a
//!      USER_NOTIF listener exported to the launcher's notifier;
//!   5. **DETACH** — the terminal then runs patched + armed with NO tracer;
//!   6. the terminal's own tool `execve` is REWRITTEN IN-PROCESS to the
//!      `ah agent record --passthrough … -- <realprog> <args>` route (a mock
//!      allowlist answers `route=true`), re-execing the stub `ah`.
//!
//! ASSERT (the production observable): the tool exec was ROUTED — a stub `ah`
//! (pointed at by `AH_CMDTRACE_AH_PATH`) records the routed argv to a MARKER file
//! carrying `agent record --passthrough … -- <sh> -c echo TOOLRAN`, and the
//! whole chain ran to completion post-detach (`exit_code == 0`, backstop armed,
//! `patched >= 1`).
//!
//! Host-gated like the other hybrid tests: needs `yama/ptrace_scope <= 1` and a
//! musl-gcc that can build a static-pie aarch64 ELF; skips otherwise (but must
//! NOT skip in the `sbi-arm` VM).

#![cfg(all(target_os = "linux", target_arch = "aarch64"))]
#![allow(clippy::disallowed_methods)]

use std::ffi::CString;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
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

/// Resolve a real dynamic `sh` binary path (the wrapper interpreter + the tool).
fn resolve_sh() -> String {
    for cand in ["/bin/sh", "/run/current-system/sw/bin/sh", "/usr/bin/sh"] {
        if Path::new(cand).exists() {
            return cand.to_string();
        }
    }
    "/bin/sh".to_string()
}

/// Build the aarch64 hybrid shim `.so` (installer + AgentHarborFS FsRequest client +
/// vendored A64 bodypatch + seccomp backstop + freestanding libc shims),
/// `-nostdlib` → zero DT_NEEDED. The SAME recipe `build.rs` uses for
/// `AH_HYBRID_SHIM_SO`; we build it here and point `AH_HYBRID_SHIM_SO` at it so
/// `run_hybrid_launch` (via `hybrid_shim_path`) uses it deterministically.
fn build_shim(dir: &Path) -> Option<PathBuf> {
    use ah_process_output::ReliableOutput;
    let csrc = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("csrc");
    let so = dir.join("libah_a5_launch_shim.so");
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

/// Assert the shim is zero-DT_NEEDED / zero-undefined-dynsym even with the
/// seccomp backstop + AgentHarborFS client folded in.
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

/// Build the static-pie aarch64 musl TERMINAL binary: it writes a start marker to
/// stderr then `execve`s the tool (`sh -c 'echo TOOLRAN'`) via a single
/// `movz x8,#221; svc #0` stub (the exact A64 classified-syscall shape, with 4
/// trailing `nop`s giving the 16-byte abs-jump patch its relocatable post-`svc`
/// tail) — the ONE exec site `run_hybrid_launch` must scan + body-patch.
fn build_terminal(dir: &Path, musl: &str, sh: &str) -> Option<PathBuf> {
    use ah_process_output::ReliableOutput;
    let src = dir.join("a5_launch_terminal.c");
    let bin = dir.join("a5_launch_terminal");
    let source = format!(
        r#"
extern char **environ;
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
  stub_write(2, "TERMINAL start\n", 15);
  char *argv[] = {{ (char*)"sh", (char*)"-c", (char*)"echo TOOLRAN", 0 }};
  stub_execve("{sh}", argv, environ);
  stub_write(2, "TOOL-EXEC-FAILED\n", 17);
  return 127;
}}
"#
    );
    fs::write(&src, source).expect("write terminal fixture source");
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

/// Write the `#!`-wrapper script that `exec`s the terminal binary (the dynamic
/// wrapper hop `run_hybrid_launch` must follow PAST — dash has `PT_INTERP`, so it
/// is NOT the terminal; the static-pie terminal it `exec`s IS).
fn write_wrapper(dir: &Path, sh: &str, terminal: &Path) -> PathBuf {
    let wrapper = dir.join("wrapper.sh");
    fs::write(
        &wrapper,
        format!("#!{sh}\nexec {} \"$@\"\n", terminal.display()),
    )
    .expect("write wrapper");
    let mut perm = fs::metadata(&wrapper).unwrap().permissions();
    perm.set_mode(0o755);
    fs::set_permissions(&wrapper, perm).unwrap();
    wrapper
}

/// A stub `ah` that appends its full argv (the routed
/// `agent record --passthrough … -- <realprog> <args>` line) to a MARKER file —
/// the production-observable side effect that proves the tool exec was ROUTED,
/// independent of stdio capture through the exec chain.
fn write_stub_ah(dir: &Path, marker: &Path) -> PathBuf {
    let ah = dir.join("stub-ah");
    fs::write(
        &ah,
        format!(
            "#!/bin/sh\nprintf 'ROUTED %s\\n' \"$*\" >> {marker}\nexit 0\n",
            marker = marker.display()
        ),
    )
    .expect("write stub ah");
    let mut perm = fs::metadata(&ah).unwrap().permissions();
    perm.set_mode(0o755);
    fs::set_permissions(&ah, perm).unwrap();
    ah
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > hay.len() {
        return false;
    }
    hay.windows(needle.len()).any(|w| w == needle)
}

/// A record of one allowlist RPC the mock server observed.
#[derive(Debug, Clone)]
struct RpcSeen {
    command: Vec<u8>,
    routed: bool,
}

/// Stand up a mock allowlist server answering `route=true` iff the requested
/// command CONTAINS `route_needle`, using the canonical `ah-command-trace-proto`
/// SSZ codec — the ground truth the in-tracee hand-rolled encoder must match.
fn spawn_mock_allowlist(
    sock: &Path,
    route_needle: Vec<u8>,
    tx: mpsc::Sender<RpcSeen>,
) -> std::thread::JoinHandle<()> {
    let listener = UnixListener::bind(sock).expect("bind allowlist sock");
    std::thread::spawn(move || {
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
    })
}

#[test]
fn a5_run_hybrid_launch_follows_wrapper_chain_and_routes_tool_exec_aarch64() {
    if ptrace_scope() >= 2 {
        eprintln!("SKIP: kernel.yama.ptrace_scope >= 2 (admin-only); needs <= 1.");
        return;
    }
    let musl = match find_musl_gcc() {
        Some(m) => m,
        None => {
            eprintln!("SKIP: no musl-gcc to build the static-pie aarch64 terminal.");
            return;
        }
    };
    let sh = resolve_sh();
    // The wrapper interpreter MUST be dynamic (has PT_INTERP) so the follower
    // hops PAST it to the terminal; if it were static this test proves nothing.
    assert!(
        !ah_static_inject::is_ld_preload_immune(Path::new(&sh)),
        "wrapper interpreter {sh} must be dynamic (PT_INTERP) for the follow test"
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let shim = match build_shim(dir.path()) {
        Some(s) => s,
        None => return,
    };
    assert_shim_self_contained(&shim);

    let terminal = match build_terminal(dir.path(), &musl, &sh) {
        Some(t) => t,
        None => return,
    };
    assert!(
        ah_static_inject::is_ld_preload_immune(&terminal),
        "terminal must be LD_PRELOAD-immune (static-pie, no PT_INTERP) to stand in for grok"
    );
    let wrapper = write_wrapper(dir.path(), &sh, &terminal);

    let marker = dir.path().join("routed-marker.txt");
    let stub_ah = write_stub_ah(dir.path(), &marker);

    // Mock allowlist: route the TOOL command (`<sh> -c 'echo TOOLRAN'`).
    let alsock = dir.path().join("allowlist.sock");
    let (tx, rx) = mpsc::channel::<RpcSeen>();
    let server = spawn_mock_allowlist(&alsock, b"echo TOOLRAN".to_vec(), tx);

    // Drive the PRODUCTION launcher on the wrapper chain. envp carries the H2
    // exec-route config; it is inherited through `dash → exec terminal → route`.
    let argv = vec![CString::new(wrapper.to_str().unwrap()).unwrap()];
    let envp: Vec<CString> = vec![
        CString::new(format!(
            "PATH={}",
            std::env::var("PATH").unwrap_or_default()
        ))
        .unwrap(),
        CString::new(format!("AH_CMDTRACE_ALLOWLIST_SOCKET={}", alsock.display())).unwrap(),
        CString::new("AH_CMDTRACE_SESSION_SOCKET=/tmp/a5-launch-session.sock".to_string()).unwrap(),
        CString::new(format!("AH_CMDTRACE_AH_PATH={}", stub_ah.display())).unwrap(),
    ];

    let notify_sock =
        std::env::temp_dir().join(format!("ah-a5-launch-{}.sock", std::process::id()));
    let _ = fs::remove_file(&notify_sock);

    let outcome =
        match ah_static_inject::run_hybrid_launch(&wrapper, &argv, &envp, &shim, &notify_sock) {
            Ok(o) => o,
            Err(e) if e.is_permission_denied() => {
                eprintln!("SKIP: ptrace denied on this host: {e}");
                let _ = fs::remove_file(&notify_sock);
                return;
            }
            Err(e) => panic!("run_hybrid_launch failed on aarch64: {e}"),
        };
    let _ = fs::remove_file(&notify_sock);
    eprintln!(
        "run_hybrid_launch outcome: sites_scanned={} exec_sites={} patched={} armed={} exit={} \
         missed_observed={} missed_routed={}",
        outcome.sites_scanned,
        outcome.exec_sites,
        outcome.patched,
        outcome.backstop_armed,
        outcome.exit_code,
        outcome.missed_execs_observed,
        outcome.missed_execs_routed,
    );

    // The production flow: >=1 exec site scanned + body-patched (the primary
    // route), backstop armed, and the chain ran to completion post-detach.
    assert!(
        outcome.exec_sites >= 1,
        "scan must find the terminal's execve site: {outcome:?}"
    );
    assert!(
        outcome.patched >= 1,
        "the primary in-tracee body-patch must have routed >=1 exec site: {outcome:?}"
    );
    assert!(
        outcome.backstop_armed,
        "the aarch64 seccomp backstop must have armed: {outcome:?}"
    );
    assert_eq!(
        outcome.exit_code, 0,
        "the wrapper→terminal→routed-ah chain must run to completion (exit 0): {outcome:?}"
    );

    // Give the routed stub `ah` a moment to flush the marker.
    std::thread::sleep(std::time::Duration::from_millis(150));

    // THE PRODUCTION OBSERVABLE: the terminal's OWN tool exec was ROUTED to the
    // `ah agent record --passthrough … -- <realprog> <args>` form.
    let routed = fs::read_to_string(&marker).unwrap_or_default();
    eprintln!("=== routed marker ===\n{routed}");
    assert!(
        routed.contains("agent record --passthrough --cmd"),
        "the tool exec must have been rewritten to the `ah agent record --passthrough --cmd` \
         route (marker={routed:?})"
    );
    assert!(
        routed.contains(&format!("-- {sh} -c echo TOOLRAN")),
        "the routed argv must carry the real tool target `-- {sh} -c echo TOOLRAN` \
         (marker={routed:?})"
    );

    // The allowlist RPC round-tripped for the TOOL command and returned route.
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
        seen.iter().any(|r| contains(&r.command, b"echo TOOLRAN") && r.routed),
        "the TOOL command must have round-tripped the allowlist and routed: {seen:?}"
    );

    drop(server);
}
