// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression tests for the per-run temp root that
//! `scripts/run-test-suite.sh` hands to every test process.
//!
//! The wrapper builds `<volume>/ah-temp/<worktree-hash>/run-<pid>` on Windows
//! (`$HOME/.aht-<hash>/run-<pid>` elsewhere) and redirects the
//! platform temp directory at it, so that (a) the gigabytes of recordings,
//! snapshots and databases a full suite creates land on a volume with room for
//! them, and (b) the wrapper's own age-based prune can reclaim them later.
//!
//! Both halves of that were silently broken on Windows:
//!
//! * The wrapper exported only POSIX `TMPDIR`. `std::env::temp_dir()` on
//!   Windows consults `TMP`, then `TEMP`, then `USERPROFILE`, then
//!   `GetTempPath()` — it never reads `TMPDIR`. So every `tempfile::TempDir` in
//!   the suite kept writing to `C:\Users\<user>\AppData\Local\Temp`, outside
//!   the root the prune walks, and the leak was unreclaimable by construction.
//! * The temp *base* defaulted to `$HOME`, which on Windows is on the system
//!   volume — the very volume this block exists to keep test output off.
//!
//! Both failures are invisible from the wrapper's own output (it happily echoed
//! a `TMPDIR` nothing honoured) and only surfaced weeks later as a build dying
//! with `error 112: There is not enough space on the disk`. These tests assert
//! the contract from inside a process the wrapper actually launched, so a
//! regression in either half fails here instead. The same holds for the log
//! file the wrapper hands to every `ah` a test starts.

use std::env;
use std::path::{Path, PathBuf};

/// The per-run temp root the wrapper created for this suite invocation.
fn per_run_root() -> PathBuf {
    let raw = env::var("AH_TEST_TMPDIR").expect(
        "AH_TEST_TMPDIR must be set. Every test process is launched through \
         scripts/run-test-suite.sh (the nextest resource guard rejects runs \
         that were not), and that wrapper always exports it.",
    );
    assert!(
        !raw.trim().is_empty(),
        "AH_TEST_TMPDIR is set but empty; scripts/run-test-suite.sh must \
         export a real per-run directory"
    );
    PathBuf::from(raw)
}

/// Resolve a path to a form that can be compared for containment.
///
/// A raw string comparison between an environment variable and
/// `std::env::temp_dir()` is not sound on Windows: the two can legitimately
/// differ in separator (`/` vs `\`), in case, and in whether a component is
/// stored in its 8.3 short form. `canonicalize` collapses all three.
fn resolved(path: &Path) -> PathBuf {
    std::fs::canonicalize(path)
        .unwrap_or_else(|err| panic!("failed to canonicalize {}: {err}", path.display()))
}

/// The platform temp directory must resolve inside the wrapper's per-run root.
///
/// This is the assertion that fails on the pre-fix wrapper under Windows:
/// `AH_TEST_TMPDIR` pointed at `C:/Users/<user>/.aht-<hash>/run-<pid>` (the
/// pre-fix shape) while
/// `env::temp_dir()` still answered `C:\Users\<user>\AppData\Local\Temp`,
/// because only `TMPDIR` had been exported. On Unix `TMPDIR` *is* the operative
/// variable, so the same assertion pins the equivalent contract there.
#[test]
fn platform_temp_dir_resolves_under_the_per_run_test_root() {
    let root = per_run_root();
    let resolved_root = resolved(&root);

    // Check the variables the platform resolver actually reads, by name, so a
    // missing export is reported precisely rather than as a bare containment
    // failure.
    #[cfg(windows)]
    {
        for var in ["TMP", "TEMP"] {
            let value = env::var(var).unwrap_or_else(|err| {
                panic!(
                    "{var} must be exported by scripts/run-test-suite.sh on Windows \
                     ({err}). std::env::temp_dir() reads TMP, then TEMP, then \
                     USERPROFILE, then GetTempPath() — exporting only TMPDIR leaves \
                     every Rust temp file on the system volume."
                )
            });
            assert_eq!(
                resolved(Path::new(&value)),
                resolved_root,
                "{var}={value} must point at the per-run root {}",
                root.display()
            );
        }
    }
    #[cfg(unix)]
    {
        let value = env::var("TMPDIR")
            .expect("TMPDIR must be exported by scripts/run-test-suite.sh on Unix");
        assert_eq!(
            resolved(Path::new(&value)),
            resolved_root,
            "TMPDIR={value} must point at the per-run root {}",
            root.display()
        );
    }

    let temp_dir = env::temp_dir();
    assert!(
        resolved(&temp_dir).starts_with(&resolved_root),
        "std::env::temp_dir() resolved to {} but must be inside the per-run \
         test root {}. Anything written outside that root escapes the age-based \
         prune in scripts/run-test-suite.sh and leaks forever.",
        temp_dir.display(),
        root.display()
    );
}

