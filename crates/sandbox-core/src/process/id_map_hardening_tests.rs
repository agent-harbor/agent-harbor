// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression tests for the user-namespace ID-map helpers, `newuidmap` and
//! `newgidmap`, which the launcher ran by bare name (audit SEC-474, SEC-722).
//!
//! A launch that creates a user namespace without a map of its own maps it
//! through these setuid helpers when the caller has subordinate ranges in
//! `/etc/subuid` and `/etc/subgid` (`Sandbox::new`, `sbx-helper`, `ah agent
//! fs`). The launcher used to run them by bare name, after the fork, on the
//! host and outside any sandbox, with its whole environment. So the first
//! `newuidmap` on the launcher's `PATH` ran as the user: one planted in a
//! `PATH` directory the agent can fill (`node_modules/.bin`, `~/.local/bin`,
//! a dev shell's `/nix/store` entry) ran instead of the system's. Now they
//! are looked for in fixed system directories only, setuid root or with file
//! capabilities (see `super::id_map_helpers`).
//!
//! # How they run
//!
//! Each test runs as two processes, like the DNS hardening tests.
//!
//! The outer one stands for the user's shell:
//! - it plants (or not) fakes of both helpers in a directory the agent can
//!   write, first on `PATH`;
//! - it writes subordinate-range files;
//! - it runs the inner one under `unshare --user --map-root-user --mount`,
//!   with the `PATH` the scenario gives.
//!
//! The inner one is the launcher. In its own mount namespace it:
//! - binds those files over `/etc/subuid` and `/etc/subgid`. A launch then
//!   maps through the helpers whatever the host's files say;
//! - hides the host's own `newuidmap` and `newgidmap`: it binds a recording
//!   script over each, root's and executable but neither setuid nor with file
//!   capabilities, so a correct launch passes over it. Every host then runs
//!   the same scenario: NixOS's setuid wrappers, a distribution's `uidmap`
//!   package, or none at all;
//! - (optionally) mounts a tmpfs on a root-owned directory on `PATH` and puts
//!   copies of the helpers there: root-controlled, like a dev shell's
//!   `/nix/store` entries, which a launch must never run;
//! - (optionally) mounts a tmpfs on one of the fixed directories (the first
//!   of [`FIXED_DIR_CANDIDATES`] that holds neither `/bin/sh` nor `true`) and
//!   puts stand-ins for the system's helpers there, setuid or not. As this
//!   namespace's root it can set the setuid bit on its own files;
//! - launches a sandbox with a user namespace and the default ID map: the
//!   path under test.
//!
//! Inside the inner namespace, files of the outer user read as root's. So the
//! planted directory is group-writable without the sticky bit (mode 0770),
//! which the root-control rule refuses whatever its owner. On a host it would
//! be the user's own directory, which the rule refuses for its owner. It sits
//! in the test's state directory (mode 0700), so no other user can put
//! anything in either. The outer process runs `unshare`, and the launch runs
//! `true`, by the absolute path the outer process's own `PATH` gives, never
//! through the `PATH` it builds.
//!
//! Every fake records its run in a marker file: its name, its path, its
//! arguments, and whether it saw the launcher's environment. Then it exits 1.
//! The launch falls back to the single-ID map it writes itself and runs to
//! the end.
//!
//! The tests need `unshare` (util-linux), user and mount namespaces,
//! `/etc/subuid` and `/etc/subgid` to bind over, a root-owned directory to
//! mount on, and a fixed directory to mount on. A missing requirement is
//! recorded as a skip (`ci_skip_tracker`) and in the test's log, as
//! `SKIPPED`.

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{ProcessConfig, ProcessManager};
use crate::NamespaceConfig;
use crate::tests::TestLog;

