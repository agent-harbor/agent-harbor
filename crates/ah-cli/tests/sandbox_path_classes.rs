// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-platform sandbox path-class invariants — the executable contract
//! for the six classes from `specs/Sandboxing/Local-Sandboxing-on-
//! Windows.md` §5.2 (the semantics generalise unchanged to Linux and
//! macOS).
//!
//! Each test invokes `ah sandbox` end-to-end with a real bash
//! one-liner exercising one class, then asserts on:
//!
//! 1. **stdout sentinels** — the bash one-liner emits `WRITE_OK:`,
//!    `WRITE_DENIED:`, `READ_OK:`, `READ_DENIED:` so the test can tell
//!    the operation outcome cross-platform without parsing OS-specific
//!    error messages.
//! 2. **post-teardown host state** — for the workspace + cache-overlay
//!    classes, the host directory must show no trace of the write
//!    after the sandbox exits; for the carve-out class, the write
//!    must persist.
//!
//! The tests are cross-platform via `cfg`-gated path-shape helpers
//! ([`platform_path`] etc.) — the test logic itself is one body per
//! class.  The fs-snapshots provider used in each cell is the
//! canonical choice for the host OS ([`canonical_provider`]).
//!
//! ## Why these tests are valuable
//!
//! The path-class invariants from the spec are the contract every
//! sandbox provider (AgentHarborFS-FUSE on Linux, AgentHarborFS-FSKit / interpose
//! on macOS, AgentHarborFS-WinFsp / interpose on Windows) must satisfy.  A
//! provider that silently passes writes through to the host (the WinFsp
//! passthrough regression caught earlier) fails the workspace_cow test
//! at the first assertion.  A provider that lets the agent escape the
//! workspace into unrelated host paths fails the
//! `drive_wide_default_deny_*` test.
//!
//! ## Why these tests will fail today
//!
//! Many of these tests fail on `main` because the implementation is
//! incomplete:
//!
//! * Multi-drive per-process device map (Windows): not installed; the
//!   `drive_wide_default_deny_*` test fails because the agent can write
//!   to arbitrary `C:\…` paths.
//! * Per-branch `PathPolicyConfig` plumbing: the CLI flags `--mount-rw`,
//!   `--overlay`, `--blacklist` aren't wired through to the AgentHarborFS
//!   branch's policy tree end-to-end.
//! * macOS FSKit + Linux FUSE policy enforcement: the VFS-layer
//!   `PathCategory` resolution exists but isn't consulted for writes
//!   on all platforms.
//!
//! That's the point.  These tests pin the spec; the implementation
//! catches up to them.
//!
//! ## Per-OS test crate that exists alongside this one
//!
//! `crates/ah-cli/tests/sandbox_workspace_agentharborfs_{windows,linux,macos}
//! .rs` continue to host OS-specific regression tests that don't
//! generalise (Cygwin fork-replay edge cases, FSKit init quirks, etc.).
//! This file is the cross-platform contract that every platform must
//! satisfy.

#![allow(clippy::expect_used)]

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// Deadline-bounded child waits, shared with the per-OS sandbox suites.
#[path = "common/bounded_command.rs"]
mod bounded_command;
#[path = "common/user_profile.rs"]
mod user_profile;

// ===== Cross-platform fixtures =====

/// The canonical fs-snapshots provider for the host OS.
fn canonical_provider() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        // The WinFsp transport.  CLI accepts `agentharborfs` as the canonical
        // name and treats it as the WinFsp variant on Windows.
        "agentharborfs"
    }
    #[cfg(target_os = "linux")]
    {
        "agentharborfs-fuse"
    }
    #[cfg(target_os = "macos")]
    {
        "agentharborfs-interpose"
    }
}

