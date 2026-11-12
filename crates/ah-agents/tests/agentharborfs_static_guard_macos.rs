// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SBI-M8 (native-macOS half) — the AgentHarborFS static-binary LEAK guard, proven on
//! macOS against a REAL compiled + signed **DYLD-immune** Mach-O.
//!
//! This is the macOS sibling of the Linux `agentharborfs_static_guard.rs` cell (which
//! proves the guard against a real static-pie ELF). It closes the two real gaps
//! the M8 verification item calls out:
//!
//!   1. the `macho_sniff` unit tests are all synthetic hand-built byte blobs —
//!      none exercise a REAL compiled + code-signed hardened-runtime Mach-O;
//!   2. the guard-fires integration test only existed for Linux — the macOS
//!      guard path (`is_ld_preload_immune_resolving_wrappers` → `macho_sniff`
//!      under `cfg(target_os = "macos")`, consumed by
//!      `agentharborfs_static_preload_guard`) had no test proving it fires.
//!
//! ## The leak this prevents
//!
//! The `--fs-snapshots agentharborfs-interpose` / `ah task --remote` paths inject
//! `DYLD_INSERT_LIBRARIES=<agentharborfs-interpose-shim>` (+ `AGENTHARBORFS_INTERPOSE_SOCKET`)
//! so an agent's file syscalls are forwarded to the AgentHarborFS / remote-FS daemon.
//! But on macOS a **hardened-runtime** (or statically-linked) binary silently
//! ignores `DYLD_*` — the shim never loads and the agent's writes would LEAK to
//! the host FS while the harness believes interposition is active. This is the
//! DYLD-immune macOS agent case referenced by the M8 SSH-remote item, and it is
//! the realistic real-binary case (matches how a hardened/static macOS agent
//! like grok ships). The guard must NEVER let that happen silently: on the
//! supervisor default it FAILS LOUD (no leak) instead of running the agent with
//! a `DYLD_INSERT_LIBRARIES` it silently no-ops.
//!
//! ## HOST-GATED (native, fast, no VM / entitlement / SIP-off)
//!
//! The real body is gated on `#[cfg(target_os = "macos")]`; a
//! `#[cfg(not(target_os = "macos"))]` no-op placeholder keeps the Linux/x86_64
//! build + test run green and byte-identical. It further SKIPS (never fails) if
//! the host `cc` / `codesign` toolchain is unavailable, or if the produced
//! hardened binary does not actually carry the runtime flag (verified with
//! `codesign -dvvv` before asserting, so the classifier is proven on a
//! genuinely-hardened real binary, not a mislabeled one).
//!
//! @tag ah-agents sbi static-binary-command-interception m8 macos host-gated
//! @spec specs/Static-Binary-Command-Interception.md

#![allow(clippy::disallowed_methods)] // eprintln! for test progress visibility

#[cfg(target_os = "macos")]
mod macos {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use ah_agents::pty_running_agent::agentharborfs_static_preload_guard;

    /// On macOS the file-interpose injection vector is `DYLD_INSERT_LIBRARIES`.
    const PRELOAD_VAR: &str = "DYLD_INSERT_LIBRARIES";

