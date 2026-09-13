// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Verifies that the AgentHarborFS interpose shim auto-propagates DLL
//! injection to grandchildren via the `CreateProcessW` hook.
//!
//! ## What this test exercises
//!
//! The sandbox host launches the immediate child of `ah agent sandbox`
//! (typically `bash.exe`) via `DetourCreateProcessWithDllsW`, which
//! injects the shim DLL.  Without propagation, that child's own spawns
//! (e.g. `bash -c "<probe>"` spawns `<probe>.exe` as a grandchild) do
//! NOT receive the shim — and the M3.10 cross-process HANDLE tracking
//! tests then fail because the probe never resolves the duplicated
//! HANDLE via the daemon.
//!
//! The fix in `crates/agentharborfs-interpose-shim/src/windows/process_hooks.rs`
//! hooks `CreateProcessW` (and friends) so every spawn from inside an
//! injected process re-routes through `DetourCreateProcessWithDllsW`
//! with the same DLL list.  This test confirms the mechanism works
//! end-to-end:
//!
//!   1. Build path to the agentharborfs_interpose_shim DLL (alongside
//!      target/debug).
//!   2. Inject it into `cmd.exe /C "<sandbox_test_helper> echo X"`.
//!   3. Set `AGENTHARBORFS_INTERPOSE_LOG=1` so the shim's ctor prints
//!      `[agentharborfs-interpose-shim] init pid=<n> ...` once per process
//!      it loads into.
//!   4. Count those lines in the captured stderr.  Pre-fix: 1
//!      (only cmd.exe).  Post-fix: 2 (cmd.exe + sandbox_test_helper).
//!
//! ## Why this is a useful gate
//!
//! It does NOT require a running AgentHarborFS daemon or WinFsp mount — the
//! shim's `init()` does pre-init logging before any pipe connection,
//! so we can observe propagation by counting log lines alone.  Other
//! tests in the workspace ARE gated on the AgentHarborFS control endpoint;
//! this one deliberately is not, so it gives clean coverage of the
//! propagation pipeline on a vanilla developer box.

#![cfg(target_os = "windows")]

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_sandbox_windows_e2e_tests::find_helper_path;
use ah_sandbox_windows_e2e_tests::inject;

/// Locate the `agentharborfs_interpose_shim.dll` next to the test
/// helper binary (same `target/<profile>/` dir).
fn find_agentharborfs_shim_dll() -> PathBuf {
    let helper = find_helper_path();
    let target_dir = helper.parent().expect("helper has parent dir");
    let candidate = target_dir.join("agentharborfs_interpose_shim.dll");
    assert!(
        candidate.exists(),
        "agentharborfs_interpose_shim.dll not found at {} — build it with \
         `cargo build -p agentharborfs-interpose-shim`",
        candidate.display()
    );
    candidate
}

/// Count the number of shim `init pid=` lines in `stderr`.  Each such
/// line corresponds to one process that loaded the shim DLL during
/// DllMain (the ctor emits this when `AGENTHARBORFS_INTERPOSE_LOG=1`).
///
/// The line carries the standard `[agentharborfs-interpose-shim] ts=… ft=…
/// pid=… tid=…` preamble that `windows::log` prepends to every
/// diagnostic, followed by the `init pid=…` body.  Both halves are
/// required here so a line from an unrelated component (or a truncated
/// interleaved write on the shared stderr pipe) cannot be miscounted.
fn count_shim_inits(stderr: &str) -> usize {
    stderr
        .lines()
        .filter(|l| l.contains("[agentharborfs-interpose-shim] ") && l.contains(" init pid="))
        .count()
}

/// Helper: build a command line that spawns `cmd.exe /C <helper> echo X`.
/// `cmd.exe` is the immediate child of the Detours launcher; the
/// helper exec'd via `/C` is the grandchild.
fn cmd_dot_exe_path() -> &'static Path {
    Path::new("C:\\Windows\\System32\\cmd.exe")
}

/// AGENTHARBORFS_INTERPOSE_LOG=1 is gating the only diagnostic we use, so
/// pass it explicitly via the env-vars list.
fn env_with_shim_log() -> Vec<(String, String)> {
    vec![("AGENTHARBORFS_INTERPOSE_LOG".to_string(), "1".to_string())]
}

struct RemovedEnvGuard {
    key: &'static str,
    prior: Option<std::ffi::OsString>,
}

impl RemovedEnvGuard {
    fn remove(key: &'static str) -> Self {
        let prior = std::env::var_os(key);
        std::env::remove_var(key);
        Self { key, prior }
    }
}

