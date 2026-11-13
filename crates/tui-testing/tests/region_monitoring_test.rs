// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `TuiTestRunner::region_text()` and
//! `wait_for_region_change()`.
//!
//! These tests spawn the `mock-session-viewer` binary inside a PTY and use the
//! region monitoring API to detect snapshot counter changes and verify that `▶`
//! indicators appear at the expected gutter positions.
//!
//! Windows is gated out because the PTY-based runner is unix-only
//! (`runner_stub.rs` bails on non-unix until ConPTY support lands). The
//! same convention is used for `tui-testing/src/integration_tests` and
//! mirrors the platform-skipped tests counted in the Windows test status.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::ffi::OsString;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tui_testing::TestedTerminalProgram;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WorkspaceBinary {
    package: &'static str,
    bin: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BinaryResolutionPlan {
    UsePath(PathBuf),
    BuildWorkspace(WorkspaceBinary),
}

const MOCK_SESSION_VIEWER: WorkspaceBinary = WorkspaceBinary {
    package: "mock-session-viewer",
    bin: "mock-session-viewer",
};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|path| path.join("Justfile").exists() && path.join("Cargo.toml").exists())
        .expect("tui-testing must live under the workspace root")
        .to_path_buf()
}

fn target_dir_from_env(cargo_target_dir: Option<OsString>, workspace_root: &Path) -> PathBuf {
    cargo_target_dir
        .map(PathBuf::from)
        .map(|path| {
            if path.is_absolute() {
                path
            } else {
                workspace_root.join(path)
            }
        })
        .unwrap_or_else(|| workspace_root.join("target"))
}

fn target_dir() -> PathBuf {
    target_dir_from_env(std::env::var_os("CARGO_TARGET_DIR"), &workspace_root())
}

fn executable_file_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }

    #[cfg(not(unix))]
    {
        true
    }
}

fn target_binary_path(binary: WorkspaceBinary) -> PathBuf {
    target_dir().join("debug").join(executable_file_name(binary.bin))
}

fn find_target_binary(binary: WorkspaceBinary) -> Option<PathBuf> {
    let path = target_binary_path(binary);
    is_executable_file(&path).then_some(path)
}

fn resolution_plan<F>(target_lookup: F) -> BinaryResolutionPlan
where
    F: FnOnce(WorkspaceBinary) -> Option<PathBuf>,
{
    target_lookup(MOCK_SESSION_VIEWER)
        .map(BinaryResolutionPlan::UsePath)
        .unwrap_or(BinaryResolutionPlan::BuildWorkspace(MOCK_SESSION_VIEWER))
}

/// Resolve the path to the `mock-session-viewer` binary.
///
/// Package-scoped `cargo nextest run -p tui-testing` does not build sibling
/// workspace packages. Build this repo-owned test helper on demand so these
/// tests remain self-contained when run outside the full-suite prebuild path.
fn mock_viewer_binary() -> PathBuf {
    match resolution_plan(find_target_binary) {
        BinaryResolutionPlan::UsePath(path) => path,
        BinaryResolutionPlan::BuildWorkspace(binary) => {
            build_workspace_binary(binary);
            let path = target_binary_path(binary);
            assert!(
                is_executable_file(&path),
                "cargo build completed but required binary `{}` was not found at {}",
                binary.bin,
                path.display()
            );
            path
        }
    }
}

