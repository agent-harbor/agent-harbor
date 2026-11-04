// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression scenarios for
//! `issues/2026-10-31-a-launch-with-fs-snapshots-disable-snapshots-the-whole-home-dataset-on-every-tool-call.org`,
//! through the real `ah` binary against the **ZFS test pool** and this
//! checkout's snapshots daemon.
//!
//! The leak: `ah claude --no-sandbox --working-copy in-place --fs-snapshots
//! disable --home-isolation host` (the `ai --ah-lite` launch) installed a
//! `PostToolUse` hook running `ah agent fs snapshot`, which auto-detected ZFS
//! and took a retained snapshot of the WHOLE dataset containing the working
//! directory (the user's home) after every Bash/Edit call. Nothing collected
//! them without a per-user `ah` daemon, and `ah gc zfs-snapshots` could not
//! destroy them as an unprivileged user and still exited 0.
//!
//! Scenarios (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Continuous
//! snapshots are opt-in" and § "What a retained ZFS snapshot may capture";
//! `specs/Task-Resource-Management.md` § "Owner death and the leak GC";
//! `specs/CLI/gc.md` § "ah gc zfs-snapshots"):
//!
//! - S1: the ah-lite launch, with a stand-in `claude` that runs every
//!   `PostToolUse` hook it was given (and, like an older build's settings file,
//!   a stale snapshot hook), takes no snapshot.
//! - S2: the same launch without `--fs-snapshots` takes none either.
//! - S4: an opted-in snapshot of a working directory that is only a
//!   subdirectory of a dataset is refused; retained snapshots past the bounds
//!   whose owners died are collected by the next allocating process, with no
//!   `ah` daemon running.
//! - E: `ah gc zfs-snapshots --apply` destroys daemon-created retained
//!   snapshots as an unprivileged user (sudo unavailable), and a run with any
//!   failure exits non-zero.
//!
//! Isolation: every object a test creates is tagged with a unique
//! `AH_DEPLOYMENT_ID`, so it counts, collects and cleans up only its own
//! snapshots even though other sessions use the same test dataset; `HOME`,
//! `AH_HOME`, the XDG directories and the owner registry are temporary; the
//! daemon socket is pinned into every child (never the machine-wide one).
//! Needs `zfs`, the mounted ZFS test dataset and a snapshots daemon serving it;
//! without them each test records a tracked skip.

#![cfg(target_os = "linux")]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::SystemTime;

use ah_fs_snapshots_daemon::client::DaemonClient;
use ah_fs_snapshots_daemon::types::ZfsExactResourcePolicy;

const AH: &str = env!("CARGO_BIN_EXE_ah");

/// Variables of the runner's own environment that would change the answer.
const AMBIENT: &[&str] = &[
    "AH_FS_SNAPSHOTS",
    "AH_WORKING_COPY",
    "AH_CONTINUOUS_SNAPSHOTS",
    "AH_SNAPSHOT_PROVIDER",
    "AH_SNAPSHOT_CLEANUP_TOKEN",
    "AH_BRANCH_ID",
    "AH_BRANCH_PATH",
    "AH_BRANCH_EXEC_PATH",
    "AH_BRANCH_EXEC_INODE",
    "AH_BRANCH_PROVIDER",
    "AH_BRANCH_TASK_ID",
    "AH_RECORDER_IPC_SOCKET",
    "AH_REMOTE_SERVER",
    "AH_REST_BASE_URL",
    "AH_API_BASE_URL",
    "AH_LEAK_GC_INTERVAL_SECS",
    "AH_LEAK_GC_RETAINED_MAX_PER_DATASET",
    "AH_LEAK_GC_RETAINED_MIN_AGE_SECS",
    "AH_ZFS_LEASE_TTL_SECS",
    "IN_AGENT_SHELL",
    "TMUX",
    "_AH_TEST_HOME",
];

struct Log {
    path: PathBuf,
    file: std::fs::File,
}