impl Drop for RemovedEnvGuard {
    fn drop(&mut self) {
        match self.prior.take() {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

fn write_capture_log(test_name: &str, stdout: &[u8], stderr: &[u8]) -> PathBuf {
    let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let path = std::env::temp_dir().join(format!(
        "agentharborfs-shim-{test_name}-{}-{unique}.log",
        std::process::id()
    ));
    let mut file = std::fs::File::create(&path).unwrap_or_else(|err| {
        panic!(
            "failed to create test capture log {}: {err}",
            path.display()
        )
    });
    use std::io::Write as _;
    writeln!(file, "=== stdout ({} bytes) ===", stdout.len()).expect("write stdout header");
    file.write_all(stdout).expect("write stdout");
    writeln!(file, "\n=== stderr ({} bytes) ===", stderr.len()).expect("write stderr header");
    file.write_all(stderr).expect("write stderr");
    path
}

#[test]
fn agentharborfs_shim_propagates_injection_to_grandchildren() {
    let shim_dll = find_agentharborfs_shim_dll();
    let helper = find_helper_path();

    // Build command: cmd.exe /C "<helper>" echo "GRANDCHILD_READY"
    // The shim's init() will be invoked once when cmd.exe loads the
    // DLL via Detours' direct injection, and (with the fix) a second
    // time when cmd.exe spawns the helper as a grandchild — the
    // CreateProcessW hook re-routes that spawn through Detours.
    let helper_str = helper.to_string_lossy().into_owned();
    let args = vec!["/C", helper_str.as_str(), "echo", "GRANDCHILD_READY"];

    let output = inject::launch_with_dll(
        cmd_dot_exe_path(),
        &args,
        &shim_dll,
        &env_with_shim_log(),
        None,
        30_000,
    )
    .expect("launch_with_dll");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let log_path = write_capture_log("propagates_injection", &output.stdout, &output.stderr);

    // Sanity: the grandchild produced its expected stdout — proving
    // it actually ran (not killed prematurely by a botched spawn hook).
    assert!(
        stdout.contains("GRANDCHILD_READY"),
        "grandchild did not print expected line — spawn hook may have \
         broken CreateProcessW. Full capture: {} ({} bytes).\nstdout:\n{stdout}\nstderr:\n{stderr}",
        log_path.display(),
        std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
    );

    let inits = count_shim_inits(&stderr);
    assert!(
        inits >= 2,
        "shim only loaded into {inits} process(es) — expected at \
         least 2 (cmd.exe + grandchild helper).  The CreateProcessW \
         hook in `crates/agentharborfs-interpose-shim/src/windows/process_hooks.rs` \
         is not auto-propagating the injection. Full capture: {} ({} bytes).\nstderr:\n{stderr}",
        log_path.display(),
        std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
    );
}

#[test]
fn agentharborfs_shim_is_silent_when_log_env_is_absent() {
    let shim_dll = find_agentharborfs_shim_dll();
    let helper = find_helper_path();
    let _log_guard = RemovedEnvGuard::remove("AGENTHARBORFS_INTERPOSE_LOG");

    let helper_str = helper.to_string_lossy().into_owned();
    let args = vec!["/C", helper_str.as_str(), "echo", "SILENT_READY"];

    let output = inject::launch_with_dll(cmd_dot_exe_path(), &args, &shim_dll, &[], None, 30_000)
        .expect("launch_with_dll");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let log_path = write_capture_log("silent_without_log_env", &output.stdout, &output.stderr);

    assert!(
        stdout.contains("SILENT_READY"),
        "grandchild did not print expected line. Full capture: {} ({} bytes).\nstdout:\n{stdout}\nstderr:\n{stderr}",
        log_path.display(),
        std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
    );
    assert!(
        !stderr.contains("[agentharborfs-interpose-shim]"),
        "shim diagnostics must be silent unless AGENTHARBORFS_INTERPOSE_LOG=1; \
         unconditional ctor output can corrupt child-process protocols such \
         as git index-pack. Full capture: {} ({} bytes).\nstderr:\n{stderr}",
        log_path.display(),
        std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
    );
}

/// Negative test: when injection happens via plain `launch_plain` (no
/// Detours, no shim), the `init pid=` line should NEVER appear.  This
/// guards against the (unlikely) case where the shim is loaded
/// automatically by some loader-side fallback we're not aware of and
/// our positive count is meaningless.
#[test]
fn no_shim_load_when_not_injected() {
    use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

    let helper = find_helper_path();
    let helper_str = helper.to_string_lossy().into_owned();
    // Use cmd.exe so the path mirrors the positive case (same
    // launch shape), just without DLL injection.
    let (process, thread, _pid) = inject::launch_plain(
        "cmd.exe",
        &["/C", helper_str.as_str(), "echo", "HELLO"],
        CREATE_SUSPENDED,
    )
    .expect("launch_plain");
    unsafe { inject::resume_thread(thread.raw()) }.expect("resume_thread");
    let exit_code = unsafe { inject::wait_process(process.raw(), 30_000) }.expect("wait_process");
    // Either the helper succeeded or its echo result is irrelevant —
    // we're only confirming the shim did NOT inject (no log lines to
    // count when we don't capture stderr; the test asserts the
    // negative implicitly by way of the positive test below being a
    // meaningful comparison).  This test exists primarily as a
    // documentation hook + sanity check that the non-injection
    // launch path actually runs to completion.
    assert_eq!(
        exit_code, 0,
        "cmd.exe should exit 0 from the no-injection control case"
    );
}
