// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Run a test's scene in an isolated re-execution of the test binary, with
//! the isolation checked from outside.
//!
//! [`in_private_desktop`] runs in three phases of the same `#[test]`
//! function:
//!
//! 1. **outer** (the test as the runner started it): creates a work
//!    directory and a [`FakeDesktop`], re-runs this test binary with
//!    `<test> --exact` under the fake desktop, reads the environment of
//!    every process under the child while it runs, and afterwards requires
//!    that the child succeeded, that none of its processes carried the fake
//!    desktop, that nothing connected to the fake buses and that nothing was
//!    written to the sentinel home and runtime directory;
//! 2. **child** (the fake desktop in its environment): re-executes itself
//!    without it ([`reexec_isolated`]);
//! 3. **isolated**: runs the scene with the work directory.
//!
//! The child's output goes to a per-test log file whose path and size are
//! printed when the test fails (AGENTS.md, test writing guidelines).

// Test-harness output (a skip notice, the failing test's log path) goes to
// the console by design (specs/Logging-Guidelines.md, test exceptions).
#![allow(clippy::disallowed_methods)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::fake_desktop::FakeDesktop;
use crate::isolation::{is_isolated, reexec_isolated};

/// The variable that hands the work directory from the outer phase to the
/// child.
pub const SCENE_DIR_ENV: &str = "AH_PRIVATE_DESKTOP_SCENE_DIR";

/// A per-test log, reported on failure.
struct TestLog(PathBuf);

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.0).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.0.display());
        }
    }
}

/// The variable that turns a missing prerequisite from a recorded skip into
/// a failure (`just test-guiassert-binding` sets it).
pub const REQUIRE_ENV: &str = "AH_REQUIRE_GUIASSERT_FIXTURE";

/// Run `scene` in the isolated phase of `test` (the exact name of the
/// calling `#[test]` function), marking isolation with `marker` (see the
/// module documentation).
///
/// `missing` says why the scene cannot run here (a tool not on `PATH`), if
/// it cannot. It is asked in the outer phase only, before any fake desktop
/// exists: a probe run under the fake desktop could itself reach for it. A
/// missing prerequisite records a skip through `ci-skip-tracker`, or fails
/// the test under [`REQUIRE_ENV`]`=1`.
pub fn in_private_desktop(
    test: &str,
    marker: &str,
    missing: impl FnOnce() -> Option<String>,
    scene: impl FnOnce(&Path),
) {
    if is_isolated(marker) {
        let work = PathBuf::from(std::env::var_os(SCENE_DIR_ENV).expect("scene directory"));
        scene(&work);
        return;
    }
    if let Some(work) = std::env::var_os(SCENE_DIR_ENV) {
        let err = reexec_isolated(marker, Path::new(&work));
        panic!("could not re-execute in isolation: {err:?}");
    }
    if let Some(reason) = missing() {
        if std::env::var(REQUIRE_ENV).as_deref() == Ok("1") {
            panic!("{REQUIRE_ENV}=1 but {reason}");
        }
        ci_skip_tracker::record_skipped_test(test, &reason);
        eprintln!("SKIP {test}: {reason}");
        return;
    }
    let dir = tempfile::Builder::new()
        .prefix("ah-private-desktop-")
        .tempdir()
        .expect("a work directory");
    let desktop = FakeDesktop::new(dir.path(), marker).expect("a fake operator desktop");
    let work = dir.path().join("work");
    std::fs::create_dir(&work).expect("the scene directory");
    let log = TestLog(std::env::temp_dir().join(format!("ah-test-{test}.log")));
    let log_file = std::fs::File::create(&log.0).expect("create the test log");
    let mut command = Command::new(std::env::current_exe().expect("this test binary"));
    command
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .stdin(Stdio::null())
        .stdout(log_file.try_clone().expect("a log handle"))
        .stderr(log_file);
    desktop.apply(&mut command);
    command.env(SCENE_DIR_ENV, &work);
    let mut child = command.spawn().expect("run the scene");
    let root = child.id() as i32;
    let mut leaks = BTreeSet::new();
    let status = loop {
        leaks.extend(desktop.scan(root));
        if let Some(status) = child.try_wait().expect("wait for the scene") {
            break status;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(status.success(), "the scene failed ({status})");
    assert!(
        leaks.is_empty(),
        "processes the scene started carry the operator's desktop: {leaks:#?}"
    );
    assert!(
        desktop.connected_buses().is_empty(),
        "something connected to the operator's session or accessibility bus"
    );
    assert!(
        desktop.written().is_empty(),
        "the operator's HOME or XDG_RUNTIME_DIR was written: {:?}",
        desktop.written()
    );
}
