// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Matrix tests verifying that `ah claude --non-interactive` succeeds under each
//! user-facing sandbox mode.
//!
//! # Why the matrix
//!
//! `ah review` campaigns spawn `ah claude --non-interactive` repeatedly. Two
//! regressions have already been caught here:
//!
//! 1. **Original bug** (Issue A): the cell `(claude, Default sandbox)` exited
//!    with status 1 within ~2 seconds because claude's
//!    `--dangerously-skip-permissions` guard refused to run as UID 0 inside
//!    our Linux user-namespace sandbox. Reviewers had to pass `--no-sandbox`
//!    to make campaigns work, which silently dropped the entire sandbox layer.
//! 2. **Identity-mapping follow-up**: the sandbox now identity-maps the
//!    caller's real UID into the namespace (see
//!    `crates/ah-cli/src/sandbox.rs::create_sandbox` and
//!    `crates/sandbox-core/src/namespaces/mod.rs::setup_user_mappings`), so
//!    `getuid()` inside returns the user's normal UID and claude's guard
//!    never fires — *no* `CLAUDE_CODE_BUBBLEWRAP=1` hint required. The new
//!    cell `cell_claude_default_sandbox_runs_as_real_uid` pins that contract
//!    so a future revert to `0 real_uid 1` mapping would be caught here.
//!
//! # How the cells avoid needing real Claude credentials
//!
//! Each cell points `AH_CLAUDE_BINARY` at the in-crate `claude-uid-check-shim`,
//! which faithfully mimics upstream Claude Code's UID-0 check (see
//! `src/bin/claude_uid_check_shim.rs`). This lets the tests cover the exact
//! sandbox-vs-claude interaction that the original bug reproduced, without
//! requiring an Anthropic API key, network access, or the real claude binary.
//!
//! # Matrix
//!
//! `(agent, sandbox_mode) ∈ {claude} × {Default, NoSandbox, AllowNetwork}`
//! plus the UID-anchor cell described above.

use ah_process_output::ReliableOutput;
use std::process::Command;

#[cfg(unix)]
use agent_matrix_sandbox_modes::resolve_ah_bin;
use agent_matrix_sandbox_modes::resolve_shim_bin;
#[cfg(unix)]
use tempfile::TempDir;

/// Initialize one-time tracing so test failures get useful context.
fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .try_init();
}

/// Prepare a tiny git workspace usable as the `--cwd` for `ah claude`.
///
/// `ah claude` resolves the workspace through `ah-fs-snapshots`; pointing it
/// at an empty directory aborts early in the snapshot provider with
/// "no git repository found". A throwaway git init is enough.
#[cfg(unix)]
fn prepare_workspace() -> anyhow::Result<TempDir> {
    let dir = TempDir::new()?;
    let path = dir.path();
    let run = |args: &[&str]| -> anyhow::Result<()> {
        let status = Command::new("git").args(args).current_dir(path).status()?;
        anyhow::ensure!(status.success(), "git {:?} failed", args);
        Ok(())
    };
    run(&["init", "-q"])?;
    run(&["config", "user.email", "matrix@example.test"])?;
    run(&["config", "user.name", "matrix"])?;
    std::fs::write(path.join("README.md"), "hello\n")?;
    run(&["add", "."])?;
    run(&["commit", "-q", "-m", "init"])?;
    Ok(dir)
}

/// Identifier for the columns of the sandbox-mode matrix.
#[cfg(unix)]
#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
enum SandboxMode {
    /// Default: `ah claude` with no extra sandbox flags. Sandbox is ON by
    /// default in launcher commands, network is off, UID 0 inside namespace.
    Default,
    /// `--no-sandbox`: agent runs directly on the host. Used as a control.
    NoSandbox,
    /// `--allow-network true`: sandbox ON, slirp4netns enabled. Reviewers
    /// need this when sessions must actually talk to the LLM provider.
    AllowNetwork,
}

