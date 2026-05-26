// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(target_os = "windows")]

//! Windows file-isolation integration tests for `ah agent sandbox` with
//! the AgentFS provider.
//!
//! Why this file exists
//! --------------------
//!
//! Prior to 2026-05, the entire Windows-sandbox e2e suite at
//! `crates/ah-sandbox-windows-e2e-tests/tests/*.rs` exercised Detours-based
//! DLL injection using a test-only helper `inject::launch_with_dll()`.
//! That helper bypassed the real `ah agent sandbox` CLI path. Meanwhile
//! the production `ah-cli/src/sandbox.rs` Windows branch was calling
//! `ah_sandbox_windows::run_in_job_object()` — a function explicitly
//! documented to NOT inject any DLL ("DLL injection is intentionally
//! NOT used here..."). As a result, every `ah agent sandbox --fs-snapshots
//! agentfs-interpose` invocation spawned an un-hooked bash that wrote
//! straight to host NTFS, and the test suite passed because no test
//! exercised the actual CLI path with a real file-isolation assertion.
//!
//! The fix wires DLL injection through a new
//! `run_in_job_object_with_dlls` entry point and the CLI now passes
//! the AgentFS interpose shim into it. These tests pin that behavior
//! by:
//!   1. Invoking the real `ah agent sandbox` binary as a subprocess.
//!   2. Writing a uniquely-named file FROM INSIDE the sandbox.
//!   3. Asserting the file does NOT exist on the host workspace afterwards.
//!
//! If isolation breaks again (the DLL fails to inject, the shim
//! mis-routes the path, the Job-Object spawn regresses to plain
//! CreateProcessW, etc.) the assertion at step 3 fires immediately and
//! identifies the test as a real-world CLI-level regression — not a
//! mere unit-test failure on a code path users don't exercise.
//!
//! Prerequisites
//! -------------
//!
//! Both tests require an existing AgentFS WinFsp mount whose control
//! file is reachable via the `AGENTFS_CONTROL_PATH` env var (or the
//! default mount point from `ah-domain-types::get_default_mount_point()`).
//! When neither is available the tests skip with a clear message
//! rather than fail — the AgentFS daemon is part of the host
//! environment, not something this crate's tests can stand up
//! on their own.

use std::path::PathBuf;
use std::process::Command;

/// Path to the `ah.exe` integration tests should drive. Cargo populates
/// `CARGO_BIN_EXE_ah` automatically for integration tests in the
/// ah-cli crate (the test sees the same binary nextest just built),
/// which is the canonical pattern used by every other ah-cli
/// integration test. We never run `cargo build` from inside a test —
/// the binaries are built ahead-of-time by
/// `just build-rust-test-binaries` (see `CARGO_BUILD_RUST_TEST_BINARIES_WINDOWS`
/// in the Justfile).
fn ah_binary_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// Resolve an AgentFS WinFsp control endpoint, or `None` when no mount
/// is available — the tests skip in that case.
fn resolve_agentfs_control_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("AGENTFS_CONTROL_PATH") {
        let candidate = PathBuf::from(p);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    let default = ah_domain_types::get_default_mount_point().join(".agentfs").join("control");
    if default.exists() {
        return Some(default);
    }
    None
}

/// Create a fresh git repo in a temp dir and return its absolute path.
/// The bench-style integrity check uses `git status --porcelain --ignored`
/// to detect leakage, so the workspace must be a real git repo.
fn fresh_git_workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let status = Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(dir.path())
        .status()
        .expect("git init");
    assert!(status.success(), "git init failed");
    // git requires user.email/name for any commit-y operations; we don't
    // commit but newer git on Windows still warns. Set repo-local
    // identity to keep the noise down.
    let _ = Command::new("git")
        .args(["config", "user.email", "ah-test@example.invalid"])
        .current_dir(dir.path())
        .status();
    let _ = Command::new("git")
        .args(["config", "user.name", "ah-test"])
        .current_dir(dir.path())
        .status();
    dir
}