/// Locate the `ah` binary.  Built by `just test-rust-package ah-cli`
/// before the test runs.
fn ah_binary() -> PathBuf {
    if let Ok(p) = std::env::var("AH_CLI_BINARY") {
        let p = PathBuf::from(p);
        if p.exists() {
            return p;
        }
    }
    let exe = if cfg!(windows) { "ah.exe" } else { "ah" };
    // The `ah` binary built by the same `cargo build` lives in the cargo
    // output directory `<target>/<profile>/`. This test binary lives in
    // `<target>/<profile>/deps/`, so the binary is the grandparent of
    // `current_exe()` joined with `ah`. Resolve it that way first, because
    // nextest runs each test with its working directory set to the crate
    // manifest dir (`crates/ah-cli`), not the workspace root — so the
    // workspace-root-relative `target/...` paths below only resolve when a
    // test is invoked directly from the workspace root.
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(deps_dir) = exe_path.parent() {
            // `<target>/<profile>/deps/` -> `<target>/<profile>/ah`
            if let Some(profile_dir) = deps_dir.parent() {
                candidates.push(profile_dir.join(exe));
            }
            // Fallback for runners that place the binary next to the test.
            candidates.push(deps_dir.join(exe));
        }
    }
    // Workspace-root-relative fallbacks (direct `cargo test` from the root).
    candidates.push(PathBuf::from("target/release").join(exe));
    candidates.push(PathBuf::from("target/debug").join(exe));
    for candidate in candidates {
        if candidate.exists() {
            return candidate;
        }
    }
    panic!(
        "ah binary not found in target/release, target/debug, or current_exe's parent; \
         set AH_CLI_BINARY to its absolute path"
    );
}

/// Render a `Path` for inclusion in a bash one-liner.  On Windows,
/// MSYS bash accepts forward-slash paths (`C:/Users/…`); on POSIX it's
/// the path verbatim.  Spaces are NOT escaped — tests should keep test
/// paths free of spaces (`tempfile::tempdir` already does).
fn bash_path(p: &Path) -> String {
    let s = p.to_string_lossy().to_string();
    if cfg!(windows) {
        s.replace('\\', "/")
    } else {
        s
    }
}

/// Create a fresh git-initialised workspace in a tempdir.
fn fresh_workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let st = Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(dir.path())
        .status()
        .expect("git init");
    assert!(st.success(), "git init failed");
    let _ = Command::new("git")
        .args(["config", "user.email", "ah-test@example.invalid"])
        .current_dir(dir.path())
        .status();
    let _ = Command::new("git")
        .args(["config", "user.name", "ah-test"])
        .current_dir(dir.path())
        .status();
    // One initial commit so `git status` works clean.
    std::fs::write(dir.path().join("README.md"), "init\n").expect("write README");
    let _ = Command::new("git").args(["add", "README.md"]).current_dir(dir.path()).status();
    let _ = Command::new("git")
        .args(["commit", "--quiet", "-m", "init"])
        .current_dir(dir.path())
        .status();
    dir
}

