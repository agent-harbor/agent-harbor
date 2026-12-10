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
//! The agent receives its environment from two places: `extra_env`, and this
//! process's environment, which the child inherits. Since a task's variables
//! reach a launcher through its multiplexer pane's environment rather than its
//! argv, the preload and the AGENTHARBORFS_* keys can arrive only by
//! inheritance; the `agentharborfs_static_guard_*` tests below set them in the
//! test process's environment, and prove the guard (and `PtyRunningAgent::spawn`,
//! which applies it) treats them as it treats explicit ones.
//!
//! Gated on a C compiler that can build `-static-pie` (musl-gcc, else the
//! host `cc` with a static libc); skips otherwise. Every test here changes this
//! process's environment, so they run one at a time.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use ah_agents::pty_running_agent::{
    AgentHarborFsStaticGuard, PtyRunningAgent, agentharborfs_static_preload_guard,
};
use ah_running_agent::{CommandRedirect, RunningAgent};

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

/// The trivial static agent the explicit-env tests stand in for grok with.
const EXIT_ZERO_AGENT: &str = "int main(void){return 0;}\n";

/// A static agent that writes the environment it received to the file named
/// by its first argument, one `KEY=VALUE` per line.
const ENV_DUMP_AGENT: &str = r#"#include <stdio.h>
extern char **environ;
int main(int argc, char **argv) {
  if (argc < 2) return 2;
  FILE *out = fopen(argv[1], "w");
  if (!out) return 3;
  for (char **e = environ; *e; ++e) fprintf(out, "%s\n", *e);
  return fclose(out) == 0 ? 0 : 4;
}
"#;