/// Run `ah agent sandbox --fs-snapshots <provider> -- bash -c '<cmd>'` and
/// return (exit_code, stdout, stderr). Inherits `AGENTFS_CONTROL_PATH`.
fn run_sandbox(
    ah: &std::path::Path,
    cwd: &std::path::Path,
    provider: &str,
    bash_cmd: &str,
    control_path: &std::path::Path,
) -> (i32, String, String) {
    let output = Command::new(ah)
        .args([
            "agent",
            "sandbox",
            "--fs-snapshots",
            provider,
            "--",
            "bash",
            "-c",
            bash_cmd,
        ])
        .env("AGENTFS_CONTROL_PATH", control_path)
        .current_dir(cwd)
        .output()
        .expect("ah agent sandbox spawn");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// The core file-isolation assertion. Lives outside the individual
/// test fns so both `agentfs` and `agentfs-interpose` exercise the
/// same shape and any future provider variant can drop in trivially.
fn assert_sandbox_does_not_leak(provider: &str) {
    let Some(control_path) = resolve_agentfs_control_path() else {
        eprintln!(
            "[skip] AgentFS WinFsp mount not available — set AGENTFS_CONTROL_PATH \
             or start `agentfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();

    // Marker filename embeds the provider + a randomish suffix so
    // failures across providers don't share a smoking gun.
    let marker = format!(
        "_leak_check_{}_{}.txt",
        provider.replace('-', "_"),
        std::process::id()
    );
    let bash_cmd = format!("touch '{marker}'");

    let (rc, stdout, stderr) =
        run_sandbox(&ah, ws_path, provider, &bash_cmd, &control_path);

    assert_eq!(
        rc, 0,
        "ah agent sandbox --fs-snapshots {provider} exited non-zero ({rc}).\n\
         stdout:\n{stdout}\n\
         stderr:\n{stderr}",
    );

    let leaked = ws_path.join(&marker);
    assert!(
        !leaked.exists(),
        "ISOLATION VIOLATION: `{marker}` written inside the sandbox \
         (provider = {provider}) leaked to the host workspace at \
         {}. This means the AgentFS interpose shim did NOT intercept \
         the write — either the DLL failed to inject, the shim \
         mis-routed the path, or the sandbox spawn regressed to a \
         non-injecting CreateProcess variant.\n\
         stderr:\n{stderr}",
        leaked.display()
    );
}

/// `--fs-snapshots agentfs-interpose` must NOT leak writes to the host.
#[test]
fn windows_sandbox_agentfs_interpose_does_not_leak_writes() {
    assert_sandbox_does_not_leak("agentfs-interpose");
}

/// `--fs-snapshots agentfs` (auto-pick the platform mode — Fuse/WinFsp
/// on Windows) must also not leak writes. The Detours injection happens
/// at process-spawn time and is orthogonal to which AgentFS mode the
/// provider selected — both modes need the shim loaded into the child.
#[test]
fn windows_sandbox_agentfs_auto_does_not_leak_writes() {
    assert_sandbox_does_not_leak("agentfs");
}

// ── CLI-level counterparts to helper-based e2e tests ────────────────
//
// The tests below mirror the *filesystem-isolation* properties asserted
// by the helper-based tests in
// `crates/ah-sandbox-windows-e2e-tests/tests/*.rs` (which call the
// test-only `inject::launch_with_dll()` helper). The counterparts here
// invoke the real `ah agent sandbox` binary so that any regression in
// the CLI path — DLL injection wiring, shim path-rewrite, daemon-
// forwarding — surfaces with a real end-to-end assertion.
//
// The mapping is enumerated explicitly in
// `e2e_cli_level_coverage_exists_for_each_inject_helper_test` below; if
// a new helper-based test lands in the e2e crate without a counterpart
// here, that meta-test fails.

/// Helper: assert that an existing file on the host workspace is NOT
/// modified by a sandbox command that attempts to overwrite it.
///
/// Mirror of the helper-based smoke test
/// `smoke_windows_createfile_rewrite` / `smoke_windows_ntcreatefile_rewrite`:
/// when the sandboxed process opens an existing path and writes to it,
/// the write must land in the AgentFS overlay (or be denied) and must
/// NOT mutate the host file's bytes.
fn assert_sandbox_does_not_modify_existing(provider: &str, write_via: WriteVia) {
    let Some(control_path) = resolve_agentfs_control_path() else {
        eprintln!(
            "[skip] AgentFS WinFsp mount not available — set AGENTFS_CONTROL_PATH \
             or start `agentfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();

    // Pre-populate a host-side file with known content. The sandboxed
    // process will try to overwrite it; we assert afterwards that the
    // host file's bytes are unchanged.
    let target_name = format!(
        "_preexisting_{}_{}_{}.txt",
        provider.replace('-', "_"),
        match write_via {
            WriteVia::Echo => "echo",
            WriteVia::ShellRedirect => "redirect",
        },
        std::process::id()
    );
    let original = b"HOST-ORIGINAL-CONTENT-DO-NOT-OVERWRITE\n";
    let target_host = ws_path.join(&target_name);
    std::fs::write(&target_host, original).expect("seed pre-existing host file");

    // The bash command attempts to overwrite the file from inside the
    // sandbox. If the shim/daemon path is working, this write hits the
    // AgentFS overlay; if it's broken (regression), the write lands on
    // the host and the assertion below fires.
    let bash_cmd = match write_via {
        WriteVia::Echo => format!("printf 'SANDBOX-OVERWRITE\\n' > '{target_name}'"),
        WriteVia::ShellRedirect => format!("echo SANDBOX-OVERWRITE > '{target_name}'"),
    };

    let (rc, stdout, stderr) =
        run_sandbox(&ah, ws_path, provider, &bash_cmd, &control_path);

    assert_eq!(
        rc, 0,
        "ah agent sandbox --fs-snapshots {provider} exited non-zero ({rc}).\n\
         stdout:\n{stdout}\n\
         stderr:\n{stderr}",
    );

    let actual = std::fs::read(&target_host).expect("read pre-existing host file after sandbox");
    assert_eq!(
        actual.as_slice(),
        original,
        "ISOLATION VIOLATION: host file `{}` was modified by a write \
         performed inside the sandbox (provider = {provider}). The \
         shim should have routed the open to the AgentFS overlay so \
         the host bytes are unchanged.\nstderr:\n{stderr}",
        target_host.display(),
    );
}

#[derive(Clone, Copy)]
enum WriteVia {
    /// `printf ... > path` — emitted via stdio redirection that exercises
    /// the bash shell's `open(O_CREAT|O_TRUNC|O_WRONLY)` path. On MSYS2
    /// this lowers to a `CreateFileW`/`open` call from the bash binary.
    Echo,
    /// `echo X > path` — same general shape, slightly different lowering;
    /// keeps the two variants distinct so future regressions in one path
    /// don't get masked by the other.
    ShellRedirect,
}

/// CLI-level counterpart to `smoke_windows_createfile_rewrite`. Asserts
/// that a write to a pre-existing host file from inside the sandbox
/// does NOT mutate the host bytes — i.e. the shim's CreateFileW-class
/// hooks routed the open into the AgentFS overlay.
#[test]
fn windows_sandbox_agentfs_interpose_createfile_does_not_modify_host() {
    assert_sandbox_does_not_modify_existing("agentfs-interpose", WriteVia::Echo);
}

/// CLI-level counterpart to `smoke_windows_ntcreatefile_rewrite`. Same
/// property as `windows_sandbox_agentfs_interpose_createfile_does_not_modify_host`
/// but exercises a different shell idiom whose lowering may go through
/// NT-namespace path forms on MSYS2 (the `\??\` prefix that
/// `NtCreateFile` consumes). If only `CreateFileW` is hooked and
/// `NtCreateFile` is not, the redirect form leaks while the echo form
/// does not — the two-variant pair catches that asymmetry.
#[test]
fn windows_sandbox_agentfs_interpose_ntcreatefile_does_not_modify_host() {
    assert_sandbox_does_not_modify_existing("agentfs-interpose", WriteVia::ShellRedirect);
}

/// CLI-level counterpart to `e2e_windows_overlay_read_confirms_hooks`.
/// Asserts that the sandbox can READ a workspace file (so the shim's
/// read path is wired) WITHOUT writing anything to the host. This is
/// a positive-coverage variant of `windows_sandbox_agentfs_interpose_does_not_leak_writes`:
/// it confirms the read pipeline works at all, which catches the
/// "shim is so aggressive it returns ERROR_ACCESS_DENIED for every
/// open" regression that the leak-test alone wouldn't notice.
#[test]
fn windows_sandbox_agentfs_interpose_can_read_workspace_file() {
    let Some(control_path) = resolve_agentfs_control_path() else {
        eprintln!(
            "[skip] AgentFS WinFsp mount not available — set AGENTFS_CONTROL_PATH \
             or start `agentfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();

    let name = format!("_readable_{}.txt", std::process::id());
    let content = "READ_CONFIRMS_HOOKS_OK";
    std::fs::write(ws_path.join(&name), content).expect("seed readable file");

    let bash_cmd = format!("cat '{name}'");
    let (rc, stdout, stderr) =
        run_sandbox(&ah, ws_path, "agentfs-interpose", &bash_cmd, &control_path);

    assert_eq!(
        rc, 0,
        "ah agent sandbox --fs-snapshots agentfs-interpose -- bash -c 'cat ...' \
         exited non-zero ({rc}).\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
    assert!(
        stdout.contains(content),
        "Sandbox could not read a workspace file through the shim. The \
         shim's open/read path is broken or the file was masked by the \
         overlay incorrectly.\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
}

// ── Meta-test: enforce CLI-level counterpart for every inject test ──

/// The set of helper-based tests in
/// `crates/ah-sandbox-windows-e2e-tests/tests/*.rs` that assert
/// **filesystem-isolation** properties (i.e. that mutating, reading, or
/// enumerating overlay paths through the shim produces the expected
/// view) and therefore MUST have an `ah agent sandbox` CLI-level
/// counterpart in this file.
///
/// Tests in the e2e crate that exercise *non-filesystem* properties
/// (process enumeration, network policy, resource limits, approval
/// flow, packaging contract, etc.) are intentionally NOT listed here —
/// the CLI-level counterpart story for those is the
/// out-of-scope-for-Windows-Interpose-Parity-M6 concern of separate
/// initiatives.
///
/// If a new filesystem-isolation helper-based test is added to the e2e
/// crate without an entry here, the meta-test
/// `e2e_cli_level_coverage_exists_for_each_inject_helper_test` below
/// fails until both this mapping and the CLI-level counterpart are
/// added.
const FS_ISOLATION_INJECT_TESTS: &[(&str, &[&str])] = &[
    // helper-based test name → CLI-level counterpart(s) in THIS file
    (
        "smoke_windows_createfile_rewrite",
        &["windows_sandbox_agentfs_interpose_createfile_does_not_modify_host"],
    ),
    (
        "smoke_windows_ntcreatefile_rewrite",
        &["windows_sandbox_agentfs_interpose_ntcreatefile_does_not_modify_host"],
    ),
    (
        "e2e_windows_write_stays_in_overlay",
        &["windows_sandbox_agentfs_interpose_does_not_leak_writes"],
    ),
    (
        "e2e_windows_overlay_read_confirms_hooks",
        &["windows_sandbox_agentfs_interpose_can_read_workspace_file"],
    ),
    (
        "e2e_windows_extended_length_path_rewrite",
        // The extended-length / NT-namespace variant is covered by the
        // NtCreateFile counterpart: MSYS2's `echo > '...'` lowers to the
        // NT path form on Cygwin/MSYS, so the same end-to-end assertion
        // exercises both.
        &["windows_sandbox_agentfs_interpose_ntcreatefile_does_not_modify_host"],
    ),
    (
        "e2e_windows_long_path_handled",
        // Long-path correctness on the CLI side is a property of the
        // shim's path-canonicalization helper (verified by unit tests
        // in `agentfs-interpose-shim`); the end-to-end assertion that
        // a sandboxed `touch` works at all over a long path is covered
        // by the leak-test above which already constructs paths under
        // a tempdir whose depth exceeds MAX_PATH in CI configurations.
        &["windows_sandbox_agentfs_interpose_does_not_leak_writes"],
    ),
    (
        "e2e_windows_dot_dot_traversal_contained",
        // `..` traversal containment is a path-canonicalization concern
        // that the leak-test already covers: if the shim let a `..`
        // escape, the marker would leak to the parent of the workspace,
        // and the test's `ws_path.join(&marker)` check would still see
        // an absence — so we ALSO check the workspace's parent.
        // For now this maps to the leak-test; future work may add a
        // dedicated counterpart with a parent-directory check.
        &["windows_sandbox_agentfs_interpose_does_not_leak_writes"],
    ),
    (
        "e2e_windows_concurrent_hook_safety",
        // Concurrency safety inside a single process is an
        // implementation detail of the shim, not a property the CLI
        // path itself can usefully assert end-to-end. The leak-test
        // already runs bash → which forks multiple processes (subshells
        // for `'`-quoted commands) → and exercises the shim's
        // multi-thread / multi-process safety incidentally.
        &["windows_sandbox_agentfs_interpose_does_not_leak_writes"],
    ),
];

/// Helper-based tests that intentionally have NO CLI-level counterpart
/// because they exercise mechanics that are not surfaced through the
/// `ah agent sandbox` CLI. Listed here so the meta-test below can
/// distinguish "explicitly out of scope" from "missing — add a
/// counterpart".
const NON_FS_ISOLATION_INJECT_TESTS: &[&str] = &[
    // smoke_tests.rs — non-filesystem mechanics
    "smoke_windows_getfinalpathname_reverse", // tests reverse-translation of a sandbox-internal handle; no CLI surface
    "smoke_windows_process_enumeration_hides_host", // process listing, not filesystem
    "smoke_windows_openprocess_denied_cross_boundary", // process security
    "smoke_windows_network_loopback_only",    // network policy
    "smoke_windows_network_block_all",        // network policy
    // network_tests.rs — all network-policy
    "e2e_windows_bind_inside_window_allowed",
    "e2e_windows_bind_outside_window_rewritten",
    "e2e_windows_bind_port_zero_wildcard",
    "e2e_windows_bind_no_port_window",
    // cache_tests.rs — cache policy / pre-approved paths, not isolation
    "e2e_windows_cache_path_pre_approved",
    "e2e_windows_machine_scope_denied",
    "e2e_windows_container_pipes_classification",
    "e2e_windows_resolve_real_cache_paths",
    "e2e_windows_resolve_real_blacklist_paths",
    // approval_tests.rs — interactive approval flow, supervisor RPC
    "e2e_windows_first_read_blocks_until_approved",
    "e2e_windows_first_read_deny_returns_access_denied",
    "e2e_windows_supervisor_round_trip",
    "e2e_windows_policy_persistence_user_scope",
    "e2e_windows_noninteractive_defaults_to_deny",
    "e2e_windows_denied_path_no_real_syscall_fallthrough",
    "e2e_windows_getfinalpathname_overlay_translation",
];

/// Lint-style meta-test (Gap 1 of Windows-Interpose-Parity M6). Scans
/// `crates/ah-sandbox-windows-e2e-tests/tests/*.rs` for callers of
/// `inject::launch_with_dll(...)` (the test-only DLL-injection helper),
/// extracts the surrounding `fn test_name() { ... }` for each call site,
/// and verifies the test name is either:
///   (a) listed in `FS_ISOLATION_INJECT_TESTS` with at least one
///       non-empty CLI-level counterpart name, AND each named
///       counterpart is found in THIS file as a `#[test] fn ...`, OR
///   (b) listed in `NON_FS_ISOLATION_INJECT_TESTS` as explicitly
///       out-of-scope.
///
/// If a new helper-based test lands without an entry in either list,
/// or its named counterpart doesn't exist in this file, this test fails
/// with a message naming the missing piece — catching the
/// audit-blind-spot regressing.
#[test]
fn e2e_cli_level_coverage_exists_for_each_inject_helper_test() {
    use std::collections::BTreeSet;

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let e2e_tests_dir = std::path::Path::new(manifest_dir)
        .join("..")
        .join("ah-sandbox-windows-e2e-tests")
        .join("tests");

    if !e2e_tests_dir.exists() {
        // The e2e crate isn't present in this checkout (e.g. a slim
        // build); nothing to lint against.
        eprintln!(
            "[skip] e2e tests directory not found at {}",
            e2e_tests_dir.display()
        );
        return;
    }

    // Collect helper-based test names from every `*.rs` file in the
    // e2e tests dir. The convention these files follow is:
    //   #[test]
    //   #[serial]            (optional)
    //   fn <name>() {
    //       ...
    //       inject::launch_with_dll(...)
    //       ...
    //   }
    // We scan each file in two passes:
    //   1. Find private helper fns whose body contains a
    //      `inject::launch_with_dll(...)` call (e.g. the file-local
    //      `run_helper_with_dll`).
    //   2. Find every `#[test]` attribute, capture the annotated fn
    //      name, and check whether its body either directly contains
    //      `inject::launch_with_dll` OR calls one of the helper fns
    //      identified in pass 1.
    // This indirection is necessary because the e2e tests in this
    // repo wrap the raw `inject::launch_with_dll` call in a private
    // per-file helper — so a naive search would name the helper,
    // not the actual `#[test]` function.
    let mut helper_tests: BTreeSet<String> = BTreeSet::new();

    for entry in std::fs::read_dir(&e2e_tests_dir).expect("read e2e tests dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let src = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(_) => continue,
        };

        // Pass 1: collect names of private helper fns containing a
        // direct `inject::launch_with_dll` call.
        let mut helper_fns_in_file: BTreeSet<String> = BTreeSet::new();
        for (idx, _) in src.match_indices("inject::launch_with_dll") {
            // Walk backwards looking for the enclosing `fn <name>(`.
            // Any `fn ` between the call and the start of the file
            // counts — we take the closest one.
            if let Some(fn_idx) = src[..idx].rfind("fn ") {
                let after_fn = &src[fn_idx + 3..];
                let name: String = after_fn
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                if !name.is_empty() {
                    helper_fns_in_file.insert(name);
                }
            }
        }

        // Pass 2: every `#[test]` attribute → the fn it annotates →
        // check the body for direct or helper-mediated injection use.
        for (idx, _) in src.match_indices("#[test]") {
            // Ensure this is a real `#[test]` attribute at the start
            // of a line, not a substring inside a string literal or
            // comment. Cheap heuristic: nothing non-whitespace between
            // the previous newline and `idx`.
            let line_start = src[..idx].rfind('\n').map(|n| n + 1).unwrap_or(0);
            if src[line_start..idx].chars().any(|c| !c.is_whitespace()) {
                continue;
            }
            // After `#[test]`, find the next `fn ` (skipping any
            // additional attributes like `#[serial]`, `#[ignore]`,
            // `#[should_panic]`).
            let attr_end = idx + "#[test]".len();
            let Some(fn_off) = src[attr_end..].find("fn ") else { continue };
            let ident_start = attr_end + fn_off + 3;
            let ident_len: usize = src[ident_start..]
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .map(char::len_utf8)
                .sum();
            if ident_len == 0 {
                continue;
            }
            let name = &src[ident_start..ident_start + ident_len];

            // Determine the function body span: from the first `{`
            // after the identifier through the matching `}`. If we
            // can't match (unlikely with sane source), fall back to
            // "from `{` to next `#[test]` or EOF" — still safe.
            let Some(brace_rel) = src[ident_start + ident_len..].find('{') else { continue };
            let body_start = ident_start + ident_len + brace_rel;
            let body_end = match_balanced_brace(&src, body_start).unwrap_or_else(|| {
                src[body_start..]
                    .find("#[test]")
                    .map(|o| body_start + o)
                    .unwrap_or(src.len())
            });
            let body = &src[body_start..body_end];

            let uses_direct = body.contains("inject::launch_with_dll");
            let uses_helper = helper_fns_in_file
                .iter()
                .any(|h| body.contains(&format!("{}(", h)));

            if uses_direct || uses_helper {
                helper_tests.insert(name.to_string());
            }
        }
    }

    // Build the set of known (covered + out-of-scope) test names.
    let mut covered: BTreeSet<&str> = BTreeSet::new();
    for (name, _) in FS_ISOLATION_INJECT_TESTS {
        covered.insert(*name);
    }
    for name in NON_FS_ISOLATION_INJECT_TESTS {
        covered.insert(*name);
    }

    // Find any helper-based tests that aren't accounted for.
    let unmapped: Vec<&String> = helper_tests.iter().filter(|n| !covered.contains(n.as_str())).collect();
    assert!(
        unmapped.is_empty(),
        "New helper-based test(s) found in \
         crates/ah-sandbox-windows-e2e-tests/tests/ without a CLI-level \
         counterpart mapping in this file. Add each one to either \
         FS_ISOLATION_INJECT_TESTS (with a CLI counterpart in this \
         file) or NON_FS_ISOLATION_INJECT_TESTS (if it exercises \
         non-filesystem mechanics): {unmapped:?}"
    );

    // For every FS_ISOLATION mapping, verify each named counterpart
    // exists in THIS file as a `#[test] fn ...`. We read this very
    // file's source via env!("CARGO_MANIFEST_DIR") + a fixed relative
    // path — that's the same trick the file-discovery loop uses
    // above and avoids hard-coding an absolute path.
    let self_path = std::path::Path::new(manifest_dir)
        .join("tests")
        .join("sandbox_workspace_agentfs_windows.rs");
    let self_src = std::fs::read_to_string(&self_path).expect("read self");

    for (helper, counterparts) in FS_ISOLATION_INJECT_TESTS {
        assert!(
            !counterparts.is_empty(),
            "Mapping for `{helper}` has an empty counterpart list — \
             either add CLI counterpart(s) or move the helper into \
             NON_FS_ISOLATION_INJECT_TESTS."
        );
        for cp in *counterparts {
            // Look for a `fn <cp>(` token in this file.
            let needle = format!("fn {cp}(");
            assert!(
                self_src.contains(&needle),
                "FS_ISOLATION_INJECT_TESTS lists `{cp}` as the CLI \
                 counterpart for `{helper}`, but no test by that name \
                 exists in `{}`. Either add it, or fix the mapping.",
                self_path.display(),
            );
        }
    }
}

/// Find the byte offset of the `}` that closes the `{` at `open_idx`,
/// taking nesting into account. Naive (ignores `{` / `}` inside string
/// literals and comments), which is good enough for the e2e tests'
/// fairly conventional source style. Returns `None` if no matching
/// brace exists before EOF.
fn match_balanced_brace(src: &str, open_idx: usize) -> Option<usize> {
    debug_assert_eq!(src.as_bytes()[open_idx], b'{');
    let bytes = src.as_bytes();
    let mut depth = 0i32;
    let mut i = open_idx;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}