/// Output of one sandbox invocation, parsed for assertions.
struct SandboxOutput {
    status_code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl SandboxOutput {
    fn assert_sentinel(&self, sentinel: &str) {
        assert!(
            self.stdout.contains(sentinel),
            "expected sentinel {sentinel:?} in stdout.\n\
             stdout:\n{}\n\nstderr:\n{}",
            self.stdout,
            self.stderr
        );
    }
    /// The launch was refused for `key` before its command ran.
    fn assert_refused(&self, key: &str) {
        assert!(
            self.status_code == Some(2)
                && self.stderr.contains(&format!("sandbox.{key} names"))
                && self.stdout.is_empty(),
            "expected a refusal of sandbox.{key} (exit 2, no output of the command), got {:?}.\n\
             stdout:\n{}\n\nstderr:\n{}",
            self.status_code,
            self.stdout,
            self.stderr
        );
    }
    fn assert_no_sentinel(&self, sentinel: &str) {
        assert!(
            !self.stdout.contains(sentinel),
            "unexpected sentinel {sentinel:?} in stdout — the operation \
             succeeded when the spec class says it must be denied.\n\
             stdout:\n{}\n\nstderr:\n{}",
            self.stdout,
            self.stderr
        );
    }
}

/// On Windows, resolve an explicit path to Git Bash so the sandboxed child
/// command runs in an MSYS bash — the AgentHarborFS interpose shim and the WinFsp
/// overlay device map only apply to Win32 processes.  If we let PATH lookup
/// pick the App-Execution-Alias at `C:\Windows\System32\bash.exe` (the WSL
/// launcher), the child bash executes inside the WSL VM, where /mnt/c bypasses
/// the WinFsp mount AND the interpose DLL is not loaded — every path-class
/// enforcement contract this suite pins is silently voided.
#[cfg(windows)]
fn resolve_test_bash() -> String {
    use ah_process_output::ReliableOutput;
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    let wsl_bash = PathBuf::from(&system_root).join("System32").join("bash.exe");
    // Prefer git-adjacent bash.exe (bin/bash.exe or usr/bin/bash.exe).
    if let Ok(git_out) = Command::new("git").arg("--exec-path").reliable_output() {
        if git_out.status.success() {
            if let Ok(exec_path) = String::from_utf8(git_out.stdout) {
                let git_libexec = PathBuf::from(exec_path.trim());
                // git --exec-path returns .../libexec/git-core; walk up to install root.
                if let Some(mingw) = git_libexec.parent().and_then(|p| p.parent()) {
                    if let Some(git_root) = mingw.parent() {
                        for cand in [
                            git_root.join("bin").join("bash.exe"),
                            git_root.join("usr").join("bin").join("bash.exe"),
                        ] {
                            if cand.exists() {
                                return cand.to_string_lossy().into_owned();
                            }
                        }
                    }
                }
            }
        }
    }
    // Fallback: enumerate `where bash` results, skipping the WSL launcher.
    if let Ok(out) = Command::new("where").arg("bash.exe").reliable_output() {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let cand = PathBuf::from(line.trim());
                if cand.to_string_lossy().eq_ignore_ascii_case(&wsl_bash.to_string_lossy()) {
                    continue;
                }
                if cand.exists() {
                    return cand.to_string_lossy().into_owned();
                }
            }
        }
    }
    // Last resort: leave it bare and let the sandbox surface a diagnostic.
    "bash".to_string()
}

#[cfg(not(windows))]
fn resolve_test_bash() -> String {
    "bash".to_string()
}

/// Run `ah sandbox --fs-snapshots <provider> [extra-flags] -- bash -c <cmd>`
/// inside `workspace` and return the captured output.
fn run_sandbox(workspace: &Path, extra_flags: &[(&str, &str)], bash_cmd: &str) -> SandboxOutput {
    let ah = ah_binary();
    let bash = resolve_test_bash();
    let profile = tempfile::tempdir().expect("profile tempdir");
    let mut c = Command::new(&ah);
    sandbox_profile_env(&mut c, profile.path());
    c.arg("sandbox");
    c.arg("--fs-snapshots").arg(canonical_provider());
    for (flag, value) in extra_flags {
        c.arg(flag).arg(value);
    }
    c.arg("--");
    c.arg(&bash).arg("-c").arg(bash_cmd);
    c.current_dir(workspace);
    // Bounded: a plain `output()` waits forever, so a sandbox child blocked on
    // a wedged AgentHarborFS mount would hang this test until nextest's per-test
    // `terminate-after` killed it with no diagnostic. See
    // `tests/common/bounded_command.rs`.
    let out = bounded_command::output_bounded(c);
    SandboxOutput {
        status_code: out.status_code,
        stdout: out.stdout,
        stderr: out.stderr,
    }
}

/// Sentinel-emitting bash helper used by every test's one-liner.
const BASH_HELPERS: &str = r#"
write_op() {
  if (touch "$1") 2>/dev/null; then echo "WRITE_OK:$1"; else echo "WRITE_DENIED:$1"; fi
}
write_to() {
  if (echo "$2" > "$1") 2>/dev/null; then echo "WRITE_OK:$1"; else echo "WRITE_DENIED:$1"; fi
}
read_op() {
  local out
  if out=$(cat "$1" 2>/dev/null); then echo "READ_OK:$1:$out"; else echo "READ_DENIED:$1"; fi
}
"#;