/// Set, to the test's name, in the re-executed inner process.
const INNER_ENV: &str = "AH_SANDBOX_CORE_ID_MAP_HARDENING_INNER";
/// The outer process's state directory: the subordinate-range files, the
/// markers the fakes append to, and the inner process's report.
const STATE_ENV: &str = "AH_SANDBOX_CORE_ID_MAP_HARDENING_STATE";
/// The root-owned directory on `PATH` the inner process mounts its
/// root-controlled copies on, then a space and their [`Copies`]. Empty for a
/// test without them.
const PATH_COPIES_ENV: &str = "AH_SANDBOX_CORE_ID_MAP_HARDENING_PATH_COPIES";
/// The fixed directory the inner process mounts its stand-ins on, then a
/// space and their [`Copies`]. Empty for a test without them.
const FIXED_ENV: &str = "AH_SANDBOX_CORE_ID_MAP_HARDENING_FIXED";
/// The outer process's own `PATH`, without the directories the test adds:
/// where the inner process finds the host's helpers to hide, and `true`.
const HOST_PATH_ENV: &str = "AH_SANDBOX_CORE_ID_MAP_HARDENING_HOST_PATH";
/// A variable of the launcher's environment. A helper run with the fixed
/// environment does not see it.
const CANARY_ENV: &str = "AH_SANDBOX_CORE_ID_MAP_HARDENING_CANARY";
/// The canary's value.
const CANARY: &str = "the-launchers-environment";
/// The helpers under test.
const HELPERS: [&str; 2] = ["newuidmap", "newgidmap"];
/// The subordinate ranges the inner process's `/etc/subuid` and
/// `/etc/subgid` give its uid and gid (0 in its namespace). The two differ,
/// to tell which file fed which helper.
const SUBUID_START: u32 = 100_000;
/// See [`SUBUID_START`].
const SUBGID_START: u32 = 200_000;
/// Root-owned directories the inner process may mount its root-controlled
/// `PATH` copies on, the first that exists. A directory under `/tmp` would
/// not do: the rule refuses anything under a world-writable directory.
const PATH_COPIES_DIR_CANDIDATES: [&str; 4] = ["/mnt", "/srv", "/opt", "/media"];
/// Fixed directories of the setuid helpers' search the inner process may
/// mount its stand-ins on: the first that exists, after symbolic links, and
/// holds neither `/bin/sh` (the fakes' interpreter) nor `true`.
const FIXED_DIR_CANDIDATES: [&str; 3] = ["/usr/sbin", "/sbin", "/run/wrappers/bin"];
/// The setuid helpers' fixed directories, spelled out here rather than taken
/// from the code under test: a refusal names the candidate in one of them.
const SETUID_DIRS: [&str; 5] = [
    "/run/wrappers/bin",
    "/usr/bin",
    "/usr/sbin",
    "/bin",
    "/sbin",
];
/// Where a host keeps these helpers: the setuid helpers' fixed directories
/// and NixOS's system profile. The inner process hides the helpers it finds
/// there and on the host's `PATH`.
const HOST_HELPER_DIRS: [&str; 6] = [
    "/run/wrappers/bin",
    "/run/current-system/sw/bin",
    "/usr/sbin",
    "/usr/bin",
    "/sbin",
    "/bin",
];
/// How long the inner process may take, launch included.
const INNER_DEADLINE: Duration = Duration::from_secs(120);

/// The marker file the planted fakes append to.
const PLANTED_MARKER: &str = "planted-ran";
/// The marker file the root-controlled `PATH` copies append to.
const PATH_COPIES_MARKER: &str = "path-copies-ran";
/// The marker file the fixed-directory stand-ins append to.
const FIXED_MARKER: &str = "fixed-ran";
/// The marker file the scripts hiding the host's helpers append to.
const HOST_MARKER: &str = "host-ran";
/// The inner process's report of the launch: `Ok(())` or the error.
const LAUNCH_FILE: &str = "launch";
/// Why the inner process could not run the scenario, when it could not.
const NOT_RUN_FILE: &str = "not-run";
/// The host's helpers the inner process hid, one per line.
const HIDDEN_FILE: &str = "hidden";