impl Log {
    fn new(test: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/fs_snapshot_leak_zfs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn note(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", line.as_ref());
    }

    fn output(&mut self, what: &str, out: &Output) {
        self.note(format!(
            "== {what}: {}\n-- stdout:\n{}\n-- stderr:\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    fn fail(&mut self, message: impl AsRef<str>) -> ! {
        self.note(format!("FAILED: {}", message.as_ref()));
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        panic!(
            "{}\nfull log: {} ({size} bytes)",
            message.as_ref(),
            self.path.display()
        );
    }
}

/// The ZFS test dataset, its mount point and the daemon socket.
struct ZfsTestPool {
    dataset: String,
    mount: PathBuf,
    socket: PathBuf,
}

fn zfs_test_pool() -> Result<ZfsTestPool, String> {
    which::which("zfs").map_err(|_| "zfs is not available".to_string())?;
    let dataset = ah_cli::test_config::zfs::dataset_path();
    let mount = ah_cli::test_config::get_zfs_test_mount_point()
        .map_err(|error| format!("the ZFS test dataset is not mounted: {error}"))?;
    let socket = ah_domain_types::test_harness::isolated_snapshots_socket()?;
    let client = DaemonClient::with_socket_path(&socket);
    client.ping().map_err(|error| {
        format!(
            "no snapshots daemon answers at {}: {error}",
            socket.display()
        )
    })?;
    client.validate_zfs_owned_protocol(&dataset).map_err(|error| {
        format!(
            "the snapshots daemon at {} cannot manage {dataset}: {error}",
            socket.display()
        )
    })?;
    Ok(ZfsTestPool {
        dataset,
        mount,
        socket,
    })
}

/// Skip (tracked) when the pool is unavailable, logging why.
fn require_pool(test: &str, log: &mut Log) -> Option<ZfsTestPool> {
    match zfs_test_pool() {
        Ok(pool) => {
            log.note(format!(
                "dataset={} mount={} socket={}",
                pool.dataset,
                pool.mount.display(),
                pool.socket.display()
            ));
            Some(pool)
        }
        Err(reason) => {
            log.note(format!("SKIPPED: {reason}"));
            ci_skip_tracker::record_skipped_test(test, &reason);
            None
        }
    }
}

fn unique(tag: &str) -> String {
    format!(
        "{tag}-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos()
    )
}

/// One retained snapshot this test's deployment owns.
#[derive(Debug, Clone)]
struct OwnedSnapshot {
    name: String,
    branch: String,
    lease_id: String,
    lifecycle: String,
}

/// Every snapshot below `dataset` whose `ah:owner` is `deployment`.
fn snapshots_of(dataset: &str, deployment: &str) -> Vec<OwnedSnapshot> {
    let out = Command::new("zfs")
        .args([
            "list",
            "-H",
            "-p",
            "-r",
            "-t",
            "snapshot",
            "-o",
            "name,ah:owner,ah:branch,ah:lease-id,ah:lifecycle",
            dataset,
        ])
        .output()
        .expect("zfs list");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            (fields.len() == 5 && fields[1] == deployment).then(|| OwnedSnapshot {
                name: fields[0].to_string(),
                branch: fields[2].to_string(),
                lease_id: fields[3].to_string(),
                lifecycle: fields[4].to_string(),
            })
        })
        .collect()
}

/// A test's scratch state, and the cleanup of its snapshots and directories.
struct Scenario {
    pool: ZfsTestPool,
    deployment: String,
    scratch: tempfile::TempDir,
    workdir: PathBuf,
}

impl Scenario {
    fn new(pool: ZfsTestPool, tag: &str) -> Self {
        let id = unique(tag);
        let workdir = pool.mount.join(format!("fs_snapshot_leak_{id}"));
        std::fs::create_dir_all(workdir.join("repo")).expect("work dir on the test dataset");
        let scratch = tempfile::tempdir().expect("scratch");
        for dir in [
            "home",
            "ah-home",
            "xdg-config",
            "xdg-data",
            "xdg-state",
            "xdg-cache",
        ] {
            std::fs::create_dir_all(scratch.path().join(dir)).expect("scratch dir");
        }
        std::fs::write(scratch.path().join("ah-home/config.toml"), "").expect("AH config");
        Self {
            pool,
            deployment: format!("ah-snapshot-leak-test-{id}"),
            scratch,
            workdir,
        }
    }

    /// A repository that is a subdirectory of the test dataset — the shape of
    /// a repository in the user's home.
    fn repo(&self) -> PathBuf {
        self.workdir.join("repo")
    }

    fn snapshots(&self) -> Vec<OwnedSnapshot> {
        snapshots_of(&self.pool.dataset, &self.deployment)
    }

