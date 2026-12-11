// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression tests for the user-namespace ID-map helpers, `newuidmap` and
//! `newgidmap`, which the launcher ran by bare name (audit #474).
//!
//! A launch that creates a user namespace without a map of its own maps it
//! through these setuid helpers when the caller has subordinate ranges in
//! `/etc/subuid` and `/etc/subgid` (`Sandbox::new`, `sbx-helper`, `ah agent
//! fs`). The launcher used to run them by bare name, after the fork, on the
//! host and outside any sandbox, with its whole environment. So the first
//! `newuidmap` on the launcher's `PATH` ran as the user. One planted in a
//! writable `PATH` directory (`node_modules/.bin`, `~/.local/bin`) ran
//! instead of the system's.
//!
//! # How they run
//!
//! Each test runs as two processes, like the DNS hardening tests.
//!
//! The outer one stands for the user's shell:
//! - it plants (or not) fake `newuidmap` and `newgidmap` in a directory the
//!   agent can write;
//! - it writes subordinate-range files;
//! - it runs the inner one under `unshare --user --map-root-user --mount`,
//!   with the planted directory first on `PATH`.
//!
//! The inner one is the launcher. In its own mount namespace it:
//! - binds those files over `/etc/subuid` and `/etc/subgid`. A launch then
//!   maps through the helpers whatever the host's files say;
//! - hides the host's own `newuidmap` and `newgidmap` (binds `/dev/null` over
//!   each), so every host runs the same scenario: NixOS's setuid wrappers, a
//!   distribution's `uidmap` package, or none at all;
//! - (optionally) mounts a tmpfs on a root-owned directory and puts stand-ins
//!   for the system's helpers there. They are the root-controlled
//!   `newuidmap`/`newgidmap` a launch must run, standing for the setuid ones
//!   in `/run/wrappers/bin` (NixOS) or `/usr/bin`;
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
//! through the `PATH` it builds with the planted directory first.
//!
//! Every fake records its run in a marker file: its name, its arguments, and
//! whether it saw the launcher's environment. Then it exits 1. The launch
//! falls back to the single-ID map it writes itself and runs to the end.
//!
//! The tests need `unshare` (util-linux), user and mount namespaces,
//! `/etc/subuid` and `/etc/subgid` to bind over, and a root-owned directory
//! to mount on. A missing requirement is recorded as a skip
//! (`ci_skip_tracker`) and in the test's log.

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
/// The root-owned directory the inner process mounts its stand-ins for the
/// system's helpers on. Empty for a test without them.
const TRUSTED_ENV: &str = "AH_SANDBOX_CORE_ID_MAP_HARDENING_TRUSTED";
/// The outer process's own `PATH`, without the planted and stand-in
/// directories: where the inner process finds the host's helpers to hide,
/// and `true`.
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
/// Root-owned directories the inner process may mount its tmpfs on, the
/// first that exists. A directory under `/tmp` would not do: the rule
/// refuses anything under a world-writable directory.
const TRUSTED_DIR_CANDIDATES: [&str; 4] = ["/mnt", "/srv", "/opt", "/media"];
/// Where a host keeps these helpers, spelled out here rather than taken from
/// the code under test: NixOS's setuid wrappers, its system profile, then the
/// standard system directories. The inner process hides the helpers it finds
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
/// The marker file the root-controlled stand-ins append to.
const TRUSTED_MARKER: &str = "trusted-ran";
/// The inner process's report of the launch: `Ok(())` or the error.
const LAUNCH_FILE: &str = "launch";
/// Why the inner process could not run the scenario, when it could not.
const NOT_RUN_FILE: &str = "not-run";
/// The host's helpers the inner process hid, one per line.
const HIDDEN_FILE: &str = "hidden";

// ---------------------------------------------------------------------------
// The tests.
// ---------------------------------------------------------------------------