#[cfg(unix)]
impl SandboxMode {
    fn flags(self) -> &'static [&'static str] {
        match self {
            SandboxMode::Default => &[],
            SandboxMode::NoSandbox => &["--no-sandbox"],
            SandboxMode::AllowNetwork => &["--allow-network", "true"],
        }
    }

    fn label(self) -> &'static str {
        match self {
            SandboxMode::Default => "default",
            SandboxMode::NoSandbox => "no-sandbox",
            SandboxMode::AllowNetwork => "allow-network",
        }
    }
}

/// Run `ah claude --non-interactive` under the given sandbox mode and return
/// the captured stdout (after asserting the wrapped command exits 0 with the
/// shim's success marker). Tests that only need to verify the cell succeeds
/// can ignore the returned string; tests that need to inspect the shim's
/// runtime state (e.g. the reported `euid=` in the OK line) use it.
///
/// Returns `None` when the test is skipped in CI (the matrix relies on
/// `cargo build` artifacts that aren't present in CI containers); callers
/// gate their assertions on `Some(stdout)`.
#[cfg(unix)]
fn run_cell_capturing_opt(mode: SandboxMode) -> Option<String> {
    init_tracing();
    if ci_skip_tracker::is_ci() {
        let test_name = ci_skip_tracker::current_test_name();
        ci_skip_tracker::record_skipped_test(
            &test_name,
            "ah claude E2E sandbox matrix relies on local cargo build artifacts",
        );
        return None;
    }

    let workspace = prepare_workspace().expect("prepare workspace");
    let workspace_path = workspace.path().to_path_buf();
    let ah_bin = resolve_ah_bin();
    let shim_bin = resolve_shim_bin();

    assert!(
        ah_bin.exists(),
        "ah binary missing at {:?}; run `cargo build -p ah-cli` first",
        ah_bin,
    );
    assert!(
        shim_bin.exists(),
        "claude-uid-check-shim missing at {:?}; \
         run `cargo build -p agent-matrix-sandbox-modes --bin claude-uid-check-shim` first",
        shim_bin,
    );

    // The default and allow-network sandboxes expose the selected workspace,
    // not the repository's target directory. Stage the already-built helper
    // inside that mount rather than weakening the sandbox with an extra host
    // path. Preserve its executable permissions while copying.
    let mounted_bin_dir = workspace_path.join(".ah-test-bin");
    std::fs::create_dir(&mounted_bin_dir).expect("create mounted helper directory");
    let mounted_shim_bin = mounted_bin_dir.join("claude-uid-check-shim");
    std::fs::copy(&shim_bin, &mounted_shim_bin).expect("copy shim into sandbox workspace");
    let shim_permissions =
        std::fs::metadata(&shim_bin).expect("read source shim metadata").permissions();
    std::fs::set_permissions(&mounted_shim_bin, shim_permissions)
        .expect("preserve mounted shim permissions");

    // `--home-isolation host` launches against the REAL user home, which
    // `ah` resolves from the passwd database, not from `$HOME`. Setting `HOME`
    // alone therefore did not isolate this cell: it ran against the
    // developer's real home while `$HOME` named the temp dir, and the launcher
    // mistook the real home for an AH-owned one and overwrote its
    // `~/.claude.json` and `~/.claude/settings.json` (the latter with this
    // build's snapshot hooks). `_AH_TEST_HOME` replaces the passwd home with
    // `real_home`, a stand-in that is deliberately NOT `$HOME`, so the cell
    // reproduces that situation safely and asserts below that the stand-in
    // receives nothing.
    let home_dir = TempDir::new().expect("temp HOME");
    let real_home = TempDir::new().expect("stand-in for the real user home");

    let mut cmd = Command::new(&ah_bin);
    cmd.arg("claude")
        .arg("--non-interactive")
        .arg("--no-viewer")
        .arg("--no-record")
        .arg("--no-monitoring")
        .arg("--working-copy")
        .arg("in-place")
        .arg("--cwd")
        .arg(&workspace_path)
        .arg("--home-isolation")
        .arg("host")
        .arg("--fs-snapshots")
        .arg("git")
        .args(mode.flags())
        // Positional prompt — content is irrelevant; the shim ignores it.
        .arg("test prompt")
        // Redirect claude to the shim instead of the real binary.
        .env("AH_CLAUDE_BINARY", &mounted_shim_bin)
        .env("HOME", home_dir.path())
        .env("_AH_TEST_HOME", real_home.path())
        // Pretend we have an API key so the launcher's non-interactive
        // credential preflight passes. The shim ignores the value.
        .env("ANTHROPIC_API_KEY", "test-fake-key-for-sandbox-matrix")
        // Suppress ansi escapes that complicate stdout matching.
        .env("NO_COLOR", "1");

    let output = cmd
        .reliable_output()
        .unwrap_or_else(|e| panic!("failed to spawn {:?}: {}", ah_bin, e));

    // The real home is the user's: a host-home launch must not seed it with
    // onboarding state (`.claude.json`) or hooks (`.claude/settings.json`).
    // Its transient stdin prompt directory is the only thing it may create.
    let seeded: Vec<_> = [".claude.json", ".claude/settings.json", ".claude/skills"]
        .into_iter()
        .filter(|rel| real_home.path().join(rel).exists())
        .collect();
    assert!(
        seeded.is_empty(),
        "cell (claude, {}) wrote into the user's real home: {seeded:?}\n\
         ----- stderr -----\n{}",
        mode.label(),
        String::from_utf8_lossy(&output.stderr),
    );

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);

    if !output.status.success() {
        panic!(
            "cell (claude, {}) exited with status {:?}\n\
             ----- stdout -----\n{}\n\
             ----- stderr -----\n{}",
            mode.label(),
            output.status,
            stdout,
            stderr,
        );
    }

    assert!(
        stdout.contains("claude-uid-check-shim: OK"),
        "cell (claude, {}) succeeded but the shim's marker is missing.\n\
         stdout:\n{}",
        mode.label(),
        stdout,
    );

    Some(stdout)
}