/// The volume prefix (`C`, `D`, …) of an already-canonicalized Windows path.
#[cfg(windows)]
fn volume_prefix(path: &Path) -> String {
    use std::path::{Component, Prefix};

    match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(disk) | Prefix::VerbatimDisk(disk) => {
                (disk as char).to_ascii_uppercase().to_string()
            }
            // UNC and device paths have no drive letter; compare them
            // structurally instead of inventing one.
            other => format!("{other:?}"),
        },
        _ => panic!("{} has no volume prefix", path.display()),
    }
}

/// The per-run root must sit on the same volume as the worktree.
///
/// Windows dev boxes keep the checkout, the toolchain and `target/` on a large
/// dev volume precisely so the system volume stays free; a temp root derived
/// from `$HOME` quietly put the suite's heaviest writes back on `C:`. Deriving
/// the volume from the worktree — rather than hardcoding a drive letter — is
/// what makes this assertion host-agnostic.
///
/// `AH_TEST_TMPDIR_BASE` is the wrapper's documented explicit override, so when
/// it is set this asserts the root honours *it* instead. That is a different
/// assertion, not a skip.
#[cfg(windows)]
#[test]
fn per_run_test_root_lives_on_the_dev_volume() {
    let root = per_run_root();
    let resolved_root = resolved(&root);

    if let Some(base) = env::var_os("AH_TEST_TMPDIR_BASE") {
        let base = PathBuf::from(base);
        assert!(
            resolved_root.starts_with(resolved(&base)),
            "AH_TEST_TMPDIR_BASE={} is set, so the per-run root {} must live \
             under it",
            base.display(),
            root.display()
        );
        return;
    }

    let worktree = env::var("AH_TEST_WORKTREE_ROOT")
        .expect("AH_TEST_WORKTREE_ROOT must be exported by scripts/run-test-suite.sh");
    let worktree_volume = volume_prefix(&resolved(Path::new(&worktree)));
    let root_volume = volume_prefix(&resolved_root);
    assert_eq!(
        root_volume,
        worktree_volume,
        "the per-run test root {} is on volume {root_volume}: but the worktree \
         {worktree} is on volume {worktree_volume}:. Test temp must land on the \
         same volume as the checkout, not on the system volume.",
        root.display()
    );
}

/// Path length headroom for the chosen root.
///
/// Windows' default `MAX_PATH` is 260 characters and the suite nests fixture
/// trees, workspace copies and long test names below the per-run root, so the
/// root itself has to stay short. This is the same class of constraint the
/// macOS branch of the wrapper reasons about (the ~104-byte `sockaddr_un`
/// limit) and the reason the Windows base is the volume root rather than the
/// worktree's parent directory.
#[cfg(windows)]
#[test]
fn per_run_test_root_leaves_max_path_headroom() {
    let root = per_run_root();
    let len = root.as_os_str().len();
    // 80 characters leaves at least 180 for everything the tests nest below it
    // while still admitting a deliberately long AH_TEST_TMPDIR_BASE override.
    assert!(
        len <= 80,
        "the per-run test root {} is {len} characters long; nested tempfile \
         paths below it will exceed the 260-character MAX_PATH default",
        root.display()
    );
}

/// Every `ah` a test starts logs into the run's own log file, never into one
/// the suite inherited.
///
/// `AH_LOG_FILE` outranks `HOME` and `AH_HOME` in `ah`'s log-path resolution
/// (`ah_logging::get_standard_log_path_for_component`), so whatever the suite
/// exports is where a test's CLI and the daemon it auto-starts write, however
/// well the test isolated its home. A suite started by an agent Agent Harbor
/// launched inherits that session's `AH_LOG_FILE`, the developer's real
/// `~/Library/Logs/agent-harbor.log`, and the wrapper used to keep it: a test
/// that faked `HOME` and `AH_HOME` still started a daemon with
/// `--log-file ~/Library/Logs/agent-harbor.log`. The post-run daemon guard
/// (scripts/check-test-daemons.sh) caught that only when such a daemon was
/// still alive as the suite ended; this fails on every run that inherited it.
///
/// `AH_TEST_LOG_FILE` is the wrapper's explicit override, so when it is set
/// this asserts the wrapper honoured it instead.
#[test]
fn the_ah_log_file_is_the_runs_own() {
    let root = per_run_root();
    let log_file = env::var_os("AH_LOG_FILE").map(PathBuf::from).expect(
        "AH_LOG_FILE must be exported by scripts/run-test-suite.sh, or every `ah` a \
         test starts logs to the per-user log of the HOME it was given",
    );
    let expected = env::var_os("AH_TEST_LOG_FILE")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("ah-logs").join("agent-harbor.log"));
    assert_eq!(
        log_file,
        expected,
        "AH_LOG_FILE={} is not this run's own log ({}). An AH_LOG_FILE the suite \
         inherited (the developer's agent session exports its own) must not reach the \
         tests; name another log for the suite with AH_TEST_LOG_FILE.",
        log_file.display(),
        expected.display()
    );
}