// ---------------------------------------------------------------------------
// The tests.
// ---------------------------------------------------------------------------

/// With fakes planted first on `PATH`, and root-controlled setuid copies
/// next on it (a dev shell's store entries), the launch runs neither: only
/// the setuid stand-ins in the fixed directory, with the fixed environment.
#[test]
fn newuidmap_planted_first_on_path_never_runs() {
    const NAME: &str = "newuidmap_planted_first_on_path_never_runs";
    if is_inner(NAME) {
        run_inner();
        return;
    }
    let scenario = Scenario {
        planted: true,
        path_copies: Some(Copies::Setuid),
        fixed: Some(Copies::Setuid),
        fixed_first_on_path: false,
    };
    let Some(outcome) = run_outer(NAME, scenario) else {
        return;
    };
    outcome.assert_never_ran(PLANTED_MARKER, "planted first on PATH");
    outcome.assert_never_ran(PATH_COPIES_MARKER, "root-controlled, on PATH");
    outcome.assert_never_ran(HOST_MARKER, "of the host, hidden");
    let fixed = outcome.runs(FIXED_MARKER);
    outcome.assert_fixed_helpers_ran_with_the_mapping(&fixed);
    for run in &fixed {
        assert!(
            run.contains("canary=unset"),
            "a helper ran with the launcher's environment: {run}"
        );
    }
}

/// Copies without privilege never run, though root controls them: not on
/// `PATH` (a dev shell's store entries), not in the fixed directories
/// (NixOS's system profile). They could map nothing, so the launch uses the
/// single-ID map it writes itself.
#[test]
fn newuidmap_unprivileged_helpers_never_run() {
    const NAME: &str = "newuidmap_unprivileged_helpers_never_run";
    if is_inner(NAME) {
        run_inner();
        return;
    }
    let scenario = Scenario {
        planted: false,
        path_copies: Some(Copies::Plain),
        fixed: Some(Copies::Plain),
        fixed_first_on_path: false,
    };
    let Some(outcome) = run_outer(NAME, scenario) else {
        return;
    };
    outcome.assert_never_ran(PATH_COPIES_MARKER, "without privilege, on PATH");
    outcome.assert_never_ran(FIXED_MARKER, "without privilege, in a fixed directory");
    outcome.assert_never_ran(HOST_MARKER, "of the host, hidden");
    let launch = outcome.launch.as_deref().unwrap_or_default();
    assert!(
        launch.starts_with("Ok"),
        "without privileged helpers, the launch uses the single-ID map: {launch}"
    );
}

/// The control: setuid stand-ins in the fixed directory run with the
/// caller's subordinate ranges. With that directory first on `PATH`, this
/// holds before and after the fix, and shows that the harness sees a helper
/// run.
#[test]
fn newuidmap_control_privileged_helpers_run() {
    const NAME: &str = "newuidmap_control_privileged_helpers_run";
    if is_inner(NAME) {
        run_inner();
        return;
    }
    let scenario = Scenario {
        planted: false,
        path_copies: None,
        fixed: Some(Copies::Setuid),
        fixed_first_on_path: true,
    };
    let Some(outcome) = run_outer(NAME, scenario) else {
        return;
    };
    outcome.assert_fixed_helpers_ran_with_the_mapping(&outcome.runs(FIXED_MARKER));
}