fn build_workspace_binary(binary: WorkspaceBinary) {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let args = ["build", "-p", binary.package, "--bin", binary.bin];
    let output = Command::new(&cargo)
        .args(args)
        .current_dir(workspace_root())
        .reliable_output()
        .unwrap_or_else(|err| {
            panic!(
                "failed to run `{} {}` for required test binary `{}`: {err}",
                PathBuf::from(&cargo).display(),
                args.join(" "),
                binary.bin
            )
        });

    assert!(
        output.status.success(),
        "failed to build required test binary `{}` with `{} {}` (status: {})\nstdout:\n{}\nstderr:\n{}",
        binary.bin,
        PathBuf::from(&cargo).display(),
        args.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Create a pre-configured builder for the mock session viewer.
///
/// Sets `AH_TUI_MINIMAL_TERMINAL=1` so the program avoids kitty keyboard
/// enhancement flags that basic PTYs (expectrl) don't support.
fn viewer_builder(width: u16, height: u16, snapshot_interval_ms: u64) -> TestedTerminalProgram {
    let bin = mock_viewer_binary();
    TestedTerminalProgram::new(bin.to_string_lossy().as_ref())
        .width(width)
        .height(height)
        .arg("--snapshot-interval")
        .arg(snapshot_interval_ms.to_string())
        .env("AH_TUI_MINIMAL_TERMINAL", "1")
}

fn create_test_log(test_name: &str) -> (File, PathBuf) {
    let mut dir = std::env::temp_dir();
    let user = std::env::var("USER").unwrap_or_else(|_| "unknown".to_string());
    dir.push(format!("tui_testing_logs_{user}"));
    std::fs::create_dir_all(&dir).expect("create tui-testing log directory");

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after UNIX_EPOCH")
        .as_nanos();
    dir.push(format!(
        "{}_{}_{}.log",
        test_name,
        std::process::id(),
        unique
    ));
    let file = File::create(&dir).expect("create test log file");
    (file, dir)
}

#[test]
fn missing_mock_viewer_binary_plans_workspace_build() {
    assert_eq!(
        resolution_plan(|_| None),
        BinaryResolutionPlan::BuildWorkspace(MOCK_SESSION_VIEWER),
        "package-scoped tui-testing runs must build the repo-owned mock viewer instead of requiring a manual prebuild"
    );
}

#[test]
fn existing_mock_viewer_binary_is_reused() {
    let target_path = PathBuf::from("/workspace/target/debug/mock-session-viewer");

    assert_eq!(
        resolution_plan(|_| Some(target_path.clone())),
        BinaryResolutionPlan::UsePath(target_path),
        "an already-built mock viewer should be reused to keep full-suite runs fast"
    );
}

#[test]
fn relative_cargo_target_dir_is_resolved_from_workspace_root() {
    assert_eq!(
        target_dir_from_env(Some(OsString::from("target-alt")), Path::new("/workspace")),
        PathBuf::from("/workspace/target-alt")
    );
}

/// Verify that `wait_for_text` detects the initial "Snapshots: 0" status bar
/// and that `region_text` can read the status bar content.
#[tokio::test]
async fn initial_render_shows_snapshot_counter() {
    let mut runner = viewer_builder(80, 24, 60_000) // very long interval — no auto-snapshots
        .spawn()
        .await
        .expect("Failed to spawn mock-session-viewer");

    // Wait for initial render
    runner
        .wait_for_text("Snapshots: 0", Duration::from_secs(10))
        .await
        .expect("Should display 'Snapshots: 0' in the status bar");

    // Read the status bar region (bottom row)
    let status_text = runner.region_text(0, 23, 80, 1);
    assert!(
        status_text.contains("Snapshots: 0"),
        "Status bar region should contain 'Snapshots: 0', got: {:?}",
        status_text,
    );

    // Clean exit
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}

/// Regression coverage for live TUI snapshot tests: after a PTY has rendered
/// once, the child may stay alive and produce no output while the test waits
/// for a later state transition. The drain path must return on idle instead
/// of performing a second EOF probe that can block until the nextest timeout.
#[tokio::test]
async fn drain_output_returns_after_idle_while_child_remains_alive() -> anyhow::Result<()> {
    let (mut log, log_path) =
        create_test_log("drain_output_returns_after_idle_while_child_remains_alive");

    let mut runner = TestedTerminalProgram::new("/bin/sh")
        .arg("-c")
        .arg("printf ready; sleep 5")
        .width(40)
        .height(8)
        .spawn()
        .await?;

    runner.wait_for_text("ready", Duration::from_secs(5)).await?;

    let started = std::time::Instant::now();
    let drained = tokio::time::timeout(Duration::from_secs(1), runner.drain_output(50))
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "drain_output did not return while child was idle; test log available at {}",
                log_path.display()
            )
        })??;
    let elapsed = started.elapsed();

    writeln!(
        log,
        "drained={drained}, elapsed_ms={}, child_alive={}",
        elapsed.as_millis(),
        runner.child_is_alive()
    )?;

    assert!(
        elapsed < Duration::from_millis(500),
        "drain_output should return after its idle window, elapsed {:?}; test log available at {}",
        elapsed,
        log_path.display()
    );
    assert!(
        runner.child_is_alive(),
        "child should still be alive during the idle drain; test log available at {}",
        log_path.display()
    );

    runner.send_control('c').await.ok();
    Ok(())
}

/// Verify that `wait_for_region_change` detects the status bar updating from
/// "Snapshots: 0" to "Snapshots: 1" when the first snapshot fires.
#[tokio::test]
async fn region_change_detects_snapshot_counter_increment() {
    let mut runner = viewer_builder(80, 24, 1000) // 1-second interval
        .spawn()
        .await
        .expect("Failed to spawn mock-session-viewer");

    // Wait for initial render
    runner
        .wait_for_text("Snapshots: 0", Duration::from_secs(10))
        .await
        .expect("Initial render with Snapshots: 0");

    // Monitor the status bar region for a change
    let new_status = runner
        .wait_for_region_change(0, 23, 80, 1, Duration::from_secs(5))
        .await
        .expect("Status bar should change when snapshot counter increments");

    assert!(
        new_status.contains("Snapshots: 1"),
        "After first snapshot, status bar should show 'Snapshots: 1', got: {:?}",
        new_status,
    );

    // Clean exit
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}