/// With fake `newuidmap` and `newgidmap` planted first on `PATH`, and the
/// root-controlled ones later on it, the launch runs the root-controlled
/// ones, with the fixed environment, and never the planted ones.
#[test]
fn newuidmap_planted_first_on_path_never_runs() {
    const NAME: &str = "newuidmap_planted_first_on_path_never_runs";
    if is_inner(NAME) {
        run_inner();
        return;
    }
    let Some(outcome) = run_outer(NAME, Planting::FirstOnPath, Trusted::Mounted) else {
        return;
    };
    assert_eq!(
        outcome.planted_ran, None,
        "the launch ran a newuidmap/newgidmap planted on PATH"
    );
    let trusted = outcome.trusted_runs();
    assert_helpers_ran_with_the_mapping(&trusted);
    for run in &trusted {
        assert!(
            run.contains("canary=unset"),
            "a helper ran with the launcher's environment: {run}"
        );
    }
}

/// The control: with nothing planted, the root-controlled `newuidmap` and
/// `newgidmap` on `PATH` run with the caller's subordinate ranges. This holds
/// before and after the fix, and shows that the harness sees a helper run.
#[test]
fn newuidmap_control_root_controlled_helpers_run() {
    const NAME: &str = "newuidmap_control_root_controlled_helpers_run";
    if is_inner(NAME) {
        run_inner();
        return;
    }
    let Some(outcome) = run_outer(NAME, Planting::None, Trusted::Mounted) else {
        return;
    };
    assert_helpers_ran_with_the_mapping(&outcome.trusted_runs());
}

/// With fake `newuidmap` and `newgidmap` planted first on `PATH`, and no
/// root-controlled ones (the host's own are hidden), the planted ones never
/// run: the launch fails before the sandbox forks, since nothing can map the
/// subordinate ranges safely, and names the planted candidates.
#[test]
fn newuidmap_only_planted_never_runs_and_fails_closed() {
    const NAME: &str = "newuidmap_only_planted_never_runs_and_fails_closed";
    if is_inner(NAME) {
        run_inner();
        return;
    }
    let Some(outcome) = run_outer(NAME, Planting::FirstOnPath, Trusted::None) else {
        return;
    };
    assert_eq!(
        outcome.planted_ran, None,
        "the launch ran a newuidmap/newgidmap planted on PATH"
    );
    let launch = outcome.launch.as_deref().unwrap_or_default();
    let planted = outcome.planted_dir.as_deref().expect("planted");
    assert!(
        launch.starts_with("Err") && launch.contains("newuidmap"),
        "with only planted helpers, the launch must refuse to map the subordinate ranges, \
         naming newuidmap: {launch}"
    );
    for helper in HELPERS {
        assert!(
            launch.contains(&planted.join(helper).display().to_string()),
            "the refusal names the skipped planted {helper}: {launch}"
        );
    }
}