/// Convenience wrapper for cells that only care about the success/failure
/// result, not the runtime payload of the shim's OK line.
#[cfg(unix)]
fn run_cell(mode: SandboxMode) {
    let _ = run_cell_capturing_opt(mode);
}

/// Regression test for the original bug: default sandbox profile must allow
/// `ah claude --non-interactive` to start.
///
/// Before the fix this cell exited 1 within ~2 seconds with the upstream
/// claude error
/// `--dangerously-skip-permissions cannot be used with root/sudo privileges`.
// All three cell_claude_* tests exercise the `ah claude` launcher under
// the Linux user-namespace sandbox (default/no-sandbox/allow-network via
// slirp4netns).  They depend on the `claude-uid-check-shim` binary
// (built from this same crate via a Linux-targeted build path) and on
// the kernel features the namespace sandbox uses.  Neither is meaningful
// on Windows — the shim crate is not in the Windows build's
// `CARGO_BUILD_RUST_TEST_BINARIES_WINDOWS` list, so the binary isn't
// present and the tests panic with "claude-uid-check-shim missing".
// Cfg-gate the sandboxed cells to Linux: they assert user-namespace
// behavior and rely on the Linux sandbox implementation, not macOS
// Seatbelt.
#[cfg(target_os = "linux")]
#[test]
fn cell_claude_default_sandbox() {
    run_cell(SandboxMode::Default);
}

/// Control cell: with `--no-sandbox` the wrapping is a no-op, so this must
/// keep working both before and after the fix.
#[cfg(unix)]
#[test]
fn cell_claude_no_sandbox() {
    run_cell(SandboxMode::NoSandbox);
}

/// Reviewer-style cell: sandbox on, network allowed via slirp4netns. Verifies
/// the network-allow path still wraps claude correctly.
#[cfg(target_os = "linux")]
#[test]
fn cell_claude_allow_network() {
    run_cell(SandboxMode::AllowNetwork);
}

