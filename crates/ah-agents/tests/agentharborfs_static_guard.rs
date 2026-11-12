// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SBI-M4b sibling — the AgentHarborFS static-binary LEAK guard, proven against a REAL
//! static-pie (LD_PRELOAD-immune, no PT_INTERP) ELF standing in for grok.
//!
//! `remote_agent_env` / the agentharborfs-interpose path inject
//! `LD_PRELOAD=<agentharborfs-interpose-shim>` (+ `AGENTHARBORFS_INTERPOSE_SOCKET`) so the
//! agent's file syscalls are forwarded to the AgentHarborFS / remote-FS daemon. On an
//! LD_PRELOAD-immune agent that preload is a NO-OP and the writes would silently
//! LEAK to the host FS. The guard must NEVER let that happen silently:
//!
//!   * supervisor default (no hybrid) → LOUD error (caller fails, no leak);
//!   * hybrid method → the no-op preload + stale AGENTHARBORFS_* markers are stripped
//!     and the socket is translated into the in-tracee H5 file interpose env
//!     (`AH_H5_FS_INTERPOSE_SOCKET` / `AH_H5_FS_INTERPOSE_PREFIX`), so the hybrid
//!     launcher forwards the mutations to the SAME endpoint.
//!
//! Gated on a musl toolchain that can build `-static-pie`; skips otherwise.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_agents::pty_running_agent::agentharborfs_static_preload_guard;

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

fn build_static_pie(dir: &Path, musl: &str) -> Option<PathBuf> {
    let src = dir.join("static_agent.c");
    let bin = dir.join("static_agent");
    std::fs::write(&src, "int main(void){return 0;}\n").ok()?;
    let out = Command::new(musl)
        .args(["-static-pie", "-fPIE", "-O0", "-o"])
        .arg(&bin)
        .arg(&src)
        .reliable_output()
        .ok()?;
    if out.status.success() {
        Some(bin)
    } else {
        eprintln!(
            "SKIP: musl static-pie build failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        None
    }
}

fn agentharborfs_env() -> Vec<(String, String)> {
    let preload_var = if cfg!(target_os = "macos") {
        "DYLD_INSERT_LIBRARIES"
    } else {
        "LD_PRELOAD"
    };
    vec![
        (
            preload_var.to_string(),
            "/lib/libagentharborfs_interpose_shim.so".to_string(),
        ),
        (
            "AGENTHARBORFS_INTERPOSE_SOCKET".to_string(),
            "/tmp/fs-forward.sock".to_string(),
        ),
        (
            "AGENTHARBORFS_INTERPOSE_REMOTE".to_string(),
            "1".to_string(),
        ),
        (
            "AGENTHARBORFS_INTERPOSE_ALLOWLIST".to_string(),
            "*".to_string(),
        ),
        (
            "AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT".to_string(),
            "/work".to_string(),
        ),
    ]
}

#[test]
fn static_agent_agentharborfs_preload_fails_loud_under_supervisor_default() {
    let musl = match find_musl_gcc() {
        Some(m) => m,
        None => {
            eprintln!("SKIP: no musl-gcc.");
            return;
        }
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let agent = match build_static_pie(dir.path(), &musl) {
        Some(a) => a,
        None => return,
    };
    assert!(
        ah_static_inject::is_ld_preload_immune(&agent),
        "fixture must be LD_PRELOAD-immune to stand in for a static agent"
    );

    // Ensure the supervisor default (NOT hybrid) so the guard must fail loud.
    // SAFETY: single-threaded test; no other threads read this env.
    unsafe {
        std::env::remove_var("AH_STATIC_SYSCALL_INTERCEPTION_METHOD");
        std::env::remove_var("AH_STATIC_INTERCEPT");
    }

    let guard = agentharborfs_static_preload_guard(agent.as_os_str(), &agentharborfs_env())
        .expect("a static agent with an agentharborfs preload MUST be guarded");
    assert!(
        guard.error.is_some(),
        "under the supervisor default the guard must FAIL LOUD (no silent leak); got {guard:?}"
    );
    // The no-op preload + stale AGENTHARBORFS_* markers are flagged for removal.
    assert!(
        guard.remove_keys.iter().any(|k| k == "AGENTHARBORFS_INTERPOSE_SOCKET"),
        "guard must strip the stale AGENTHARBORFS_INTERPOSE_SOCKET: {guard:?}"
    );
}

#[test]
fn static_agent_agentharborfs_preload_translates_to_h5_under_hybrid() {
    let musl = match find_musl_gcc() {
        Some(m) => m,
        None => {
            eprintln!("SKIP: no musl-gcc.");
            return;
        }
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let agent = match build_static_pie(dir.path(), &musl) {
        Some(a) => a,
        None => return,
    };

    // SAFETY: single-threaded test; no other threads read this env.
    unsafe { std::env::set_var("AH_STATIC_SYSCALL_INTERCEPTION_METHOD", "hybrid") };

    let guard = agentharborfs_static_preload_guard(agent.as_os_str(), &agentharborfs_env())
        .expect("static agent with agentharborfs preload must be guarded under hybrid too");

    unsafe { std::env::remove_var("AH_STATIC_SYSCALL_INTERCEPTION_METHOD") };

    assert!(
        guard.error.is_none(),
        "under hybrid the guard must translate (not fail): {guard:?}"
    );
    let get = |k: &str| guard.add_env.iter().find(|(kk, _)| kk == k).map(|(_, v)| v.clone());
    assert_eq!(
        get("AH_H5_FS_INTERPOSE_SOCKET").as_deref(),
        Some("/tmp/fs-forward.sock"),
        "the AgentHarborFS socket must be handed to the in-tracee H5 file policy: {guard:?}"
    );
    assert_eq!(
        get("AH_H5_FS_INTERPOSE_PREFIX").as_deref(),
        Some("/work"),
        "the interpose prefix must come from the workspace root: {guard:?}"
    );
    // And the no-op preload is still stripped so the static agent never carries
    // a preload it silently ignores.
    let preload_var = if cfg!(target_os = "macos") {
        "DYLD_INSERT_LIBRARIES"
    } else {
        "LD_PRELOAD"
    };
    assert!(
        guard.remove_keys.iter().any(|k| k == preload_var),
        "guard must strip the no-op preload: {guard:?}"
    );
}