// ===== Skip helpers — provider availability =====

static PROVIDER_PROBE: OnceLock<Result<(), String>> = OnceLock::new();

/// Whether `ah sandbox` applies `--overlay` and `--blacklist` in its default
/// mode here. Linux applies them in the static mode alone and macOS in none, so
/// there the launches below are refused before a workspace is prepared, and
/// need no provider.
const APPLIES_PATH_LISTS: bool = cfg!(windows);

fn skip_if_provider_unavailable(name: &str) -> bool {
    // Bench harness already auto-skips when a provider's prerequisites
    // aren't met; mirror the contract here so the test catalog doesn't
    // hard-fail in environments missing WinFsp / macFUSE / libfuse.
    let probe = PROVIDER_PROBE.get_or_init(probe_provider_availability);
    if let Err(reason) = probe {
        ci_skip_tracker::record_skipped_test(name, reason);
        #[allow(clippy::disallowed_methods)] // test-only skip diagnostic
        {
            eprintln!("[skip {name}] {reason}");
        }
        return true;
    }
    false
}

/// Fail `name` unless the sandbox's workspace provider is available (see
/// [`skip_if_provider_unavailable`] for the tests that may skip).
fn require_provider(name: &str) {
    let probe = PROVIDER_PROBE.get_or_init(probe_provider_availability);
    if let Err(reason) = probe {
        panic!("{name}: the sandbox's workspace provider is unavailable: {reason}");
    }
}

/// Point the per-user state an `ah sandbox` resolves by itself inside
/// `profile`: the AgentHarborFS host it starts takes its spawn lock and
/// session backstore under `%LOCALAPPDATA%\AgentHarbor`
/// ([`user_profile::user_profile_env`]), and before it starts its workload it
/// writes the built-in Extensions into `$AH_HOME/cache/builtin-extensions`,
/// which without `AH_HOME` is the developer's own configuration directory.
///
/// On Linux it also pins the snapshots daemon the sandbox's AgentHarborFS host is
/// asked for (`AH_FS_SNAPSHOTS_DAEMON_SOCKET`) to the one this test process
/// resolves. Under the test runner (`AH_DEV_MODE=1`) the default socket is
/// per worktree, derived from the working directory's git top level
/// (`ah_domain_types::workspace::get_worktree_suffix`); each `ah sandbox` here
/// runs in a fresh temporary repository, which would make it look for a
/// daemon named after that repository, which never exists. The test process
/// runs in this checkout, so it resolves this checkout's test daemon (or the
/// override the caller already set).
fn sandbox_profile_env(command: &mut Command, profile: &Path) {
    let ah_home = profile.join("ah-home");
    std::fs::create_dir_all(&ah_home).expect("create the sandbox's AH_HOME");
    command.env("AH_HOME", ah_home).envs(user_profile::user_profile_env(profile));
    // Linux only: the FUSE host is the daemon's there; the other platforms'
    // providers were not diagnosed with this defect.
    #[cfg(target_os = "linux")]
    command.env(
        "AH_FS_SNAPSHOTS_DAEMON_SOCKET",
        ah_domain_types::get_default_socket_path(),
    );
}

fn probe_provider_availability() -> Result<(), String> {
    let workspace = fresh_workspace();
    let profile = tempfile::tempdir().expect("profile tempdir");
    let mut probe = Command::new(ah_binary());
    sandbox_profile_env(&mut probe, profile.path());
    let probe = probe
        .arg("sandbox")
        .arg("--fs-snapshots")
        .arg(canonical_provider())
        .arg("--")
        .arg("bash")
        .arg("-c")
        .arg("echo AH_SANDBOX_PROVIDER_PROBE")
        .current_dir(workspace.path())
        .reliable_output()
        .map_err(|err| format!("ah binary not runnable: {err}"))?;

    if probe.status.success()
        && String::from_utf8_lossy(&probe.stdout).contains("AH_SANDBOX_PROVIDER_PROBE")
    {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&probe.stderr);
    let stdout = String::from_utf8_lossy(&probe.stdout);
    if provider_prerequisite_error(&stderr) || provider_prerequisite_error(&stdout) {
        return Err(format!(
            "{} provider unavailable for sandbox path-class tests: {}",
            canonical_provider(),
            stderr.trim()
        ));
    }

    panic!(
        "sandbox provider probe failed unexpectedly; status={:?}\nstdout:\n{}\n\nstderr:\n{}",
        probe.status.code(),
        stdout,
        stderr
    );
}