    /// An `ah` command with the isolated environment.
    fn ah(&self) -> Command {
        let mut command = Command::new(AH);
        for name in AMBIENT {
            command.env_remove(name);
        }
        let scratch = self.scratch.path();
        command
            .env("HOME", scratch.join("home"))
            .env("AH_HOME", scratch.join("ah-home"))
            .env("AH_CACHE_HOME", scratch.join("ah-home/cache"))
            .env("XDG_CONFIG_HOME", scratch.join("xdg-config"))
            .env("XDG_DATA_HOME", scratch.join("xdg-data"))
            .env("XDG_STATE_HOME", scratch.join("xdg-state"))
            .env("XDG_CACHE_HOME", scratch.join("xdg-cache"))
            .env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", &self.pool.socket)
            .env("AH_DEPLOYMENT_ID", &self.deployment)
            .env(
                ah_fs_snapshots::leak_gc::OWNER_REGISTRY_DIR_ENV,
                scratch.join("owners"),
            )
            .env("AH_LEAK_GC_ENABLED", "0")
            .env("AH_LOG_LEVEL", "error");
        command
    }

    /// `ah agent fs snapshot` with `args`, in `cwd`.
    fn snapshot_command(&self, cwd: &Path, args: &[&str]) -> Command {
        let mut command = self.ah();
        command.args(["agent", "fs", "snapshot"]).args(args).current_dir(cwd);
        command
    }
}

impl Drop for Scenario {
    fn drop(&mut self) {
        // Destroy every snapshot this deployment owns, through the daemon's
        // exact operation (it created them as root).
        let client = DaemonClient::with_socket_path(&self.pool.socket);
        for snapshot in self.snapshots() {
            let _ = client.delete_zfs_exact(
                &snapshot.name,
                ZfsExactResourcePolicy {
                    owner: self.deployment.clone().into_bytes(),
                    branch: snapshot.branch.into_bytes(),
                    lease_id: snapshot.lease_id.into_bytes(),
                    lifecycle: snapshot.lifecycle.into_bytes(),
                },
            );
        }
        let _ = std::fs::remove_dir_all(&self.workdir);
    }
}

/// A stand-in for the `claude` CLI that behaves like Claude Code toward its
/// hooks: it runs every `PostToolUse` hook command of its settings (the
/// `--settings` document of a host-home launch, else `~/.claude/settings.json`)
/// once per simulated tool call, feeding the hook payload on stdin, in its
/// working directory. Like a hook an older build left in a settings file, it
/// also runs a bare `ah agent fs snapshot` (`STALE_HOOK_AH`). It reports the
/// hooks it saw and the launch's continuous-snapshot decision to `OBSERVED`.
fn fake_claude(dir: &Path) -> Option<PathBuf> {
    let python = which::which("python3").ok()?;
    let script = dir.join("fake-claude");
    std::fs::write(
        &script,
        format!(
            r#"#!{python}
import json, os, subprocess, sys
argv = sys.argv[1:]
if argv[:1] == ["--version"]:
    print("1.2.3 (Claude Code)")
    sys.exit(0)
settings = {{}}
if "--settings" in argv:
    settings = json.loads(argv[argv.index("--settings") + 1])
else:
    path = os.path.join(os.environ.get("HOME", ""), ".claude", "settings.json")
    if os.path.exists(path):
        with open(path) as handle:
            settings = json.load(handle)
hooks = settings.get("hooks", {{}})
post_tool_use = [hook["command"] for matcher in hooks.get("PostToolUse", [])
                 for hook in matcher.get("hooks", [])]
results = []
for call in range(3):
    payload = json.dumps({{"hook_event_name": "PostToolUse", "tool_name": "Bash",
                          "tool_input": {{"command": "echo edit-%d" % call}}}})
    for command in post_tool_use:
        done = subprocess.run(["/bin/sh", "-c", command], input=payload, text=True,
                              capture_output=True)
        results.append({{"command": command, "status": done.returncode}})
stale = os.environ.get("STALE_HOOK_AH")
if stale:
    done = subprocess.run([stale, "agent", "fs", "snapshot"], input="{{}}", text=True,
                          capture_output=True)
    results.append({{"command": "stale hook", "status": done.returncode,
                    "stderr": done.stderr}})
with open(os.environ["OBSERVED"], "w") as handle:
    json.dump({{"post_tool_use": post_tool_use,
               "stop": [hook["command"] for matcher in hooks.get("Stop", [])
                        for hook in matcher.get("hooks", [])],
               "continuous": os.environ.get("AH_CONTINUOUS_SNAPSHOTS"),
               "cwd": os.getcwd(), "results": results}}, handle)
"#,
            python = python.display()
        ),
    )
    .ok()?;
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).ok()?;
    Some(script)
}