/// Setuid stand-ins in a fixed directory anyone can write never run: the
/// launch fails before the sandbox forks, since nothing can map the
/// subordinate ranges safely, and names them.
#[test]
fn newuidmap_where_root_does_not_control_never_runs_and_fails_closed() {
    const NAME: &str = "newuidmap_where_root_does_not_control_never_runs_and_fails_closed";
    if is_inner(NAME) {
        run_inner();
        return;
    }
    let scenario = Scenario {
        planted: false,
        path_copies: None,
        fixed: Some(Copies::SetuidWorldWritable),
        fixed_first_on_path: true,
    };
    let Some(outcome) = run_outer(NAME, scenario) else {
        return;
    };
    outcome.assert_never_ran(FIXED_MARKER, "in a world-writable fixed directory");
    outcome.assert_never_ran(HOST_MARKER, "of the host, hidden");
    let launch = outcome.launch.as_deref().unwrap_or_default();
    assert!(
        launch.starts_with("Err"),
        "with only helpers root does not control, the launch must refuse to map the \
         subordinate ranges: {launch}"
    );
    for helper in HELPERS {
        assert!(
            outcome
                .fixed_candidates(helper)
                .iter()
                .any(|candidate| launch.contains(&candidate.display().to_string())),
            "the refusal names the refused {helper}: {launch}"
        );
    }
}

// ---------------------------------------------------------------------------
// The outer process.
// ---------------------------------------------------------------------------

/// What a test sets up.
#[derive(Clone, Copy)]
struct Scenario {
    /// Fakes planted first on `PATH`, in a directory the agent can write.
    planted: bool,
    /// Root-controlled copies on `PATH`, after the planted ones.
    path_copies: Option<Copies>,
    /// Stand-ins in a fixed directory.
    fixed: Option<Copies>,
    /// Whether the fixed directory comes first on `PATH`, so that a launch
    /// that looks the helpers up there reaches the stand-ins too.
    fixed_first_on_path: bool,
}

/// How a set of copies of the helpers is made.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Copies {
    /// Root's, mode 0755: no privilege.
    Plain,
    /// Root's, setuid (mode 04755), in a directory only root writes.
    Setuid,
    /// Root's, setuid (mode 04755), in a directory anyone writes.
    SetuidWorldWritable,
}

impl Copies {
    fn token(self) -> &'static str {
        match self {
            Copies::Plain => "plain",
            Copies::Setuid => "setuid",
            Copies::SetuidWorldWritable => "setuid-world-writable",
        }
    }

    fn from_token(token: &str) -> Option<Self> {
        [Copies::Plain, Copies::Setuid, Copies::SetuidWorldWritable]
            .into_iter()
            .find(|copies| copies.token() == token)
    }

    /// The mode of the files.
    fn file_mode(self) -> u32 {
        match self {
            Copies::Plain => 0o755,
            Copies::Setuid | Copies::SetuidWorldWritable => 0o4755,
        }
    }

    /// The mode of the tmpfs they are on.
    fn dir_mode(self) -> &'static str {
        match self {
            Copies::Plain | Copies::Setuid => "mode=0755",
            Copies::SetuidWorldWritable => "mode=0777",
        }
    }
}