/// Verify that `▶` indicators appear in the gutter at the expected lines
/// after two snapshots fire.
#[tokio::test]
async fn gutter_indicators_appear_at_expected_lines() {
    let mut runner = viewer_builder(80, 24, 1000) // 1-second interval
        .spawn()
        .await
        .expect("Failed to spawn mock-session-viewer");

    // Wait for initial render
    runner
        .wait_for_text("Snapshots: 0", Duration::from_secs(10))
        .await
        .expect("Initial render");

    // Wait for first snapshot
    runner
        .wait_for_text("Snapshots: 1", Duration::from_secs(5))
        .await
        .expect("First snapshot should fire");

    // Wait for second snapshot
    runner
        .wait_for_text("Snapshots: 2", Duration::from_secs(5))
        .await
        .expect("Second snapshot should fire");

    // Read the gutter column (first 2 chars of each row).
    // The main content area is rows 0..23 (row 23 is the status bar).
    // Indicator lines are at content rows 5 and 12.
    let gutter = runner.region_text(0, 0, 2, 23);
    let gutter_lines: Vec<&str> = gutter.lines().collect();

    // Check that row 5 has the ▶ indicator
    assert!(
        gutter_lines[5].contains('▶'),
        "Gutter row 5 should contain ▶ indicator, got: {:?}",
        gutter_lines[5],
    );

    // Check that row 12 has the ▶ indicator
    assert!(
        gutter_lines[12].contains('▶'),
        "Gutter row 12 should contain ▶ indicator, got: {:?}",
        gutter_lines[12],
    );

    // Check that row 0 does NOT have an indicator
    assert!(
        !gutter_lines[0].contains('▶'),
        "Gutter row 0 should not contain ▶ indicator, got: {:?}",
        gutter_lines[0],
    );

    // Clean exit
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}

/// Capture a stable frame whose status bar shows exactly `Snapshots: {counter}`.
///
/// The viewer bumps its snapshot counter on a fixed interval, so a naive
/// `wait_for_text` + `drain` + `screen_text` sequence races the next increment:
/// on a loaded host the counter can tick from N to N+1 in the gap between the
/// wait returning and the capture, yielding a frame that no longer matches the
/// golden for step N. This helper instead polls the rendered screen and returns
/// the first frame that *currently* shows the target counter, so the captured
/// frame is pinned to the expected value rather than whatever the counter has
/// drifted to by capture time. The deadline is generous so a stalled host still
/// gets a chance to render the target frame.
async fn capture_frame_at_counter(
    runner: &mut tui_testing::TuiTestRunner,
    counter: u64,
    deadline: Duration,
) -> String {
    let target = format!("Snapshots: {counter}");
    let next = format!("Snapshots: {}", counter + 1);
    let start = std::time::Instant::now();
    loop {
        // Brief drain to fold any pending output into the parser, then inspect.
        runner.drain_output(30).await.expect("drain");
        let screen = runner.screen_text();
        if screen.contains(&target) {
            return screen;
        }
        if screen.contains(&next) {
            panic!(
                "snapshot counter advanced past {counter} before a matching frame \
                 could be captured (saw {next:?}); screen:\n{screen}"
            );
        }
        assert!(
            start.elapsed() < deadline,
            "timed out waiting for a frame showing {target:?}; last screen:\n{screen}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Capture golden screenshots using `insta` after each snapshot increment.
#[tokio::test]
async fn golden_screenshots_at_snapshot_increments() {
    // Use a longer snapshot interval than the other region-monitoring tests so
    // the window between increments comfortably exceeds the drain+capture time
    // even under load, making `capture_frame_at_counter` reliably catch each
    // counter value before it advances.
    let mut runner = viewer_builder(80, 24, 2000)
        .spawn()
        .await
        .expect("Failed to spawn mock-session-viewer");

    // Wait for initial render
    runner
        .wait_for_text("Snapshots: 0", Duration::from_secs(10))
        .await
        .expect("Initial render");

    let initial_screen = capture_frame_at_counter(&mut runner, 0, Duration::from_secs(10)).await;
    insta::assert_snapshot!("mock_session_viewer_initial", initial_screen);

    // Wait for first snapshot
    runner
        .wait_for_text("Snapshots: 1", Duration::from_secs(30))
        .await
        .expect("First snapshot");

    let after_first = capture_frame_at_counter(&mut runner, 1, Duration::from_secs(10)).await;
    insta::assert_snapshot!("mock_session_viewer_after_snapshot_1", after_first);

    // Wait for second snapshot
    runner
        .wait_for_text("Snapshots: 2", Duration::from_secs(30))
        .await
        .expect("Second snapshot");

    let after_second = capture_frame_at_counter(&mut runner, 2, Duration::from_secs(10)).await;
    insta::assert_snapshot!("mock_session_viewer_after_snapshot_2", after_second);

    // Clean exit
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}