/// Both helpers ran, each with the subordinate range of its own file:
/// `<pid> 0 <start> 1 0 0 1` (namespace id 0 to the range's first id, and the
/// caller's id, 0 in the inner namespace, to itself).
fn assert_helpers_ran_with_the_mapping(runs: &[String]) {
    for (helper, start) in [("newuidmap", SUBUID_START), ("newgidmap", SUBGID_START)] {
        let expected = format!(" 0 {start} 1 0 0 1");
        assert!(
            runs.iter()
                .any(|run| run.starts_with(&format!("{helper} ")) && run.ends_with(&expected)),
            "the root-controlled {helper} did not run with `<pid>{expected}`: {runs:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// The outer process.
// ---------------------------------------------------------------------------

/// Whether fakes are planted first on `PATH`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Planting {
    FirstOnPath,
    None,
}

/// Whether the inner process mounts root-controlled stand-ins on `PATH`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Trusted {
    Mounted,
    None,
}

/// What the inner process and the fakes left behind.
struct Outcome {
    /// What the planted fakes wrote, if any ran.
    planted_ran: Option<String>,
    /// What the root-controlled stand-ins wrote, if any ran.
    trusted_ran: Option<String>,
    /// The inner process's report of the launch.
    launch: Option<String>,
    /// The planted directory, if any.
    planted_dir: Option<PathBuf>,
}

impl Outcome {
    /// One line per run of a root-controlled stand-in.
    fn trusted_runs(&self) -> Vec<String> {
        self.trusted_ran
            .as_deref()
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
}

fn is_inner(name: &str) -> bool {
    std::env::var_os(INNER_ENV).is_some_and(|value| value == name)
}

/// The `unshare` arguments that give the inner process its own user and
/// mount namespaces, as their root, up to `--`.
const UNSHARE_ARGS: [&str; 4] = ["--user", "--map-root-user", "--mount", "--"];

/// Plant (or not), run the inner process and collect what it left. `None`
/// when the test cannot run here, which is recorded as a skip.
fn run_outer(name: &str, planting: Planting, trusted: Trusted) -> Option<Outcome> {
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
    let trusted_dir = match trusted {
        Trusted::Mounted => match TRUSTED_DIR_CANDIDATES.iter().find(|dir| Path::new(dir).is_dir())
        {
            Some(dir) => Some(PathBuf::from(dir)),
            None => {
                skip(
                    &mut log,
                    "no root-owned directory to mount the stand-ins on",
                );
                return None;
            }
        },
        Trusted::None => None,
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
    let planted = (planting == Planting::FirstOnPath)
        .then(|| plant(state.path(), &state.path().join(PLANTED_MARKER)));

    let mut path: Vec<PathBuf> = planted.iter().cloned().collect();
    path.extend(trusted_dir.clone());
    path.extend(std::env::split_paths(&host_path));
    let path = std::env::join_paths(path).expect("join PATH");
    log.record(format_args!("PATH: {}", path.to_string_lossy()));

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
            TRUSTED_ENV,
            trusted_dir.as_deref().map(Path::as_os_str).unwrap_or_default(),
        )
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
        planted_ran: read(PLANTED_MARKER),
        trusted_ran: read(TRUSTED_MARKER),
        launch: read(LAUNCH_FILE),
        planted_dir: planted,
    };
    log.record(format_args!(
        "planted helpers ran: {:?}",
        outcome.planted_ran
    ));
    log.record(format_args!(
        "trusted helpers ran: {:?}",
        outcome.trusted_ran
    ));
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

/// Write executable fakes of both helpers into `dir`.
fn write_fakes(dir: &Path, marker: &Path) {
    for name in HELPERS {
        let path = dir.join(name);
        std::fs::write(&path, fake_helper_script(name, marker)).expect("write a fake helper");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod a fake helper");
    }
}

/// The planted fakes, in a directory the agent can write: group-writable
/// without the sticky bit, which the root-control rule refuses whatever its
/// owner (see the module documentation). It sits in the private `state`
/// directory, so no other user can put anything in it.
fn plant(state: &Path, marker: &Path) -> PathBuf {
    let dir = state.join("planted");
    std::fs::create_dir(&dir).expect("the planted directory");
    write_fakes(&dir, marker);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o770))
        .expect("chmod the planted directory");
    dir
}

// ---------------------------------------------------------------------------
// The inner process: root of a new user and mount namespace.
// ---------------------------------------------------------------------------

/// Prepare the launcher's view (subordinate ranges, the host's helpers
/// hidden, stand-ins) and launch a sandbox with a user namespace and the
/// default ID map. Writes the launch's result, or why it could not run, into
/// the state directory.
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
    // The host's own helpers, hidden: `/dev/null` is no executable file, so a
    // launch can neither resolve one nor run it.
    let hidden = host_helper_files(&host_path);
    for file in &hidden {
        if let Err(e) = bind(Path::new("/dev/null"), file) {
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
    let trusted = std::env::var_os(TRUSTED_ENV).filter(|dir| !dir.is_empty()).map(PathBuf::from);
    if let Some(dir) = &trusted {
        if let Err(e) = mount_tmpfs(dir) {
            return not_run(format!("cannot mount a tmpfs on {}: {e}", dir.display()));
        }
        write_fakes(dir, &state.join(TRUSTED_MARKER));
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

/// Mount an empty tmpfs on `dir`, owned by this namespace's root and not
/// writable by anyone else.
fn mount_tmpfs(dir: &Path) -> nix::Result<()> {
    nix::mount::mount(
        Some("tmpfs"),
        dir,
        Some("tmpfs"),
        nix::mount::MsFlags::MS_NODEV,
        Some("mode=0755"),
    )
}