/// What the inner process and the fakes left behind.
struct Outcome {
    /// The state directory's markers, by name.
    markers: Vec<(&'static str, Option<String>)>,
    /// The inner process's report of the launch.
    launch: Option<String>,
    /// The fixed directory the stand-ins were in, after symbolic links.
    fixed_dir: Option<PathBuf>,
}

impl Outcome {
    /// One line per run of a fake that appends to `marker`.
    fn runs(&self, marker: &str) -> Vec<String> {
        self.markers
            .iter()
            .find(|(name, _)| *name == marker)
            .and_then(|(_, ran)| ran.as_deref())
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn assert_never_ran(&self, marker: &str, what: &str) {
        let runs = self.runs(marker);
        assert!(
            runs.is_empty(),
            "the launch ran a newuidmap/newgidmap {what}: {runs:?}"
        );
    }

    /// Both stand-ins in the fixed directory ran, each with the subordinate
    /// range of its own file: `<pid> 0 <start> 1 0 0 1` (namespace id 0 to
    /// the range's first id, and the caller's id, 0 in the inner namespace,
    /// to itself).
    fn assert_fixed_helpers_ran_with_the_mapping(&self, runs: &[String]) {
        let fixed = self.fixed_dir.as_deref().expect("a fixed directory");
        for (helper, start) in [("newuidmap", SUBUID_START), ("newgidmap", SUBGID_START)] {
            let prefix = format!("{helper} path={} ", fixed.join(helper).display());
            let expected = format!(" 0 {start} 1 0 0 1");
            assert!(
                runs.iter().any(|run| run.starts_with(&prefix) && run.ends_with(&expected)),
                "the fixed directory's {helper} did not run with `<pid>{expected}`: {runs:?}"
            );
        }
    }

    /// The paths a refusal may name for the stand-in `helper`: the fixed
    /// directories that lead to the one it was in.
    fn fixed_candidates(&self, helper: &str) -> Vec<PathBuf> {
        let fixed = self.fixed_dir.as_deref().expect("a fixed directory");
        SETUID_DIRS
            .iter()
            .filter(|dir| std::fs::canonicalize(dir).is_ok_and(|dir| dir == fixed))
            .map(|dir| Path::new(dir).join(helper))
            .collect()
    }
}

fn is_inner(name: &str) -> bool {
    std::env::var_os(INNER_ENV).is_some_and(|value| value == name)
}

/// The `unshare` arguments that give the inner process its own user and
/// mount namespaces, as their root, up to `--`.
const UNSHARE_ARGS: [&str; 4] = ["--user", "--map-root-user", "--mount", "--"];

/// Set up `scenario`, run the inner process and collect what it left.
/// `None` when the test cannot run here, which is recorded as a skip.
fn run_outer(name: &str, scenario: Scenario) -> Option<Outcome> {
    let mut log = TestLog::new(name);
    let skip = |log: &mut TestLog, reason: &str| {
        log.record(format_args!("SKIPPED: {reason}"));
        ci_skip_tracker::record_skipped_test(name, reason);
    };
    let host_path = std::env::var_os("PATH").unwrap_or_default();
    let Some(unshare) = find_in_path(&host_path, "unshare").filter(|unshare| can_unshare(unshare))
    else {
        skip(
            &mut log,
            "`unshare --user --map-root-user --mount` is unavailable (util-linux or user \
             namespaces)",
        );
        return None;
    };
    let path_copies_dir = match scenario.path_copies {
        Some(_) => match PATH_COPIES_DIR_CANDIDATES.iter().find(|dir| Path::new(dir).is_dir()) {
            Some(dir) => Some(PathBuf::from(dir)),
            None => {
                skip(
                    &mut log,
                    "no root-owned directory to mount the PATH copies on",
                );
                return None;
            }
        },
        None => None,
    };
    let fixed_dir = match scenario.fixed {
        Some(_) => match fixed_stand_in_dir(&host_path) {
            Some(dir) => Some(dir),
            None => {
                skip(
                    &mut log,
                    "no fixed directory without /bin/sh and `true` to mount the stand-ins on",
                );
                return None;
            }
        },
        None => None,
    };

    let state = tempfile::tempdir().expect("the state directory");
    // Private to the test's user. The inner namespace's root is that same
    // user, so it and the fakes it runs can write here; nobody else can plant
    // or link anything here.
    std::fs::set_permissions(state.path(), std::fs::Permissions::from_mode(0o700))
        .expect("chmod the state directory");
    for (file, start) in [("subuid", SUBUID_START), ("subgid", SUBGID_START)] {
        // The caller's id is 0 in the inner namespace; a numeric entry
        // matches it whatever `$USER` says.
        std::fs::write(state.path().join(file), format!("0:{start}:65536\n"))
            .expect("write a subordinate-range file");
    }
    let planted = scenario.planted.then(|| plant(state.path()));

    let mut path: Vec<PathBuf> = Vec::new();
    if scenario.fixed_first_on_path {
        path.extend(fixed_dir.clone());
    }
    path.extend(planted.iter().cloned());
    path.extend(path_copies_dir.clone());
    path.extend(std::env::split_paths(&host_path));
    let path = std::env::join_paths(path).expect("join PATH");
    log.record(format_args!("PATH: {}", path.to_string_lossy()));
    log.record(format_args!("fixed directory: {fixed_dir:?}"));

    let setting = |dir: &Option<PathBuf>, copies: Option<Copies>| match (dir, copies) {
        (Some(dir), Some(copies)) => format!("{} {}", dir.display(), copies.token()),
        _ => String::new(),
    };
    let exe = std::env::current_exe().expect("the test binary");
    let module = module_path!().split_once("::").map_or(module_path!(), |(_, m)| m);
    let stdout_path = state.path().join("inner-stdout");
    let stderr_path = state.path().join("inner-stderr");
    let mut command = std::process::Command::new(&unshare);
    command
        .args(UNSHARE_ARGS)
        .arg(&exe)
        .args(["--exact", &format!("{module}::{name}"), "--nocapture"])
        .args(["--test-threads", "1"])
        .env(INNER_ENV, name)
        .env(STATE_ENV, state.path())
        .env(
            PATH_COPIES_ENV,
            setting(&path_copies_dir, scenario.path_copies),
        )
        .env(FIXED_ENV, setting(&fixed_dir, scenario.fixed))
        .env(HOST_PATH_ENV, &host_path)
        .env(CANARY_ENV, CANARY)
        .env("PATH", &path)
        .stdin(std::process::Stdio::null())
        .stdout(std::fs::File::create(&stdout_path).expect("the inner stdout file"))
        .stderr(std::fs::File::create(&stderr_path).expect("the inner stderr file"));
    let status = run_with_deadline(&mut command, INNER_DEADLINE);
    let read = |file: &str| std::fs::read_to_string(state.path().join(file)).ok();
    let stdout = std::fs::read_to_string(&stdout_path).unwrap_or_default();
    let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    log.record(format_args!("inner status: {status:?}"));
    log.record(format_args!("inner stdout:\n{stdout}"));
    log.record(format_args!("inner stderr:\n{stderr}"));

    let outcome = Outcome {
        markers: [
            PLANTED_MARKER,
            PATH_COPIES_MARKER,
            FIXED_MARKER,
            HOST_MARKER,
        ]
        .into_iter()
        .map(|marker| (marker, read(marker)))
        .collect(),
        launch: read(LAUNCH_FILE),
        fixed_dir,
    };
    for (marker, ran) in &outcome.markers {
        log.record(format_args!("{marker}: {ran:?}"));
    }
    log.record(format_args!("launch: {:?}", outcome.launch));
    if let Some(hidden) = read(HIDDEN_FILE) {
        log.record(format_args!("host helpers hidden: {hidden:?}"));
    }
    if let Some(not_run) = read(NOT_RUN_FILE) {
        skip(&mut log, &format!("NOT RUN: {not_run}"));
        return None;
    }
    // Show the decisive lines of the inner run inline; the full output is in
    // the log, whose path the log prints on failure.
    let tail = |text: &str| {
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(25)..].join("\n")
    };
    assert!(
        status.as_ref().is_ok_and(std::process::ExitStatus::success),
        "the inner run failed ({status:?}):\n{}\n{}",
        tail(&stdout),
        tail(&stderr)
    );
    // `--exact` on a renamed test would run nothing and pass.
    assert!(
        stdout.contains("1 passed"),
        "the inner run did not run the test"
    );
    assert!(outcome.launch.is_some(), "the inner run did not launch");
    Some(outcome)
}

/// Run `command` to its end, or kill it at `deadline`. Its output goes to
/// the files the caller set.
fn run_with_deadline(
    command: &mut std::process::Command,
    deadline: Duration,
) -> Result<std::process::ExitStatus, String> {
    let mut child = command.spawn().map_err(|e| format!("spawn: {e}"))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if started.elapsed() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("killed after {deadline:?}"));
            }
            Err(e) => return Err(format!("wait: {e}")),
        }
    }
}