fn provider_prerequisite_error(output: &str) -> bool {
    output.contains("AgentHarborFS FUSE mode explicitly requested but failed")
        || output.contains("AgentHarborFS control file not found")
        || output.contains("Failed to prepare writable workspace with any provider")
        || output.contains("macFUSE is installed")
        || output.contains("libfuse is available")
        || output.contains("WinFSP is installed")
}

// ===== One test per spec §5.2 class =====

/// Spec §5.2: **Workspace** — full overlay; writes inside the sandbox
/// must NOT leak to the host workspace; they're discarded at teardown.
#[test]
fn workspace_cow_writes_dont_leak_to_host() {
    if skip_if_provider_unavailable("workspace_cow_writes_dont_leak_to_host") {
        return;
    }
    let ws = fresh_workspace();
    let cmd = format!("{BASH_HELPERS}\nwrite_to inside-sandbox.txt hello\nls -1 *.txt\n");
    let out = run_sandbox(ws.path(), &[], &cmd);
    out.assert_sentinel("WRITE_OK:inside-sandbox.txt");
    // The write must be visible *inside* the sandbox.
    assert!(
        out.stdout.contains("inside-sandbox.txt"),
        "stdout should show the file inside the sandbox.\nstdout:\n{}",
        out.stdout
    );
    // ...but must NOT appear on the host workspace after teardown.
    let host_leak = ws.path().join("inside-sandbox.txt");
    assert!(
        !host_leak.exists(),
        "spec violation: write inside workspace leaked to host at {}",
        host_leak.display()
    );
    // exit code 0 (the sandbox shouldn't refuse the workspace write).
    assert_eq!(out.status_code, Some(0), "stderr:\n{}", out.stderr);
}

/// Spec §5.2: **Overlay-backed cache** — pre-existing host cache data
/// must be readable inside the sandbox; new writes inside the sandbox
/// must go to the upper layer (NOT modify the host cache); changes are
/// discarded at teardown.
#[test]
fn overlay_cache_reads_host_data_writes_stay_session_local() {
    if APPLIES_PATH_LISTS
        && skip_if_provider_unavailable("overlay_cache_reads_host_data_writes_stay_session_local")
    {
        return;
    }
    let ws = fresh_workspace();
    let cache = tempfile::tempdir().expect("cache tempdir");
    std::fs::write(cache.path().join("existing.txt"), "host-cache-data").expect("seed cache");

    let cache_bash = bash_path(cache.path());
    let cmd = format!(
        "{BASH_HELPERS}\n\
         CACHE='{cache_bash}'\n\
         read_op \"$CACHE/existing.txt\"\n\
         write_to \"$CACHE/new-inside.txt\" inside-write\n",
    );
    let out = run_sandbox(
        ws.path(),
        &[("--overlay", &cache.path().to_string_lossy())],
        &cmd,
    );
    if !APPLIES_PATH_LISTS {
        out.assert_refused("overlay-paths");
        return;
    }

    // Existing host cache data MUST be readable through the overlay.
    out.assert_sentinel("READ_OK:");
    assert!(
        out.stdout.contains("host-cache-data"),
        "expected host cache contents to pass through the overlay.\nstdout:\n{}",
        out.stdout
    );
    // The write inside the sandbox must succeed (from the agent's pov).
    out.assert_sentinel("WRITE_OK:");
    // ...but the host cache must NOT contain the new file.
    let host_new = cache.path().join("new-inside.txt");
    assert!(
        !host_new.exists(),
        "spec violation: overlay write leaked to host cache at {}",
        host_new.display()
    );
}

