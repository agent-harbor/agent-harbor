// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SBI-H4b proof: the exec-chain follower spawns a WRAPPED agent (a `#!/bin/sh`
//! launcher chain, standing in for grok's `bin/grok → bwrap → grok-launcher →
//! libexec/grok/grok`) and traces its execs to the FIRST LD_PRELOAD-immune (no
//! `PT_INTERP`) binary — the terminal static fixture — returning a session
//! adopted AT that exec stop.
//!
//! The wrapper scripts exec through the DYNAMIC `/bin/sh` interpreter (has
//! `PT_INTERP`), so the follower must skip those and land on the static ELF —
//! exactly the grok shape. The static fixture is freestanding, `-static -no-pie`
//! (no `PT_INTERP`); skipped (not failed) if `cc` is unavailable or ptrace is
//! denied.
//!
//! x86_64-linux only.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
// reason: host-gated integration test; eprintln! emits skip reasons and the
// follow mechanism's observed exec chain so the SBI-H4b proof is visible under
// --nocapture (mirrors tests/exec_supervisor.rs).
#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::ffi::CString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_static_inject::spawn_and_follow_to_terminal_exec;

/// Freestanding `_start` that just exits with a fixed code (17), so the test can
/// prove the follower reached (and then detached-resumed) the STATIC terminal.
const STATIC_LEAF: &str = r#"
static void sys_exit(int code){
  __asm__ volatile("syscall"::"a"(60),"D"((long)code));
  __builtin_unreachable();
}
__attribute__((used,noreturn)) static void start_main(unsigned long*sp);
__asm__(".globl _start\n.type _start,@function\n_start:\n"
        "  xor %rbp,%rbp\n  mov %rsp,%rdi\n  and $-16,%rsp\n  call start_main\n");
static void start_main(unsigned long*sp){ (void)sp; sys_exit(17); }
"#;

fn ptrace_scope() -> i32 {
    fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope")
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .unwrap_or(0)
}

fn build_static_leaf(dir: &Path, name: &str) -> Option<PathBuf> {
    let src = dir.join(format!("{name}.c"));
    let bin = dir.join(name);
    let mut full = String::from("/* SPDX-License-Identifier: AGPL-3.0-only */\n");
    full.push_str(STATIC_LEAF);
    fs::write(&src, full).ok()?;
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
                "SKIP: could not build static leaf: {}",
                String::from_utf8_lossy(&o.stderr)
            );
            None
        }
        Err(e) => {
            eprintln!("SKIP: C compiler not runnable: {e}");
            None
        }
    }
}

/// Write an executable `#!/bin/sh` wrapper whose body is a single `exec <next>`.
fn write_wrapper(path: &Path, next: &Path) {
    // `exec -- <next>` so the follower's `--`/first-token parse is exercised the
    // same way grok's bwrap `-- launcher` line is; args are forwarded via "$@".
    fs::write(path, format!("#!/bin/sh\nexec {} \"$@\"\n", next.display())).expect("write wrapper");
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

/// The follower must skip the two dynamic `/bin/sh` wrapper execs and land on
/// the static terminal leaf, then a detach-resume runs it to its exit(17).
#[test]
fn follows_shell_wrapper_chain_to_static_terminal() {
    if ptrace_scope() >= 2 {
        eprintln!("SKIP: kernel.yama.ptrace_scope >= 2 — follow injection needs <= 1.");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let Some(leaf) = build_static_leaf(dir.path(), "leaf-static") else {
        return; // skip reason already printed
    };
    // Two-hop wrapper chain: top → mid → leaf (mimicking grok's 3-hop chain).
    let mid = dir.path().join("mid.sh");
    write_wrapper(&mid, &leaf);
    let top = dir.path().join("top.sh");
    write_wrapper(&top, &mid);

    let argv = vec![CString::new(top.to_string_lossy().as_bytes()).unwrap()];
    let envp: Vec<CString> = std::env::vars_os()
        .filter_map(|(k, v)| {
            let mut kv = k.into_encoded_bytes();
            kv.push(b'=');
            kv.extend_from_slice(v.as_encoded_bytes());
            CString::new(kv).ok()
        })
        .collect();

    let followed = match spawn_and_follow_to_terminal_exec(&top, &argv, &envp, 32) {
        Ok(f) => f,
        Err(e) if e.is_permission_denied() => {
            eprintln!("SKIP: ptrace permission denied: {e}");
            return;
        }
        Err(e) => panic!("follow failed: {e}"),
    };

    // The terminal exe the follower stopped at must be the STATIC leaf, reached
    // AFTER skipping the two dynamic `/bin/sh` wrapper execs.
    assert_eq!(
        followed.terminal_exe.canonicalize().unwrap(),
        leaf.canonicalize().unwrap(),
        "follower landed on {:?}, expected the static leaf {:?}",
        followed.terminal_exe,
        leaf
    );
    // The initial `execve(top.sh)` (→ `/bin/sh top.sh`) is the pre-loop first
    // stop; the loop then sees `exec(/bin/sh mid.sh)` (one wrapper hop) and
    // finally `exec(leaf)` (the static terminal). So >= 1 in-loop wrapper hops.
    assert!(
        followed.wrapper_execs >= 1,
        "expected to traverse >= 1 in-loop wrapper (sh) exec, saw {}",
        followed.wrapper_execs
    );
    let gp = followed.global_pid;

    // Detach-resume the adopted terminal and confirm it runs to exit(17): proves
    // the adopted session's entry regs were the leaf's `_start` and detach is
    // clean (no inject here — this test isolates the FOLLOW mechanism).
    followed.session.detach().expect("detach adopted terminal");
    let code = ah_static_inject::TraceeSession::wait_child_exit(gp)
        .expect("terminal leaf reaped after detach");
    assert_eq!(
        code, 17,
        "static terminal leaf should exit 17 after detach-resume"
    );
}

/// A bare static agent with NO wrapper chain must be adopted at its FIRST exec
/// (wrapper_execs == 0) — the follower's fast path.
#[test]
fn bare_static_target_adopted_at_first_exec() {
    if ptrace_scope() >= 2 {
        eprintln!("SKIP: kernel.yama.ptrace_scope >= 2 — follow injection needs <= 1.");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let Some(leaf) = build_static_leaf(dir.path(), "bare-static") else {
        return;
    };
    let argv = vec![CString::new(leaf.to_string_lossy().as_bytes()).unwrap()];
    let envp: Vec<CString> = Vec::new();
    let followed = match spawn_and_follow_to_terminal_exec(&leaf, &argv, &envp, 32) {
        Ok(f) => f,
        Err(e) if e.is_permission_denied() => {
            eprintln!("SKIP: ptrace permission denied: {e}");
            return;
        }
        Err(e) => panic!("follow failed: {e}"),
    };
    assert_eq!(
        followed.wrapper_execs, 0,
        "bare static should be the first exec"
    );
    let gp = followed.global_pid;
    followed.session.detach().expect("detach");
    let code = ah_static_inject::TraceeSession::wait_child_exit(gp).expect("reap");
    assert_eq!(code, 17);
}