/// Whether `unshare` can give this process new user and mount namespaces.
fn can_unshare(unshare: &Path) -> bool {
    std::process::Command::new(unshare)
        .args(UNSHARE_ARGS)
        .arg("true")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// The first executable regular file `name` in the absolute entries of
/// `path`. The tests look programs up in the outer process's own `PATH`
/// with this, never through the `PATH` they build, whose first entry is the
/// planted directory.
fn find_in_path(path: &OsStr, name: &str) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|file| {
            std::fs::metadata(file)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

/// The first of [`FIXED_DIR_CANDIDATES`] that exists, after symbolic links,
/// and holds neither `/bin/sh` nor the `true` on `host_path`: mounting over
/// it hides neither.
fn fixed_stand_in_dir(host_path: &OsStr) -> Option<PathBuf> {
    let needed: Vec<PathBuf> = [
        Some(PathBuf::from("/bin/sh")),
        find_in_path(host_path, "true"),
    ]
    .into_iter()
    .flatten()
    .filter_map(|program| std::fs::canonicalize(program).ok())
    .filter_map(|program| program.parent().map(Path::to_path_buf))
    .collect();
    FIXED_DIR_CANDIDATES
        .iter()
        .filter_map(|dir| std::fs::canonicalize(dir).ok())
        .find(|dir| dir.is_dir() && !needed.contains(dir))
}

/// The host's own `newuidmap` and `newgidmap`: those on `host_path` (the
/// outer process's `PATH`) and in [`HOST_HELPER_DIRS`], whoever controls
/// them, each once.
fn host_helper_files(host_path: &OsStr) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let dirs = std::env::split_paths(host_path)
        .chain(HOST_HELPER_DIRS.iter().map(PathBuf::from))
        .filter(|dir| dir.is_absolute());
    for dir in dirs {
        for helper in HELPERS {
            let file = dir.join(helper);
            if std::fs::metadata(&file).is_ok() && !files.contains(&file) {
                files.push(file);
            }
        }
    }
    files
}

/// A fake helper's script: it appends one line to `marker` and fails, so
/// the launch falls back to the map it writes itself. The marker's path is
/// in the script, not in the environment, which a helper run with the fixed
/// environment does not have.
fn fake_helper_script(name: &str, marker: &Path) -> String {
    format!(
        "#!/bin/sh\necho \"{name} path=$0 canary=${{{CANARY_ENV}-unset}} args=$*\" >> '{}'\nexit 1\n",
        marker.display()
    )
}

/// Write fakes of both helpers into `dir`, with `mode`.
fn write_fakes(dir: &Path, marker: &Path, mode: u32) {
    for name in HELPERS {
        let path = dir.join(name);
        std::fs::write(&path, fake_helper_script(name, marker)).expect("write a fake helper");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
            .expect("chmod a fake helper");
    }
}

/// The planted fakes, in a directory the agent can write: group-writable
/// without the sticky bit, which the root-control rule refuses whatever its
/// owner (see the module documentation). It sits in the private `state`
/// directory, so no other user can put anything in it. Setuid, so that only
/// where they are keeps them from running.
fn plant(state: &Path) -> PathBuf {
    let dir = state.join("planted");
    std::fs::create_dir(&dir).expect("the planted directory");
    write_fakes(&dir, &state.join(PLANTED_MARKER), 0o4755);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o770))
        .expect("chmod the planted directory");
    dir
}