/// Run `ah claude` in place, unsandboxed, on the host HOME, with the
/// stand-in agent, in a repository below the test dataset, plus
/// `fs_snapshots_args`. Returns what the agent observed.
fn launch_claude(
    scenario: &Scenario,
    fs_snapshots_args: &[&str],
    log: &mut Log,
) -> serde_json::Value {
    let Some(agent) = fake_claude(scenario.scratch.path()) else {
        log.fail("python3 is needed for the stand-in claude");
    };
    let repo = scenario.repo();
    for args in [
        vec!["init", "-q"],
        vec![
            "-c",
            "user.name=T",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ],
    ] {
        let status = Command::new("git").args(&args).current_dir(&repo).status().expect("git");
        assert!(status.success(), "git {args:?}");
    }
    let observed = scenario.scratch.path().join("observed.json");
    let mut command = scenario.ah();
    command
        .args([
            "claude",
            "--no-record",
            "--non-interactive",
            "--no-sandbox",
            "--working-copy",
            "in-place",
        ])
        .args(fs_snapshots_args)
        .args(["--home-isolation", "host", "--cwd"])
        .arg(&repo)
        .arg("edit some files")
        .current_dir(&repo)
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("AH_CLAUDE_BINARY", &agent)
        .env("OBSERVED", &observed)
        .env("STALE_HOOK_AH", AH);
    let out = command.output().expect("run ah claude");
    log.output(&format!("ah claude {fs_snapshots_args:?}"), &out);
    let text = std::fs::read_to_string(&observed).unwrap_or_default();
    log.note(format!("observed: {text}"));
    if !out.status.success() || text.is_empty() {
        log.fail("the launch failed or the stand-in agent never ran");
    }
    serde_json::from_str(&text).unwrap_or_else(|error| log.fail(format!("observed JSON: {error}")))
}

/// Assert the launch left no snapshot and installed no per-tool-call
/// snapshot hook, while keeping the recorder's turn-boundary hooks.
fn assert_no_continuous_snapshots(
    scenario: &Scenario,
    observed: &serde_json::Value,
    log: &mut Log,
) {
    let snapshots = scenario.snapshots();
    log.note(format!("snapshots of this deployment: {snapshots:?}"));
    if !snapshots.is_empty() {
        log.fail(format!(
            "the launch snapshotted {} {} time(s) (the leak): {:?}",
            scenario.pool.dataset,
            snapshots.len(),
            snapshots.iter().map(|s| &s.name).collect::<Vec<_>>()
        ));
    }
    let hooks = observed["post_tool_use"].as_array().cloned().unwrap_or_default();
    if !hooks.is_empty() {
        log.fail(format!(
            "a PostToolUse snapshot hook was installed: {hooks:?}"
        ));
    }
    if observed["continuous"] != "off" {
        log.fail(format!(
            "the agent was not told continuous snapshots are off: {}",
            observed["continuous"]
        ));
    }
    if observed["stop"].as_array().is_none_or(|stop| stop.is_empty()) {
        log.fail("the turn-boundary (activity) hooks must stay installed");
    }
}

/// S1: the `ai --ah-lite` launch never snapshots anything, from any hook.
#[test]
fn ah_lite_launch_takes_no_snapshot_from_any_hook() {
    const TEST: &str = "ah_lite_launch_takes_no_snapshot_from_any_hook";
    let mut log = Log::new(TEST);
    let Some(pool) = require_pool(TEST, &mut log) else {
        return;
    };
    let scenario = Scenario::new(pool, "s1");
    let observed = launch_claude(&scenario, &["--fs-snapshots", "disable"], &mut log);
    assert_no_continuous_snapshots(&scenario, &observed, &mut log);
}

/// S2: continuous snapshots are off by default — no flag, no configuration.
#[test]
fn a_launch_without_fs_snapshots_takes_no_continuous_snapshots() {
    const TEST: &str = "a_launch_without_fs_snapshots_takes_no_continuous_snapshots";
    let mut log = Log::new(TEST);
    let Some(pool) = require_pool(TEST, &mut log) else {
        return;
    };
    let scenario = Scenario::new(pool, "s2");
    let observed = launch_claude(&scenario, &[], &mut log);
    assert_no_continuous_snapshots(&scenario, &observed, &mut log);
}