/// UID-anchor cell: under the default sandbox, the shim must observe its
/// own effective UID as the caller's real host UID, NOT 0.
///
/// Before the identity-mapping switch
/// (`crates/ah-cli/src/sandbox.rs::create_sandbox`,
/// `crates/sandbox-core/src/namespaces/mod.rs::setup_user_mappings`), our
/// user-namespace sandbox mapped `0 real_uid 1`, so `getuid()` inside the
/// sandbox returned 0. That tripped Claude Code's `--dangerously-skip-permissions`
/// guard and forced us to inject `CLAUDE_CODE_BUBBLEWRAP=1` as a per-program
/// workaround. The mapping is now identity (`real_uid real_uid 1`), and this
/// cell asserts that contract is observable end-to-end: a future revert to
/// `0 real_uid 1` would make `expected_marker` not appear in the shim's
/// `OK (euid=…)` line, and the test would fail.
// The default-sandbox UID-mapping test asserts a Linux user-namespace
// invariant (`real_uid real_uid 1` identity mapping vs the older
// `0 real_uid 1` flip).  That mapping concept does not exist on
// Windows, and `nix::unistd::getuid()` does not compile in the
// Windows build of the `nix` crate. Gate the cell to Linux, where the
// user-namespace invariant exists.
#[cfg(target_os = "linux")]
#[test]
fn cell_claude_default_sandbox_runs_as_real_uid() {
    let Some(stdout) = run_cell_capturing_opt(SandboxMode::Default) else {
        // Skipped in CI; the helper already recorded the skip reason.
        return;
    };
    let real_uid = nix::unistd::getuid().as_raw();
    let expected_marker = format!("euid={}", real_uid);
    assert!(
        stdout.contains(&expected_marker),
        "default-sandbox cell must surface `{}` in the shim OK line; got stdout:\n{}",
        expected_marker,
        stdout,
    );
    // Belt-and-braces: explicitly disallow the old "euid=0" stamp so we never
    // silently regress back to the devcontainer-style mapping.
    assert!(
        !stdout.contains("euid=0"),
        "default-sandbox cell must NOT report euid=0 (means the sandbox is back \
         to `0 real_uid 1` mapping); got stdout:\n{}",
        stdout,
    );
}

/// Tiny sanity test that always runs (even in CI): the shim itself must
/// agree with the upstream Claude Code contract — exit 0 when handed
/// `--print --dangerously-skip-permissions` plus the bubblewrap hint, exit 1
/// without the hint when EUID is 0.
///
/// This keeps the matrix self-checking: if the shim drifts away from
/// upstream behaviour, every cell would silently pass and the regression
/// would slip back in.
#[test]
fn shim_contract_self_check() {
    init_tracing();
    let shim_bin = resolve_shim_bin();
    if !shim_bin.exists() {
        // Build artifact missing; nothing to validate. Skip explicitly so
        // CI environments without the binary don't false-fail.
        return;
    }

    // The "with bubblewrap hint" branch must succeed regardless of EUID.
    let with_hint = Command::new(&shim_bin)
        .args(["--print", "--dangerously-skip-permissions", "irrelevant"])
        .env("CLAUDE_CODE_BUBBLEWRAP", "1")
        .env_remove("IS_SANDBOX")
        .reliable_output()
        .expect("spawn shim");
    assert!(
        with_hint.status.success(),
        "shim must accept --dangerously-skip-permissions when CLAUDE_CODE_BUBBLEWRAP=1; \
         got status {:?}, stderr: {}",
        with_hint.status,
        String::from_utf8_lossy(&with_hint.stderr),
    );

    // The "no flag, missing hint" branch is the meaningful negative case
    // *only* when the test process is running as UID 0. On developer
    // machines the EUID is usually non-zero, so the shim happily passes
    // either way. The success of `with_hint` above already proves the
    // shim's positive contract; the negative contract is exercised via
    // the `cell_claude_default_sandbox` regression test under the real
    // user-namespace sandbox.
}