// ---------------------------------------------------------------------------
// The inner process: root of a new user and mount namespace.
// ---------------------------------------------------------------------------

/// A directory and how to fill it, from [`PATH_COPIES_ENV`] or
/// [`FIXED_ENV`].
fn setting(var: &str) -> Option<(PathBuf, Copies)> {
    let value = std::env::var(var).ok().filter(|value| !value.is_empty())?;
    let (dir, token) = value.rsplit_once(' ')?;
    Some((PathBuf::from(dir), Copies::from_token(token)?))
}

/// Prepare the launcher's view (subordinate ranges, the host's helpers
/// hidden, copies and stand-ins) and launch a sandbox with a user namespace
/// and the default ID map. Writes the launch's result, or why it could not
/// run, into the state directory.
fn run_inner() {
    let state = PathBuf::from(std::env::var_os(STATE_ENV).expect("the state directory"));
    let host_path = std::env::var_os(HOST_PATH_ENV).expect("the host's PATH");
    let not_run = |reason: String| {
        std::fs::write(state.join(NOT_RUN_FILE), &reason).expect("write the not-run file");
    };
    for (file, target) in [("subuid", "/etc/subuid"), ("subgid", "/etc/subgid")] {
        if !Path::new(target).is_file() {
            return not_run(format!(
                "{target} does not exist, so nothing can stand in for it"
            ));
        }
        if let Err(e) = bind(&state.join(file), Path::new(target)) {
            return not_run(format!("cannot bind a file over {target}: {e}"));
        }
    }
    // The host's own helpers, hidden behind a recording script of root's
    // without privilege: a correct launch passes over it.
    let hidden = host_helper_files(&host_path);
    let hider = state.join("hider");
    std::fs::create_dir(&hider).expect("the hider directory");
    write_fakes(&hider, &state.join(HOST_MARKER), 0o755);
    for file in &hidden {
        let name = file.file_name().and_then(OsStr::to_str).unwrap_or_default();
        if let Err(e) = bind(&hider.join(name), file) {
            return not_run(format!("cannot hide the host's {}: {e}", file.display()));
        }
    }
    let hidden: Vec<String> = hidden.iter().map(|file| file.display().to_string()).collect();
    std::fs::write(state.join(HIDDEN_FILE), hidden.join("\n")).expect("write the hidden file");
    let Some(true_program) =
        find_in_path(&host_path, "true").and_then(|program| program.to_str().map(str::to_string))
    else {
        return not_run("no `true` on the host's PATH".to_string());
    };
    for (var, marker) in [
        (PATH_COPIES_ENV, PATH_COPIES_MARKER),
        (FIXED_ENV, FIXED_MARKER),
    ] {
        let Some((dir, copies)) = setting(var) else {
            continue;
        };
        if let Err(e) = mount_tmpfs(&dir, copies.dir_mode()) {
            return not_run(format!("cannot mount a tmpfs on {}: {e}", dir.display()));
        }
        write_fakes(&dir, &state.join(marker), copies.file_mode());
    }

    // A full-sandbox launch would create Agent Harbor paths in the home;
    // this one only creates a user namespace, but stays in a scratch home
    // all the same.
    let _user_env = crate::scratch_user_env::ScratchUserEnv::new();
    let result = ProcessManager::with_config(ProcessConfig {
        command: vec![true_program],
        ..Default::default()
    })
    .with_namespace_config(NamespaceConfig {
        user_ns: true,
        ..NamespaceConfig::default()
    })
    .exec_as_pid1();
    std::fs::write(state.join(LAUNCH_FILE), format!("{result:?}")).expect("write the launch file");
}

/// Bind `source` over `target`, in this process's own mount namespace.
fn bind(source: &Path, target: &Path) -> nix::Result<()> {
    nix::mount::mount(
        Some(source),
        target,
        None::<&str>,
        nix::mount::MsFlags::MS_BIND,
        None::<&str>,
    )
}

/// Mount an empty tmpfs on `dir` with `mode` (`mode=0755`), owned by this
/// namespace's root.
fn mount_tmpfs(dir: &Path, mode: &str) -> nix::Result<()> {
    nix::mount::mount(
        Some("tmpfs"),
        dir,
        Some("tmpfs"),
        nix::mount::MsFlags::MS_NODEV,
        Some(mode),
    )
}