/// S4 (bound): an opted-in retained snapshot is taken of a dataset whose
/// mount point is the working directory, and refused — naming the dataset —
/// for a working directory that is only a subdirectory of it.
#[test]
fn a_retained_snapshot_of_a_subdirectory_of_a_dataset_is_refused() {
    const TEST: &str = "a_retained_snapshot_of_a_subdirectory_of_a_dataset_is_refused";
    let mut log = Log::new(TEST);
    let Some(pool) = require_pool(TEST, &mut log) else {
        return;
    };
    let scenario = Scenario::new(pool, "bound");

    let out = scenario
        .snapshot_command(&scenario.repo(), &["--fs-snapshots", "zfs"])
        .output()
        .expect("snapshot in a subdirectory");
    log.output("snapshot of a subdirectory", &out);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let taken = scenario.snapshots();
    if !taken.is_empty() {
        log.fail(format!(
            "a subdirectory of {} was snapshotted as the whole dataset: {taken:?}",
            scenario.pool.dataset
        ));
    }
    if out.status.success()
        || !stderr.contains(&format!(
            "refusing to take a retained ZFS snapshot of dataset '{}'",
            scenario.pool.dataset
        ))
    {
        log.fail("the refusal must fail the command and name the dataset");
    }

    // Control: the dataset's own mount point is the session's to snapshot.
    let out = scenario
        .snapshot_command(&scenario.pool.mount, &["--fs-snapshots", "zfs"])
        .output()
        .expect("snapshot at the dataset root");
    log.output("snapshot at the dataset root", &out);
    if !out.status.success() || scenario.snapshots().len() != 1 {
        log.fail("the control snapshot of the dataset's own mount point was not taken");
    }
}

/// S4 (collection): retained snapshots past the bounds, whose owners — the
/// short-lived hook processes that took them — are dead, are collected by the
/// next process that takes a retained snapshot. No `ah` daemon runs.
#[test]
fn retained_snapshots_past_the_bounds_are_collected_without_an_ah_daemon() {
    const TEST: &str = "retained_snapshots_past_the_bounds_are_collected_without_an_ah_daemon";
    let mut log = Log::new(TEST);
    let Some(pool) = require_pool(TEST, &mut log) else {
        return;
    };
    let scenario = Scenario::new(pool, "gc");
    let root = scenario.pool.mount.clone();

    // Four snapshots by four processes that exit: four dead owners, with
    // already-expired leases. The GC is off while they are taken.
    for n in 0..4 {
        let out = scenario
            .snapshot_command(
                &root,
                &["--fs-snapshots", "zfs", "--label", &format!("old-{n}")],
            )
            .env("AH_ZFS_LEASE_TTL_SECS", "1")
            .output()
            .expect("seed snapshot");
        log.output(&format!("seed snapshot {n}"), &out);
        if !out.status.success() {
            log.fail("could not seed a retained snapshot");
        }
    }
    let seeded = scenario.snapshots();
    if seeded.len() != 4 {
        log.fail(format!("expected 4 seeded snapshots, found {seeded:?}"));
    }

    // ZFS creation times have one-second resolution: make the caller's own
    // snapshot strictly the newest.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    // One more allocation with the GC enabled and a count bound of one:
    // everything beyond the newest (this caller's own, whose owner is alive)
    // is past the bound.
    let out = scenario
        .snapshot_command(&root, &["--fs-snapshots", "zfs", "--label", "trigger"])
        .env("AH_LEAK_GC_ENABLED", "1")
        .env("AH_LEAK_GC_RETAINED_MAX_PER_DATASET", "1")
        .env("AH_LEAK_GC_RETAINED_MIN_AGE_SECS", "0")
        .env("AH_LOG_LEVEL", "warn")
        .output()
        .expect("triggering snapshot");
    log.output("triggering snapshot", &out);
    if !out.status.success() {
        log.fail("the triggering snapshot failed");
    }
    let remaining = scenario.snapshots();
    log.note(format!("remaining: {remaining:?}"));
    if remaining.len() != 1 {
        log.fail(format!(
            "the opportunistic leak GC pass must leave only the newest retained snapshot; {} \
             remain (unfixed code only ever grows the count)",
            remaining.len()
        ));
    }
    if seeded.iter().any(|old| remaining.iter().any(|r| r.name == old.name)) {
        log.fail("an old snapshot survived instead of the caller's own");
    }
}