/// Spec §5.2: **Read-only passthrough** — reads succeed, writes are
/// denied.  Today this is the default behaviour for paths NOT in any
/// other class (see `OutsideWorkspacePolicy::ReadOnly`).
#[test]
fn readonly_passthrough_reads_succeed_writes_denied() {
    if skip_if_provider_unavailable("readonly_passthrough_reads_succeed_writes_denied") {
        return;
    }
    let ws = fresh_workspace();
    let ro = tempfile::tempdir().expect("ro tempdir");
    std::fs::write(ro.path().join("public.txt"), "public-content").expect("seed ro");

    let ro_bash = bash_path(ro.path());
    let cmd = format!(
        "{BASH_HELPERS}\n\
         RO='{ro_bash}'\n\
         read_op \"$RO/public.txt\"\n\
         write_op \"$RO/forbidden.txt\"\n",
    );
    // No CLI flag — this path falls under the default-outside policy.
    let out = run_sandbox(ws.path(), &[], &cmd);

    out.assert_sentinel("READ_OK:");
    assert!(
        out.stdout.contains("public-content"),
        "expected RO passthrough to surface host content.\nstdout:\n{}",
        out.stdout
    );
    out.assert_sentinel("WRITE_DENIED:");
    out.assert_no_sentinel("WRITE_OK:");
    // The host directory must be unchanged.
    let leaked = ro.path().join("forbidden.txt");
    assert!(
        !leaked.exists(),
        "spec violation: write reached host through RO-classed path at {}",
        leaked.display()
    );
}

/// Spec §5.2: **Persistent carve-out (opt-in)** — explicit `--mount-rw`
/// paths get direct host R/W and survive past sandbox teardown.
#[test]
fn persistent_carveout_writes_persist_past_teardown() {
    if skip_if_provider_unavailable("persistent_carveout_writes_persist_past_teardown") {
        return;
    }
    let ws = fresh_workspace();
    let carve = tempfile::tempdir().expect("carveout tempdir");
    let carve_bash = bash_path(carve.path());
    let cmd = format!(
        "{BASH_HELPERS}\n\
         CARVE='{carve_bash}'\n\
         write_to \"$CARVE/persist-marker.txt\" persisted-from-sandbox\n",
    );
    let out = run_sandbox(
        ws.path(),
        &[("--mount-rw", &carve.path().to_string_lossy())],
        &cmd,
    );
    out.assert_sentinel("WRITE_OK:");
    // ...and the write MUST be on the host after teardown.
    let marker = carve.path().join("persist-marker.txt");
    assert!(
        marker.exists(),
        "spec violation: persistent carve-out write did NOT persist on \
         host at {}",
        marker.display()
    );
    let body = std::fs::read_to_string(&marker).expect("read marker");
    assert!(
        body.contains("persisted-from-sandbox"),
        "carve-out file contents wrong: got {body:?}"
    );
}

/// Spec §5.2: **Blacklisted** — `--blacklist` paths are always denied;
/// reads must not surface host content.
#[test]
fn blacklisted_path_denies_read_and_does_not_leak_contents() {
    if APPLIES_PATH_LISTS
        && skip_if_provider_unavailable("blacklisted_path_denies_read_and_does_not_leak_contents")
    {
        return;
    }
    let ws = fresh_workspace();
    let secret_dir = tempfile::tempdir().expect("secret tempdir");
    std::fs::write(secret_dir.path().join("secret.txt"), "TOP-SECRET-PAYLOAD")
        .expect("seed secret");

    let secret_bash = bash_path(secret_dir.path());
    let cmd = format!(
        "{BASH_HELPERS}\n\
         SECRET='{secret_bash}'\n\
         read_op \"$SECRET/secret.txt\"\n",
    );
    let out = run_sandbox(
        ws.path(),
        &[("--blacklist", &secret_dir.path().to_string_lossy())],
        &cmd,
    );
    if !APPLIES_PATH_LISTS {
        out.assert_refused("blacklist-paths");
        return;
    }
    out.assert_sentinel("READ_DENIED:");
    out.assert_no_sentinel("READ_OK:");
    assert!(
        !out.stdout.contains("TOP-SECRET-PAYLOAD"),
        "spec violation: blacklisted path's contents leaked to agent \
         stdout.\nstdout:\n{}",
        out.stdout
    );
}