    fn tool_available(tool: &str) -> bool {
        use ah_process_output::ReliableOutput;
        Command::new(tool)
            .arg("--version")
            .reliable_output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    /// `codesign` has no `--version`; probe with `--help` (exit status only).
    fn codesign_available() -> bool {
        use ah_process_output::ReliableOutput;
        Command::new("codesign")
            .arg("--help")
            .reliable_output()
            .map(|o| o.status.success() || o.status.code().is_some())
            .unwrap_or(false)
    }

    /// Compile a trivial C program to a native arm64 Mach-O via the host `cc`.
    fn compile_c(dir: &Path, name: &str) -> Option<PathBuf> {
        use ah_process_output::ReliableOutput;
        let src = dir.join(format!("{name}.c"));
        let bin = dir.join(name);
        std::fs::write(&src, "int main(void){return 0;}\n").ok()?;
        let out = Command::new("cc")
            .args(["-O0", "-o"])
            .arg(&bin)
            .arg(&src)
            .reliable_output()
            .ok()?;
        if out.status.success() {
            Some(bin)
        } else {
            eprintln!(
                "SKIP: cc build failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
            None
        }
    }

    /// Sign `bin`. `hardened` adds `-o runtime` so the CodeDirectory carries the
    /// `CS_RUNTIME` (hardened-runtime) flag; otherwise a plain ad-hoc signature.
    fn codesign(bin: &Path, hardened: bool) -> bool {
        use ah_process_output::ReliableOutput;
        let mut cmd = Command::new("codesign");
        cmd.args(["-f", "-s", "-"]);
        if hardened {
            cmd.args(["-o", "runtime"]);
        }
        cmd.arg(bin);
        cmd.reliable_output().map(|o| o.status.success()).unwrap_or(false)
    }

    /// Ask `codesign -dvvv` whether the on-disk signature actually sets the
    /// hardened-runtime flag (the CodeDirectory `flags=…(…,runtime)`), so we
    /// assert the classifier against a genuinely-hardened binary.
    fn codesign_reports_runtime(bin: &Path) -> bool {
        use ah_process_output::ReliableOutput;
        let out = Command::new("codesign").args(["-dvvv"]).arg(bin).reliable_output();
        let Ok(out) = out else { return false };
        // `codesign` prints the CodeDirectory line on stderr.
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        text.lines().filter(|l| l.contains("flags=")).any(|l| l.contains("runtime"))
    }

    /// The agentharborfs-interpose env the remote / sandbox paths inject, using the
    /// native macOS preload var. Presence of a `*agentharborfs_interpose*` value in
    /// `DYLD_INSERT_LIBRARIES` + a non-empty `AGENTHARBORFS_INTERPOSE_SOCKET` is the
    /// signal the guard keys on.
    fn agentharborfs_env() -> Vec<(String, String)> {
        vec![
            (
                PRELOAD_VAR.to_string(),
                "/lib/libagentharborfs_interpose_shim.dylib".to_string(),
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
    fn macos_static_guard_fires_for_hardened_immune_and_noops_for_dynamic() {
        if !tool_available("cc") {
            eprintln!("SKIP: `cc` unavailable — cannot build a real Mach-O fixture.");
            return;
        }
        if !codesign_available() {
            eprintln!("SKIP: `codesign` unavailable — cannot produce a hardened-runtime fixture.");
            return;
        }

        let dir = tempfile::tempdir().expect("tempdir");

        // ---- IMMUNE fixture: real Mach-O + hardened runtime (ignores DYLD_*) ----
        let immune = match compile_c(dir.path(), "hardened_agent") {
            Some(b) => b,
            None => return,
        };
        if !codesign(&immune, /* hardened */ true) {
            eprintln!("SKIP: `codesign -o runtime` failed on the hardened fixture.");
            return;
        }
        // Prove the fixture is GENUINELY hardened before asserting on it: an
        // unhardened binary here would make the classifier assertion vacuous.
        if !codesign_reports_runtime(&immune) {
            eprintln!(
                "SKIP: hardened fixture does not report the runtime flag under `codesign -dvvv` \
                 on this host; refusing to assert against a mislabeled binary."
            );
            return;
        }
        eprintln!("[m8-macos] hardened fixture carries the CS_RUNTIME flag (codesign -dvvv).");

        // ---- NON-IMMUNE control: same program, plain ad-hoc signature ----
        let dynamic = match compile_c(dir.path(), "dynamic_agent") {
            Some(b) => b,
            None => return,
        };
        if !codesign(&dynamic, /* hardened */ false) {
            eprintln!("SKIP: ad-hoc `codesign` failed on the dynamic control.");
            return;
        }
        assert!(
            !codesign_reports_runtime(&dynamic),
            "the dynamic control must NOT carry the hardened-runtime flag; it did"
        );

        // ==== 1. Classifier on the REAL binaries ============================
        assert!(
            ah_static_inject::is_dyld_immune(&immune),
            "a hardened-runtime Mach-O must be classified DYLD-immune (DYLD_* ignored)"
        );
        let immune_info =
            ah_static_inject::parse_macho_info(&std::fs::read(&immune).expect("read immune"))
                .expect("immune parses as Mach-O");
        assert!(
            immune_info.hardened_runtime,
            "parse_macho_info must detect CS_RUNTIME on the real hardened binary: {immune_info:?}"
        );
        assert!(
            immune_info.is_dyld_immune(),
            "MachoInfo::is_dyld_immune must agree: {immune_info:?}"
        );

        assert!(
            !ah_static_inject::is_dyld_immune(&dynamic),
            "a plain dynamic ad-hoc-signed Mach-O must be classified NOT immune"
        );
        let dyn_info =
            ah_static_inject::parse_macho_info(&std::fs::read(&dynamic).expect("read dynamic"))
                .expect("dynamic parses as Mach-O");
        assert!(
            dyn_info.has_dylinker && !dyn_info.hardened_runtime,
            "the control is dynamic (has dylinker) and NOT hardened: {dyn_info:?}"
        );

        // The wrapper-resolving classifier the guard actually calls agrees.
        assert!(
            ah_static_inject::is_ld_preload_immune_resolving_wrappers(&immune),
            "the guard's classifier must see the hardened binary as immune"
        );
        assert!(
            !ah_static_inject::is_ld_preload_immune_resolving_wrappers(&dynamic),
            "the guard's classifier must see the dynamic control as NOT immune"
        );

        // ==== 2. The GUARD itself =========================================
        // Force the supervisor default (NOT hybrid) so an immune agent MUST make
        // the guard fail loud.
        // SAFETY: single-threaded test; no other threads read this env.
        unsafe {
            std::env::remove_var("AH_STATIC_SYSCALL_INTERCEPTION_METHOD");
            std::env::remove_var("AH_STATIC_INTERCEPT");
        }

        // Immune agent → the guard ENGAGES (Some) and FAILS LOUD (error set),
        // never a silent pass. And the no-op DYLD_INSERT_LIBRARIES + stale
        // AGENTHARBORFS_* markers are stripped so the agent never carries an injection
        // it silently ignores while we claim interposition.
        let guard = agentharborfs_static_preload_guard(immune.as_os_str(), &agentharborfs_env())
            .expect("a DYLD-immune (hardened) macOS agent with an agentharborfs preload MUST be guarded");
        assert!(
            guard.error.is_some(),
            "under the supervisor default the guard must FAIL LOUD (no silent host leak); got {guard:?}"
        );
        assert!(
            guard.remove_keys.iter().any(|k| k == "AGENTHARBORFS_INTERPOSE_SOCKET"),
            "guard must strip the stale AGENTHARBORFS_INTERPOSE_SOCKET: {guard:?}"
        );
        assert!(
            guard.remove_keys.iter().any(|k| k == PRELOAD_VAR),
            "guard must strip the no-op {PRELOAD_VAR} the immune agent would ignore: {guard:?}"
        );
        eprintln!(
            "[m8-macos] guard FIRED for hardened agent (loud fallback, no leak): {:?}",
            guard.error.as_deref().map(|e| &e[..e.len().min(72)])
        );

        // Dynamic control → no guard needed; normal (byte-identical) path.
        let none = agentharborfs_static_preload_guard(dynamic.as_os_str(), &agentharborfs_env());
        assert!(
            none.is_none(),
            "a normal dynamic macOS agent needs NO guard (the shim loads normally); got {none:?}"
        );
        eprintln!("[m8-macos] no guard for the dynamic control (None), as required.");
        eprintln!("[m8-macos] PASS.");
    }
}

// On a non-macOS host the macOS guard path does not exist (the Mach-O sniff is
// only consulted under `cfg(target_os = "macos")`), and building a hardened
// Mach-O requires the Apple toolchain. Compile a no-op stub so the Linux/x86_64
// build + test run stays green and byte-identical — never regress non-macOS.
#[cfg(not(target_os = "macos"))]
#[test]
fn macos_static_guard_fires_for_hardened_immune_and_noops_for_dynamic() {
    // Intentionally empty: the macOS DYLD-immune guard cell needs an Apple host.
}