/// The unprivileged operator of the fleet host, first on `PATH`: `sudo` always
/// fails, and `zfs destroy`/`unmount` are denied as for a dataset with no ZFS
/// delegation (the host's home dataset; the test dataset itself is delegated,
/// so the denial is simulated). Every other `zfs` subcommand is the real one.
fn unprivileged_operator(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let bin = dir.join("unprivileged-bin");
    std::fs::create_dir_all(&bin).expect("shim dir");
    let real_zfs = which::which("zfs").expect("zfs");
    for (name, body) in [
        (
            "sudo",
            "#!/bin/sh\necho 'sudo: a password is required' >&2\nexit 1\n".to_string(),
        ),
        (
            "zfs",
            format!(
                "#!/bin/sh\ncase \"$1\" in destroy|unmount) echo \"cannot destroy: permission \
                 denied\" >&2; exit 1;; esac\nexec {} \"$@\"\n",
                real_zfs.display()
            ),
        ),
    ] {
        let path = bin.join(name);
        std::fs::write(&path, body).expect("shim");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    bin
}

fn path_with(first: &Path) -> std::ffi::OsString {
    let mut paths = vec![first.to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::join_paths(paths).expect("PATH")
}

/// E: as an unprivileged user without sudo, `ah gc zfs-snapshots --apply`
/// destroys the retained snapshots the (root) snapshots daemon created,
/// through that daemon, and exits 0; a run in which destroys fail exits
/// non-zero and says so.
#[test]
fn gc_zfs_snapshots_destroys_daemon_created_snapshots_without_root() {
    const TEST: &str = "gc_zfs_snapshots_destroys_daemon_created_snapshots_without_root";
    let mut log = Log::new(TEST);
    let Some(pool) = require_pool(TEST, &mut log) else {
        return;
    };
    // SAFETY: a read-only libc query.
    if unsafe { libc::geteuid() } == 0 {
        log.note("SKIPPED: runs as root; the scenario is the unprivileged operator");
        ci_skip_tracker::record_skipped_test(TEST, "runs as root");
        return;
    }
    let scenario = Scenario::new(pool, "gc-cli");
    let root = scenario.pool.mount.clone();
    let no_sudo = unprivileged_operator(scenario.scratch.path());

    let seed = |n: usize, log: &mut Log| {
        let out = scenario
            .snapshot_command(
                &root,
                &["--fs-snapshots", "zfs", "--label", &format!("gc-{n}")],
            )
            .env("AH_ZFS_LEASE_TTL_SECS", "1")
            .output()
            .expect("seed snapshot");
        log.output(&format!("seed {n}"), &out);
        if !out.status.success() {
            log.fail("could not seed a retained snapshot");
        }
    };
    let gc = |socket: Option<&Path>, log: &mut Log, what: &str| {
        // Let the one-second leases expire first.
        std::thread::sleep(std::time::Duration::from_secs(2));
        let mut command = scenario.ah();
        command
            .args([
                "gc",
                "zfs-snapshots",
                "--include-session-snapshots",
                "--min-age-hours",
                "0",
                "--apply",
                "--dataset-prefix",
            ])
            .arg(&scenario.pool.dataset)
            .env("PATH", path_with(&no_sudo));
        if let Some(socket) = socket {
            command.env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", socket);
        }
        let out = command.output().expect("ah gc zfs-snapshots");
        log.output(what, &out);
        out
    };

    // Injected failure first: no daemon answers (a socket path with nothing
    // behind it), so destruction falls back to `zfs destroy` / `sudo -n zfs`,
    // which an unprivileged user cannot do to root-created snapshots.
    seed(0, &mut log);
    let dead_socket = scenario.scratch.path().join("no-daemon.sock");
    let out = gc(
        Some(&dead_socket),
        &mut log,
        "gc without a reachable daemon",
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    if out.status.success() {
        log.fail("a gc run whose destroys failed exited 0");
    }
    if !stdout.contains("FAILED:") || !stdout.contains("0 destroyed, 1 failed") {
        log.fail("the failed run's output must say plainly that it failed, with counts");
    }

    // Through the daemon: everything selected is destroyed.
    seed(1, &mut log);
    let before = scenario.snapshots();
    if before.len() != 2 {
        log.fail(format!("expected 2 seeded snapshots, found {before:?}"));
    }
    let out = gc(None, &mut log, "gc through the snapshots daemon");
    if !out.status.success() {
        log.fail("gc through the snapshots daemon failed");
    }
    let after = scenario.snapshots();
    if !after.is_empty() {
        log.fail(format!(
            "gc --apply left daemon-created snapshots: {after:?}"
        ));
    }
}