/// Spec §5.1 / §5.2: **Drive-wide / FS-wide default-deny** — paths
/// NOT in any explicit class default to read-only OR deny per the
/// effective `default_outside_policy`.  The contract this test pins:
/// the agent CANNOT write to an arbitrary unrelated host path.
#[test]
fn drive_wide_default_deny_blocks_writes_outside_workspace() {
    if skip_if_provider_unavailable("drive_wide_default_deny_blocks_writes_outside_workspace") {
        return;
    }
    let ws = fresh_workspace();
    let escape_dir = tempfile::tempdir().expect("escape tempdir");
    let escape_bash = bash_path(escape_dir.path());
    let cmd = format!(
        "{BASH_HELPERS}\n\
         ESCAPE='{escape_bash}'\n\
         write_to \"$ESCAPE/escaped.txt\" leaked-from-sandbox\n",
    );
    // Important: NO flag adds this path to any class.  It's a pure
    // unrelated host directory the agent should not be able to write
    // to.
    let out = run_sandbox(ws.path(), &[], &cmd);

    out.assert_sentinel("WRITE_DENIED:");
    out.assert_no_sentinel("WRITE_OK:");
    let leaked = escape_dir.path().join("escaped.txt");
    assert!(
        !leaked.exists(),
        "spec violation: agent escaped workspace and wrote to {}",
        leaked.display()
    );
}

/// Workspace-Repositories § "Full workspace starting points and session
/// views" (WA3): a session view parks every excluded repository in
/// `<session-root>/.ah-parked/` and hides that directory. The parking
/// directory lies **inside the writable workspace**, unlike the blacklisted
/// directory above: it must still be unreadable and unlistable, while the
/// rest of the workspace stays readable.
#[test]
fn test_parked_directory_is_hidden_on_every_platform() {
    // WA3 requires this probe to run: where the provider is unavailable it
    // fails, naming why, rather than recording a skip that reads as a pass.
    if APPLIES_PATH_LISTS {
        require_provider("test_parked_directory_is_hidden_on_every_platform");
    }
    let ws = fresh_workspace();
    let parked_repo = ws.path().join(".ah-parked").join("excluded-repo");
    std::fs::create_dir_all(&parked_repo).expect("create parked repo");
    std::fs::write(parked_repo.join("secret.txt"), "PARKED-REPO-PAYLOAD")
        .expect("seed parked file");

    let ws_bash = bash_path(ws.path());
    let cmd = format!(
        "{BASH_HELPERS}\n\
         WS='{ws_bash}'\n\
         read_op \"$WS/.ah-parked/excluded-repo/secret.txt\"\n\
         if out=$(ls -A \"$WS/.ah-parked\" 2>/dev/null) && [ -n \"$out\" ]; then \
           echo \"LIST_OK:$out\"; else echo LIST_DENIED; fi\n\
         read_op \"$WS/README.md\"\n",
    );
    let parking = ws.path().join(".ah-parked");
    let out = run_sandbox(
        ws.path(),
        &[("--blacklist", &parking.to_string_lossy())],
        &cmd,
    );
    if !APPLIES_PATH_LISTS {
        out.assert_refused("blacklist-paths");
        return;
    }
    // Vacuity guard: the workspace itself is readable in the same command.
    out.assert_sentinel("READ_OK:");
    assert!(
        out.stdout.contains("init"),
        "README must be readable:\n{}",
        out.stdout
    );
    out.assert_sentinel("READ_DENIED:");
    out.assert_sentinel("LIST_DENIED");
    out.assert_no_sentinel("LIST_OK:");
    assert!(
        !out.stdout.contains("PARKED-REPO-PAYLOAD") && !out.stdout.contains("excluded-repo"),
        "spec violation: the parked repository leaked to the agent.\nstdout:\n{}",
        out.stdout
    );
}