/// Build `source` as a `-static-pie` (LD_PRELOAD-immune, no PT_INTERP) ELF in
/// `dir`: with musl-gcc when there is one, else with the host `cc`, which
/// links one when its libc ships static archives. `None` (and a SKIP line)
/// when neither can.
fn build_static_pie(dir: &Path, source: &str) -> Option<PathBuf> {
    let src = dir.join("static_agent.c");
    let bin = dir.join("static_agent");
    std::fs::write(&src, source).ok()?;
    let compilers = find_musl_gcc().into_iter().chain(["cc".to_string()]);
    let mut failures = String::new();
    for cc in compilers {
        let out = Command::new(&cc)
            .args(["-static-pie", "-fPIE", "-O0", "-o"])
            .arg(&bin)
            .arg(&src)
            .reliable_output();
        match out {
            Ok(out) if out.status.success() => return Some(bin),
            Ok(out) => {
                failures.push_str(&format!("{cc}: {}\n", String::from_utf8_lossy(&out.stderr)))
            }
            Err(error) => failures.push_str(&format!("{cc}: {error}\n")),
        }
    }
    eprintln!("SKIP: no compiler could build a static-pie agent:\n{failures}");
    None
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
#[serial_test::serial(agentharborfs_static_guard_env)]
fn static_agent_agentharborfs_preload_fails_loud_under_supervisor_default() {
    let dir = tempfile::tempdir().expect("tempdir");
    let agent = match build_static_pie(dir.path(), EXIT_ZERO_AGENT) {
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
#[serial_test::serial(agentharborfs_static_guard_env)]
fn static_agent_agentharborfs_preload_translates_to_h5_under_hybrid() {
    let dir = tempfile::tempdir().expect("tempdir");
    let agent = match build_static_pie(dir.path(), EXIT_ZERO_AGENT) {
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

// --- Inherited interposition keys ---------------------------------------------
//
// The same request, carried by the environment the agent inherits rather than
// by `extra_env`: the guard must refuse (or strip, under hybrid) exactly as for
// explicit keys. Red before the guard read the inherited environment.

/// The agentharborfs-interpose shim as `remote_agent_env` preloads it.
const SHIM: &str = "/lib/libagentharborfs_interpose_shim.so";
/// The interpose socket the inherited environment names.
const INHERITED_SOCKET: &str = "/tmp/inherited-agentharborfs-interpose.sock";
/// A variable that has nothing to do with interposition.
const UNRELATED_KEY: &str = "AH_STATIC_GUARD_TEST_UNRELATED";
/// A preload that is not the agentharborfs-interpose shim.
const UNRELATED_PRELOAD: &str = "/usr/lib/libunrelated_preload.so";

/// Every process-environment key these tests set, or that would change the
/// guard's answer if the host environment happened to carry it.
const GUARD_ENV_KEYS: [&str; 13] = [
    "LD_PRELOAD",
    "DYLD_INSERT_LIBRARIES",
    "AGENTHARBORFS_INTERPOSE_SOCKET",
    "AGENTHARBORFS_INTERPOSE_REMOTE",
    "AGENTHARBORFS_INTERPOSE_ALLOWLIST",
    "AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT",
    "AH_H5_FS_INTERPOSE_SOCKET",
    "AH_H5_FS_INTERPOSE_PREFIX",
    "AH_STATIC_SYSCALL_INTERCEPTION_METHOD",
    "AH_STATIC_INTERCEPT",
    "AH_CMDTRACE_SHIM_PATH",
    "AH_CMDTRACE_ALLOWLIST_SOCKET",
    UNRELATED_KEY,
];

/// This process's environment for one test: [`GUARD_ENV_KEYS`] cleared on
/// creation, set through [`ParentEnv::set`], and all restored on drop (a
/// failing assertion included). The tests are serial, so no other thread
/// reads the environment meanwhile.
struct ParentEnv {
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl ParentEnv {
    fn isolated() -> Self {
        let saved = GUARD_ENV_KEYS.iter().map(|&key| (key, std::env::var_os(key))).collect();
        for key in GUARD_ENV_KEYS {
            // SAFETY: the tests in this file are serial; no other thread
            // reads or writes the environment while one runs.
            unsafe { std::env::remove_var(key) };
        }
        Self { saved }
    }

    fn set(&self, key: &'static str, value: &str) {
        assert!(
            GUARD_ENV_KEYS.contains(&key),
            "{key} must be restored on drop"
        );
        // SAFETY: as in `isolated`.
        unsafe { std::env::set_var(key, value) };
    }

    /// The environment `ah task --remote` gives an agent (`remote_agent_env`),
    /// inherited: the shim preload in `preload_var`, its socket, and the
    /// remote-mode markers.
    fn set_remote_interpose(&self, preload_var: &'static str, shim: &str) {
        self.set(preload_var, shim);
        self.set("AGENTHARBORFS_INTERPOSE_SOCKET", INHERITED_SOCKET);
        self.set("AGENTHARBORFS_INTERPOSE_REMOTE", "1");
        self.set("AGENTHARBORFS_INTERPOSE_ALLOWLIST", "*");
    }

    fn select_hybrid(&self, hybrid: bool) {
        if hybrid {
            self.set("AH_STATIC_SYSCALL_INTERCEPTION_METHOD", "hybrid");
        } else {
            // SAFETY: as in `isolated`.
            unsafe { std::env::remove_var("AH_STATIC_SYSCALL_INTERCEPTION_METHOD") };
        }
    }
}

impl Drop for ParentEnv {
    fn drop(&mut self) {
        for (key, value) in &self.saved {
            // SAFETY: as in `isolated`.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}

/// Explicit per-agent variables that request nothing, so a guard decision can
/// only come from the inherited environment.
fn unrelated_extra_env() -> Vec<(String, String)> {
    vec![("AH_TASK_ONLY_VAR".to_string(), "task-value".to_string())]
}

/// The lines of an agent's environment dump that these tests are about (the
/// [`GUARD_ENV_KEYS`] and the task's own variable). A failure shows only these:
/// the rest is the test runner's environment, which can hold credentials.
fn guard_relevant(received: &str) -> String {
    received
        .lines()
        .filter(|line| {
            let key = line.split('=').next().unwrap_or_default();
            GUARD_ENV_KEYS.contains(&key) || key == "AH_TASK_ONLY_VAR"
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn h5_value(guard: &AgentHarborFsStaticGuard, key: &str) -> Option<String> {
    guard.add_env.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
}

fn assert_strips(guard: &AgentHarborFsStaticGuard, keys: &[&str]) {
    for key in keys {
        assert!(
            guard.remove_keys.iter().any(|k| k == key),
            "the guard must strip the inherited {key}: {guard:?}"
        );
    }
}

/// The remote interpose environment arrives only by inheritance: under the
/// supervisor default the guard refuses, and flags every inherited key.
#[test]
#[serial_test::serial(agentharborfs_static_guard_env)]
fn agentharborfs_static_guard_refuses_inherited_preload_and_socket() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(agent) = build_static_pie(dir.path(), EXIT_ZERO_AGENT) else {
        return;
    };
    let env = ParentEnv::isolated();
    env.set_remote_interpose("LD_PRELOAD", SHIM);
    env.select_hybrid(false);

    let guard = agentharborfs_static_preload_guard(agent.as_os_str(), &unrelated_extra_env())
        .expect("an inherited agentharborfs preload and socket MUST be guarded");
    let error = guard.error.as_deref().unwrap_or_else(|| {
        panic!("under the supervisor default the guard must FAIL LOUD: {guard:?}")
    });
    assert!(
        error.contains("inherited"),
        "the refusal must say the request was inherited (nothing on the launch \
         command shows it): {error}"
    );
    assert_strips(
        &guard,
        &[
            "LD_PRELOAD",
            "AGENTHARBORFS_INTERPOSE_SOCKET",
            "AGENTHARBORFS_INTERPOSE_REMOTE",
            "AGENTHARBORFS_INTERPOSE_ALLOWLIST",
        ],
    );
}

/// The same inherited environment under hybrid: the inherited preload and
/// markers are stripped, and the inherited socket and workspace root become
/// the in-tracee H5 interpose configuration.
#[test]
#[serial_test::serial(agentharborfs_static_guard_env)]
fn agentharborfs_static_guard_translates_inherited_preload_and_socket_under_hybrid() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(agent) = build_static_pie(dir.path(), EXIT_ZERO_AGENT) else {
        return;
    };
    let env = ParentEnv::isolated();
    env.set_remote_interpose("LD_PRELOAD", SHIM);
    env.set("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT", "/inherited/work");
    env.select_hybrid(true);

    let guard = agentharborfs_static_preload_guard(agent.as_os_str(), &unrelated_extra_env())
        .expect("an inherited agentharborfs preload and socket MUST be guarded under hybrid");
    assert!(
        guard.error.is_none(),
        "hybrid must translate, not refuse: {guard:?}"
    );
    assert_eq!(
        h5_value(&guard, "AH_H5_FS_INTERPOSE_SOCKET").as_deref(),
        Some(INHERITED_SOCKET),
        "the inherited socket must reach the in-tracee H5 policy: {guard:?}"
    );
    assert_eq!(
        h5_value(&guard, "AH_H5_FS_INTERPOSE_PREFIX").as_deref(),
        Some("/inherited/work"),
        "the prefix must come from the inherited workspace root: {guard:?}"
    );
    assert_strips(
        &guard,
        &[
            "LD_PRELOAD",
            "AGENTHARBORFS_INTERPOSE_SOCKET",
            "AGENTHARBORFS_INTERPOSE_REMOTE",
            "AGENTHARBORFS_INTERPOSE_ALLOWLIST",
        ],
    );
}

/// The shim arrives by inheritance in `DYLD_INSERT_LIBRARIES`, dyld's insert
/// key, with its socket: refused under the supervisor default, and the key
/// stripped under hybrid, on every platform (neither loader can put the shim
/// into a static agent).
#[test]
#[serial_test::serial(agentharborfs_static_guard_env)]
fn agentharborfs_static_guard_catches_inherited_dyld_insert_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(agent) = build_static_pie(dir.path(), EXIT_ZERO_AGENT) else {
        return;
    };
    for hybrid in [false, true] {
        let env = ParentEnv::isolated();
        env.set(
            "DYLD_INSERT_LIBRARIES",
            "/lib/libagentharborfs_interpose_shim.dylib",
        );
        env.set("AGENTHARBORFS_INTERPOSE_SOCKET", INHERITED_SOCKET);
        env.select_hybrid(hybrid);

        let guard = agentharborfs_static_preload_guard(agent.as_os_str(), &unrelated_extra_env())
            .unwrap_or_else(|| {
                panic!("an inherited DYLD_INSERT_LIBRARIES shim MUST be guarded (hybrid={hybrid})")
            });
        assert_eq!(
            guard.error.is_some(),
            !hybrid,
            "refuse under the supervisor default, translate under hybrid: {guard:?}"
        );
        assert_strips(
            &guard,
            &["DYLD_INSERT_LIBRARIES", "AGENTHARBORFS_INTERPOSE_SOCKET"],
        );
        if hybrid {
            assert_eq!(
                h5_value(&guard, "AH_H5_FS_INTERPOSE_SOCKET").as_deref(),
                Some(INHERITED_SOCKET),
                "{guard:?}"
            );
        }
    }
}

/// `AGENTHARBORFS_INTERPOSE_SOCKET` arrives only by inheritance while the
/// shim preload is explicit: refused under the supervisor default, and under
/// hybrid the inherited socket is the one handed to the H5 policy.
#[test]
#[serial_test::serial(agentharborfs_static_guard_env)]
fn agentharborfs_static_guard_catches_inherited_agentharborfs_socket() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(agent) = build_static_pie(dir.path(), EXIT_ZERO_AGENT) else {
        return;
    };
    let explicit_preload = vec![("LD_PRELOAD".to_string(), SHIM.to_string())];
    for hybrid in [false, true] {
        let env = ParentEnv::isolated();
        env.set("AGENTHARBORFS_INTERPOSE_SOCKET", INHERITED_SOCKET);
        env.select_hybrid(hybrid);

        let guard = agentharborfs_static_preload_guard(agent.as_os_str(), &explicit_preload)
            .unwrap_or_else(|| {
                panic!(
                    "an inherited AGENTHARBORFS_INTERPOSE_SOCKET MUST be guarded (hybrid={hybrid})"
                )
            });
        assert_eq!(
            guard.error.is_some(),
            !hybrid,
            "refuse under the supervisor default, translate under hybrid: {guard:?}"
        );
        assert_strips(&guard, &["LD_PRELOAD", "AGENTHARBORFS_INTERPOSE_SOCKET"]);
        if hybrid {
            assert_eq!(
                h5_value(&guard, "AH_H5_FS_INTERPOSE_SOCKET").as_deref(),
                Some(INHERITED_SOCKET),
                "{guard:?}"
            );
            assert_eq!(
                h5_value(&guard, "AH_H5_FS_INTERPOSE_PREFIX").as_deref(),
                Some("/")
            );
        }
    }
}

/// Negative control: an inherited variable that requests no interposition,
/// and a preload that is not the shim, leave a static agent unguarded.
#[test]
#[serial_test::serial(agentharborfs_static_guard_env)]
fn agentharborfs_static_guard_ignores_unrelated_inherited_env() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(agent) = build_static_pie(dir.path(), EXIT_ZERO_AGENT) else {
        return;
    };
    let env = ParentEnv::isolated();
    env.set(UNRELATED_KEY, "1");
    env.set("LD_PRELOAD", UNRELATED_PRELOAD);
    env.select_hybrid(false);

    let guard = agentharborfs_static_preload_guard(agent.as_os_str(), &unrelated_extra_env());
    assert!(
        guard.is_none(),
        "an unrelated inherited environment must not be guarded: {guard:?}"
    );
}

/// Negative control: an inherited socket with no shim anywhere is configuration,
/// not a request. Hosts that run the AgentHarborFS daemon export it to every
/// process (`nix/nixos-modules/agentharborfs-daemon.nix`), and without the shim
/// no agent, dynamic or static, is interposed, so nothing can leak.
#[test]
#[serial_test::serial(agentharborfs_static_guard_env)]
fn agentharborfs_static_guard_ignores_inherited_socket_without_shim() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(agent) = build_static_pie(dir.path(), EXIT_ZERO_AGENT) else {
        return;
    };
    let env = ParentEnv::isolated();
    env.set("AGENTHARBORFS_INTERPOSE_SOCKET", INHERITED_SOCKET);
    env.set("LD_PRELOAD", UNRELATED_PRELOAD);
    env.select_hybrid(false);

    let guard = agentharborfs_static_preload_guard(agent.as_os_str(), &unrelated_extra_env());
    assert!(
        guard.is_none(),
        "an inherited socket without the shim requests no interposition: {guard:?}"
    );
}

/// End to end through `PtyRunningAgent::spawn`, the seam that applies the
/// guard: with the remote interpose environment only inherited, the launch of
/// a static agent is refused under the supervisor default, before anything runs.
#[tokio::test]
#[serial_test::serial(agentharborfs_static_guard_env)]
async fn agentharborfs_static_guard_spawn_refuses_inherited_interpose_env() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(agent) = build_static_pie(dir.path(), ENV_DUMP_AGENT) else {
        return;
    };
    let dump = dir.path().join("agent-env.txt");
    let env = ParentEnv::isolated();
    env.set_remote_interpose("LD_PRELOAD", SHIM);
    env.select_hybrid(false);

    let spawned = PtyRunningAgent::spawn(
        "static-guard-spawn-refuses",
        &agent,
        &[dump.to_string_lossy().into_owned()],
        &unrelated_extra_env(),
        CommandRedirect::Local,
    );
    match spawned {
        Ok(running) => {
            let _ = tokio::time::timeout(Duration::from_secs(10), running.wait_for_exit()).await;
            let received = std::fs::read_to_string(&dump).unwrap_or_default();
            panic!(
                "a static agent inheriting the interpose environment must not be spawned \
                 under the supervisor default; it ran with:\n{}",
                guard_relevant(&received)
            );
        }
        Err(error) => assert!(
            error.to_string().contains("LEAK"),
            "the refusal must be the guard's: {error:#}"
        ),
    }
    assert!(!dump.exists(), "the agent must not have run");
}

/// End to end under hybrid: the static agent `PtyRunningAgent::spawn` starts
/// receives none of the inherited shim preload or AGENTHARBORFS_* markers (the
/// rest of the inherited preload is kept), and does receive the H5 interpose
/// configuration translated from the inherited socket.
#[tokio::test]
#[serial_test::serial(agentharborfs_static_guard_env)]
async fn agentharborfs_static_guard_spawn_strips_inherited_interpose_env_under_hybrid() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(agent) = build_static_pie(dir.path(), ENV_DUMP_AGENT) else {
        return;
    };
    let dump = dir.path().join("agent-env.txt");
    let env = ParentEnv::isolated();
    env.set_remote_interpose("LD_PRELOAD", &format!("{UNRELATED_PRELOAD}:{SHIM}"));
    env.select_hybrid(true);

    let running = PtyRunningAgent::spawn(
        "static-guard-spawn-strips",
        &agent,
        &[dump.to_string_lossy().into_owned()],
        &unrelated_extra_env(),
        CommandRedirect::Local,
    )
    .unwrap_or_else(|error| panic!("hybrid must translate, not refuse: {error:#}"));
    let code = tokio::time::timeout(Duration::from_secs(10), running.wait_for_exit())
        .await
        .expect("the static agent exits in time")
        .expect("exit code");
    assert_eq!(code, 0, "the env-dump agent must succeed");
    let received = std::fs::read_to_string(&dump).expect("the agent wrote its environment");
    let shown = guard_relevant(&received);
    let value = |key: &str| {
        received
            .lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
            .map(str::to_string)
    };

    for key in [
        "AGENTHARBORFS_INTERPOSE_SOCKET",
        "AGENTHARBORFS_INTERPOSE_REMOTE",
        "AGENTHARBORFS_INTERPOSE_ALLOWLIST",
    ] {
        assert_eq!(
            value(key),
            None,
            "{key} must not reach the static agent:\n{shown}"
        );
    }
    let preload = value("LD_PRELOAD").unwrap_or_default();
    assert!(
        !preload.contains("agentharborfs_interpose"),
        "the inherited shim must not reach the static agent:\n{shown}"
    );
    assert!(
        preload.split(':').any(|entry| entry == UNRELATED_PRELOAD),
        "the rest of the inherited preload is kept:\n{shown}"
    );
    assert_eq!(
        value("AH_H5_FS_INTERPOSE_SOCKET").as_deref(),
        Some(INHERITED_SOCKET),
        "the inherited socket must reach the agent as the H5 socket:\n{shown}"
    );
    assert_eq!(
        value("AH_H5_FS_INTERPOSE_PREFIX").as_deref(),
        Some("/"),
        "{shown}"
    );
    assert_eq!(
        value("AH_TASK_ONLY_VAR").as_deref(),
        Some("task-value"),
        "{shown}"
    );
}
