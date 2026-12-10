// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(any(target_os = "linux", target_os = "macos"))]

//! A direct launch whose workspace is a ZFS or Btrfs clone bound over the
//! source path (`ah claude --working-copy cow-overlay --fs-snapshots zfs`,
//! `… btrfs`):
//!
//! - records its workspace on its session row before the agent starts — the
//!   resolved provider and working-copy mode, the source path as the
//!   workspace path, and the clone's own path and dataset as its bound clone
//!   (`specs/CLI/README.md` § "Session Workspace Recording");
//! - and `ah session run <id> -- <command>` runs the command in a
//!   path-preserving view of that workspace: at the source path, seeing the
//!   agent's files, which the source checkout itself does not hold
//!   (`specs/CLI/session.md` § "ah session run"; `specs/TUI-PRD.md` § Task
//!   Window and Workspace Tools, "Where the tool runs").
//!
//! A direct AgentHarborFS kernel-transport launch (`--fs-snapshots
//! agentharborfs`, FUSE on Linux) is bound the same way: its branch
//! directory on the transport's mount is bound over the source path, the
//! record names the source path as the workspace path and the branch
//! directory as the bound clone (provider `agentharborfs`, transport `fuse`
//! in its provider metadata, no dataset), and `ah session run` enters the
//! same path-preserving view.
//!
//! A direct AgentHarborFS interpose launch (`--fs-snapshots
//! agentharborfs-interpose`) runs its agent in a host-visible branch
//! directory (the interpose daemon's branch view). It records that directory
//! as the session's workspace path, with the provider `agentharborfs` and
//! the transport `interpose` in its provider metadata, and `ah session run`
//! runs the command directly in it, in the caller's own namespaces.
//!
//! On macOS a direct AgentHarborFS FSKit launch (`--fs-snapshots
//! agentharborfs-fskit`, and the bare `agentharborfs`, which takes FSKit
//! there) is not bound either: off Linux there is no mount namespace to bind
//! in, so its agent runs in its branch directory on the FSKit mount. It is
//! recorded as the interpose launch is, with the transport `fskit`, and
//! `ah session run` runs the command in that directory. The interpose case
//! runs on macOS too.
//!
//! Every launch records its opt-in to continuous snapshots
//! (`continuousSnapshots`): `on` for a launch whose `--fs-snapshots` names a
//! provider, `off` for one that leaves it `auto`, even when `auto` resolves to
//! a provider (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Continuous
//! snapshots are opt-in").
//!
//! Milestone M2 of `milestones/2026-11-17-TUI-Workspace-Tools.milestones.org`
//! (operator's decisions of 2026-11-29; for an AgentHarborFS kernel-transport
//! launch the operator's decision of 2026-11-30, option A; for an interpose
//! launch the manager's decision of 2026-11-29, option C, which option A
//! keeps for it).
//!
//! ## What runs
//!
//! The real `ah` binary, in an isolated `AH_HOME` with its own local daemon
//! (started by the launch itself, as in production), allocating a real ZFS
//! clone of the delegated test dataset through this checkout's snapshot
//! daemon, and binding it over the repository in the agent's mount
//! namespace. The agent keeps running until the test releases it, so the
//! session — and its clone — is live while `ah session run` is exercised.
//!
//! Isolation (`common/host_zfs_isolation.rs`): only the repository is on the
//! test dataset; `AH_HOME`, `HOME`, the stand-in agent and the files the test
//! and the agent exchange are under Cargo's per-target temporary directory,
//! outside the dataset the view replaces (on macOS under the system temporary
//! directory, which keeps the private daemon's socket paths within the
//! platform's limit). `ah` reaches only the snapshot
//! daemon the test environment names, and the test ends by checking that no
//! branch snapshot appeared outside the test dataset. The ZFS session's bound
//! clone is adopted by the fixture's [`host_zfs_isolation::ZfsTestBranches`]
//! as soon as the session row names it, and destroyed when the test ends,
//! passed or failed: the private daemon whose ledger knew it goes away with
//! the fixture, so nothing else would ever reclaim it. It needs the test
//! dataset and that daemon, and fails, never skips, without them.
//!
//! The Btrfs case puts the repository in a fresh subvolume of the loop-device
//! test filesystem (`ah_cli::test_config::get_btrfs_test_mount_point`), which
//! the same snapshot daemon serves, and fails without it. The AgentHarborFS
//! kernel-transport case asks the same daemon for its FUSE mount and has it
//! unmount the mount that appeared for the launch at the end; the interpose
//! case starts a test-owned `ah-fs-snapshots-daemon` on a private socket
//! (`common/interpose_branches.rs`), whose supervisor serves the branch and
//! reclaims its runtime directory when the test stops it. Both fail, never
//! skip, when the daemon or the shim is missing. The FSKit case (macOS)
//! mounts its own AgentHarborFS FSKit volume under its temporary root
//! (`ah system mount-fskit-image`, as `just create-test-filesystems` does for
//! the shared one), pins the launch to it, and unmounts it at the end; it
//! fails, never skips, when FSKit cannot mount it. The ZFS, Btrfs and FUSE
//! cases are Linux-only: those providers, and the path-preserving view, exist
//! only there.
//!
//! ## The stand-in (why it is needed)
//!
//! The `claude` the launch runs is a shell script named by `AH_CLAUDE_BINARY`:
//! what is under test is what Agent Harbor records about the session's
//! workspace and how `ah session run` enters it, not what an agent does. The
//! script writes one file into its workspace, reports where it runs, and
//! waits to be released. It is given a placeholder key and a dead-end base
//! URL and proxy, so nothing can reach a provider. Nothing in Agent Harbor is
//! mocked.
//!
//! The full trail goes to a unique log under
//! `target/test-logs/session-run-snapshot/`; a failure prints its path.

use ah_process_output::ReliableOutput;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
#[path = "common/host_zfs_isolation.rs"]
mod host_zfs_isolation;
#[path = "common/interpose_branches.rs"]
mod interpose_branches;

const AH: &str = env!("CARGO_BIN_EXE_ah");

/// How long any one step may take. A launch starts the fixture's daemon cold
/// and allocates a clone, which on a loaded host is most of a minute for a
/// debug build.
const STEP_BUDGET: Duration = Duration::from_secs(240);

/// The prompt the launch passes to the stand-in after `-p`.
const PROMPT: &str = "session run snapshot probe";

/// What the stand-in prints once released, so a launch that ran it to the
/// end is told apart from one that failed before it.
const AGENT_ANSWER: &str = "SESSION-RUN-SNAPSHOT-7c2d";

/// What the stand-in writes into its workspace: present in the clone, absent
/// from the source checkout.
const AGENT_FILE: &str = "agent-only.txt";
const AGENT_FILE_CONTENT: &str = "written-by-the-agent-41b9";

/// `ah session run <id> -- …` on a live snapshot session runs at the source
/// path (`pwd` prints the path the agent works at), sees the file the agent
/// wrote into its clone (which the source checkout does not hold), writes
/// into the agent's workspace rather than the source, and exits with the
/// command's status. (A session whose clone is gone is refused rather than
/// run in the source checkout: `session_run`'s unit test
/// `a_snapshot_sessions_missing_clone_is_reported_not_replaced_by_the_source`.
/// Waiting here for the launch's own removal of the clone would make this
/// test about the launch's teardown, which it does not change.)
///
/// @tag tui-workspace-tools
/// @tag e2e
/// @tag zfs
/// @spec specs/CLI/session.md#ah-session-run
/// @spec specs/TUI-PRD.md#task-window-and-workspace-tools
#[cfg(target_os = "linux")]
#[test]
#[serial_test::file_serial(zfs_snapshot_lifecycle)]
fn e2e_session_run_in_a_snapshot_session_runs_in_its_path_preserving_view() {
    let mut fixture = Fixture::new(
        "e2e_session_run_in_a_snapshot_session_runs_in_its_view",
        Provider::Zfs,
    );
    let session_id = fixture.launch_and_wait_for_the_agent();
    let repo = fixture.repo.clone();

    // Vacuity: the agent works at the source path, and its file is in its
    // clone only — the source checkout, which the caller sees, lacks it.
    assert_eq!(
        fixture.agent_pwd(),
        repo,
        "the agent runs at the source path (see {})",
        fixture.log_path.display()
    );
    assert!(
        !repo.join(AGENT_FILE).exists(),
        "vacuity: the source checkout does not hold the agent's file (see {})",
        fixture.log_path.display()
    );

    let elsewhere = fixture.root.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("create the caller's directory");
    let probe = format!("pwd; cat {AGENT_FILE}; echo from-session-run > from-session-run.txt");
    let ran = fixture.ah_in(&elsewhere, &["session", "run", &session_id, "--", &probe]);
    assert!(
        ran.status.success(),
        "`ah session run {session_id}` succeeds in the snapshot session (see {}):\n{}",
        fixture.log_path.display(),
        describe(&ran)
    );
    let stdout = String::from_utf8_lossy(&ran.stdout).to_string();
    let mut lines = stdout.lines();
    assert_eq!(
        lines.next().map(PathBuf::from),
        Some(repo.clone()),
        "the command runs at the source path, where the agent works (see {}):\n{}",
        fixture.log_path.display(),
        describe(&ran)
    );
    assert_eq!(
        lines.next(),
        Some(AGENT_FILE_CONTENT),
        "the command sees the file the agent wrote into its workspace (see {}):\n{}",
        fixture.log_path.display(),
        describe(&ran)
    );
    // Its write lands in the agent's workspace, not in the source checkout.
    assert!(
        !repo.join("from-session-run.txt").exists(),
        "the command's write did not reach the source checkout (see {})",
        fixture.log_path.display()
    );
    let clone = fixture.recorded_clone_path(&session_id);
    assert_eq!(
        std::fs::read_to_string(clone.join("from-session-run.txt")).ok().as_deref(),
        Some("from-session-run\n"),
        "the command's write landed in the session's clone {} (see {})",
        clone.display(),
        fixture.log_path.display()
    );

    // The command's own status is this command's exit.
    let failed = fixture.ah_in(&elsewhere, &["session", "run", &session_id, "--", "exit 7"]);
    assert_eq!(
        failed.status.code(),
        Some(7),
        "a command that exits 7 makes `ah session run` exit 7 (see {}):\n{}",
        fixture.log_path.display(),
        describe(&failed)
    );

    fixture.release_and_wait_for_the_launch();
}

/// The direct launch records its workspace on its session row in the local
/// state database before the agent starts: provider `zfs`, working copy
/// `cow-overlay`, the source path as the workspace path, and the bound clone
/// — the clone's own path, which holds the agent's file, and its dataset,
/// the filesystem that path is on — and `continuousSnapshots: on`, the
/// opt-in its `--fs-snapshots zfs` made. `ah session show` reports it as an
/// isolated run, not as `in_place`.
///
/// @tag e2e
/// @tag zfs
/// @spec specs/CLI/README.md#session-workspace-recording
/// @spec specs/CLI/session.md
#[cfg(target_os = "linux")]
#[test]
#[serial_test::file_serial(zfs_snapshot_lifecycle)]
fn e2e_a_direct_snapshot_launch_records_its_workspace() {
    let mut fixture = Fixture::new(
        "e2e_a_direct_snapshot_launch_records_its_workspace",
        Provider::Zfs,
    );
    let session_id = fixture.launch_and_wait_for_the_agent();
    let repo = fixture.repo.clone();

    let row = fixture.session_row(&session_id);
    let config: serde_json::Value = row
        .runtime_config
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_else(|| {
            panic!(
                "the session row carries its runtime configuration (see {}): {row:?}",
                fixture.log_path.display()
            )
        });
    fixture.record(&format!("runtime_config: {config:#}"));
    let workspace = &config["workspace"];
    assert_eq!(
        workspace["snapshotProvider"],
        "zfs",
        "the resolved provider is recorded (see {}): {config}",
        fixture.log_path.display()
    );
    assert_eq!(
        workspace["workingCopy"],
        "cow-overlay",
        "the resolved working-copy mode is recorded (see {}): {config}",
        fixture.log_path.display()
    );
    assert_eq!(
        workspace["continuousSnapshots"],
        "on",
        "a launch naming its provider records that it opted in (see {}): {config}",
        fixture.log_path.display()
    );
    assert_eq!(
        workspace["mountPath"].as_str().map(PathBuf::from),
        Some(repo.clone()),
        "the workspace path is the source path the agent works at (see {}): {config}",
        fixture.log_path.display()
    );
    let clone =
        workspace["boundClone"]["clonePath"]
            .as_str()
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                panic!(
                    "the bound clone's path is recorded (see {}): {config}",
                    fixture.log_path.display()
                )
            });
    assert_eq!(
        std::fs::read_to_string(clone.join(AGENT_FILE)).ok().as_deref().map(str::trim),
        Some(AGENT_FILE_CONTENT),
        "the recorded clone {} is the agent's workspace (see {})",
        clone.display(),
        fixture.log_path.display()
    );
    let dataset = workspace["boundClone"]["dataset"].as_str().unwrap_or_default().to_string();
    let test_dataset = host_zfs_isolation::zfs_test_dataset();
    assert!(
        dataset.starts_with(&format!("{test_dataset}-ah_")),
        "the recorded dataset {dataset:?} is a clone of the test dataset {test_dataset} (see {})",
        fixture.log_path.display()
    );
    assert_eq!(
        mount_source_of(&clone).as_deref(),
        Some(dataset.as_str()),
        "the recorded clone path {} is on the recorded dataset (see {})",
        clone.display(),
        fixture.log_path.display()
    );

    // What the operator reads: the resolved provider and the bound clone.
    let shown = fixture.ah_in(fixture.root.path(), &["session", "show", &session_id]);
    let text = combined(&shown);
    assert!(
        shown.status.success() && text.contains("(provider: zfs)") && text.contains("Isolated:"),
        "`ah session show` reports the isolated run (see {}):\n{}",
        fixture.log_path.display(),
        describe(&shown)
    );
    assert!(
        text.contains(&dataset) && !text.contains("provider: in_place"),
        "`ah session show` names the clone's dataset and never `in_place` (see {}):\n{}",
        fixture.log_path.display(),
        describe(&shown)
    );

    fixture.release_and_wait_for_the_launch();
}

/// A direct `cow-overlay` launch that leaves `--fs-snapshots` at `auto`
/// still records the provider `auto` resolved to (`zfs`, on the ZFS test
/// dataset), but records `continuousSnapshots: off`: `auto` selects a provider
/// for workspace preparation and does not opt in, so the REST server's
/// per-event snapshots, which read this key and never the provider, stay off
/// (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Continuous snapshots are
/// opt-in"; issues/2026-11-29-the-acp-launch-path-records-its-resolved-provider-which-opts-an-auto-launch-into-rest-per-event-snapshots.org).
///
/// @tag e2e
/// @tag zfs
/// @spec specs/CLI/README.md#session-workspace-recording
/// @spec specs/FS-Snapshots/FS-Snapshots-Overview.md#continuous-snapshots-are-opt-in
#[cfg(target_os = "linux")]
#[test]
#[serial_test::file_serial(zfs_snapshot_lifecycle)]
fn e2e_an_auto_snapshot_launch_records_continuous_snapshots_off() {
    let mut fixture = Fixture::new(
        "e2e_an_auto_snapshot_launch_records_continuous_snapshots_off",
        Provider::Zfs,
    );
    fixture.fs_snapshots = "auto";
    let session_id = fixture.launch_and_wait_for_the_agent();
    let workspace = fixture.recorded_workspace(&session_id);
    assert_eq!(
        workspace["snapshotProvider"],
        "zfs",
        "vacuity: `auto` resolved to a provider, which the record names (see {}): {workspace}",
        fixture.log_path.display()
    );
    assert_eq!(
        workspace["continuousSnapshots"],
        "off",
        "an `auto` launch records that it did not opt in (see {}): {workspace}",
        fixture.log_path.display()
    );
    let recorded: ah_rest_api_contract::WorkspaceInfo =
        serde_json::from_value(workspace.clone()).expect("the REST projection reads the record");
    assert!(
        !recorded.continuous_snapshots_on(),
        "the REST projection reads the record as off (see {}): {workspace}",
        fixture.log_path.display()
    );
    fixture.release_and_wait_for_the_launch();
}

/// A direct Btrfs `cow-overlay` launch records its workspace like a ZFS one
/// (provider `btrfs`, the source path as the workspace path, the snapshot
/// subvolume as its bound clone), and `ah session run` runs the command in
/// the path-preserving view: at the source path, seeing the agent's file,
/// writing into the clone, with the command's exit status.
///
/// @tag tui-workspace-tools
/// @tag e2e
/// @tag btrfs
/// @spec specs/CLI/session.md#ah-session-run
/// @spec specs/CLI/README.md#session-workspace-recording
#[cfg(target_os = "linux")]
#[test]
#[serial_test::file_serial(btrfs_snapshot_lifecycle)]
fn e2e_session_run_in_a_btrfs_snapshot_session_runs_in_its_path_preserving_view() {
    let mut fixture = Fixture::new(
        "e2e_session_run_in_a_btrfs_snapshot_session_runs_in_its_view",
        Provider::Btrfs,
    );
    let session_id = fixture.launch_and_wait_for_the_agent();
    let repo = fixture.repo.clone();
    assert_eq!(
        fixture.agent_pwd(),
        repo,
        "the agent runs at the source path (see {})",
        fixture.log_path.display()
    );
    assert!(
        !repo.join(AGENT_FILE).exists(),
        "vacuity: the source checkout does not hold the agent's file (see {})",
        fixture.log_path.display()
    );

    let workspace = fixture.recorded_workspace(&session_id);
    assert_eq!(
        workspace["snapshotProvider"],
        "btrfs",
        "the resolved provider is recorded (see {}): {workspace}",
        fixture.log_path.display()
    );
    assert_eq!(
        workspace["continuousSnapshots"],
        "on",
        "a launch naming its provider records that it opted in (see {}): {workspace}",
        fixture.log_path.display()
    );
    assert_eq!(
        workspace["mountPath"].as_str().map(PathBuf::from),
        Some(repo.clone()),
        "the workspace path is the source path (see {}): {workspace}",
        fixture.log_path.display()
    );
    let clone = fixture.recorded_clone_path(&session_id);
    assert_ne!(clone, repo, "the clone is not the source checkout");
    assert_eq!(
        std::fs::read_to_string(clone.join(AGENT_FILE)).ok().as_deref().map(str::trim),
        Some(AGENT_FILE_CONTENT),
        "the recorded clone {} is the agent's workspace (see {})",
        clone.display(),
        fixture.log_path.display()
    );

    let elsewhere = fixture.root.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("create the caller's directory");
    let probe = format!("pwd; cat {AGENT_FILE}; echo from-session-run > from-session-run.txt");
    let ran = fixture.ah_in(&elsewhere, &["session", "run", &session_id, "--", &probe]);
    let stdout = String::from_utf8_lossy(&ran.stdout).to_string();
    let lines: Vec<&str> = stdout.lines().collect();
    assert!(
        ran.status.success()
            && lines.first().map(PathBuf::from) == Some(repo.clone())
            && lines.get(1) == Some(&AGENT_FILE_CONTENT),
        "the command runs at the source path and sees the agent's file (see {}):\n{}",
        fixture.log_path.display(),
        describe(&ran)
    );
    assert!(
        !repo.join("from-session-run.txt").exists(),
        "the command's write did not reach the source checkout (see {})",
        fixture.log_path.display()
    );
    assert_eq!(
        std::fs::read_to_string(clone.join("from-session-run.txt")).ok().as_deref(),
        Some("from-session-run\n"),
        "the command's write landed in the session's clone (see {})",
        fixture.log_path.display()
    );
    let failed = fixture.ah_in(&elsewhere, &["session", "run", &session_id, "--", "exit 7"]);
    assert_eq!(
        failed.status.code(),
        Some(7),
        "a command that exits 7 makes `ah session run` exit 7 (see {}):\n{}",
        fixture.log_path.display(),
        describe(&failed)
    );

    fixture.release_and_wait_for_the_launch();
}

/// A direct AgentHarborFS kernel-transport launch (`--fs-snapshots
/// agentharborfs`, FUSE on Linux) binds its branch directory over the source
/// path, as a ZFS or Btrfs clone is bound (option A): the agent runs at the
/// source path; the record names the source path as the workspace path and
/// the branch directory as the bound clone (provider `agentharborfs`,
/// transport `fuse`, no dataset, its branch id, opted in); `ah session run`
/// runs the command in the same path-preserving view, at the source path,
/// seeing the agent's file and writing into the branch; and the source
/// checkout on the host, outside the view, never holds the agent's work.
///
/// @tag tui-workspace-tools
/// @tag e2e
/// @tag agentharborfs
/// @spec specs/CLI/session.md#ah-session-run
/// @spec specs/CLI/README.md#session-workspace-recording
/// @spec specs/CLI/snapshot.md
/// @spec specs/FS-Snapshots/FS-Snapshots-Overview.md
/// @spec specs/TUI-PRD.md#task-window-and-workspace-tools
#[cfg(target_os = "linux")]
#[test]
#[serial_test::file_serial(agentharborfs_fuse_session_run)]
fn e2e_session_run_in_an_agentharborfs_session_runs_in_its_path_preserving_view() {
    let mut fixture = Fixture::new(
        "e2e_session_run_in_an_agentharborfs_session_runs_in_its_view",
        Provider::AgentHarborFs,
    );
    let session_id = fixture.launch_and_wait_for_the_agent();
    let repo = fixture.repo.clone();
    let agent_pwd = fixture.agent_pwd();
    fixture.note_agentharborfs_mount(&agent_pwd);
    assert_eq!(
        agent_pwd,
        repo,
        "the agent runs at the source path, not in its branch directory (see {})",
        fixture.log_path.display()
    );

    let workspace = fixture.recorded_workspace(&session_id);
    // Whichever path the record names the branch at, its mount is noted for
    // the clean-up before anything is asserted about it.
    for recorded in [
        &workspace["mountPath"],
        &workspace["boundClone"]["clonePath"],
    ] {
        if let Some(path) = recorded.as_str() {
            fixture.note_agentharborfs_mount(Path::new(path));
        }
    }
    let branch_dir = workspace["boundClone"]["clonePath"]
        .as_str()
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            panic!(
                "the branch directory is recorded as the bound clone (see {}): {workspace}",
                fixture.log_path.display()
            )
        });
    assert!(
        branch_dir != repo
            && branch_dir.to_string_lossy().contains("/branches/")
            && std::fs::read_to_string(branch_dir.join(AGENT_FILE))
                .ok()
                .as_deref()
                .map(str::trim)
                == Some(AGENT_FILE_CONTENT),
        "the bound clone {} is the AgentHarborFS branch directory holding the agent's file \
         (see {})",
        branch_dir.display(),
        fixture.log_path.display()
    );
    assert!(
        !repo.join(AGENT_FILE).exists(),
        "isolation: the source checkout on the host, outside the view, does not hold the \
         agent's file (see {})",
        fixture.log_path.display()
    );
    assert_eq!(
        workspace["mountPath"].as_str().map(PathBuf::from),
        Some(repo.clone()),
        "the workspace path is the source path the agent works at (see {}): {workspace}",
        fixture.log_path.display()
    );
    assert_eq!(
        workspace["boundClone"]["dataset"],
        "",
        "an AgentHarborFS branch names no dataset (see {}): {workspace}",
        fixture.log_path.display()
    );
    assert_eq!(
        (&workspace["snapshotProvider"], &workspace["transport"]),
        (
            &serde_json::json!("agentharborfs"),
            &serde_json::json!("fuse")
        ),
        "the provider is `agentharborfs`, and the transport its provider metadata (see {}): \
         {workspace}",
        fixture.log_path.display()
    );
    assert_eq!(
        (&workspace["continuousSnapshots"], &workspace["workingCopy"]),
        (&serde_json::json!("on"), &serde_json::json!("cow-overlay")),
        "the launch's opt-in and the resolved working-copy mode are recorded (see {}): \
         {workspace}",
        fixture.log_path.display()
    );
    assert!(
        workspace["branchId"].as_str().is_some_and(|id| !id.trim().is_empty()),
        "the branch's id is recorded (see {}): {workspace}",
        fixture.log_path.display()
    );
    // The opted-in agent's per-tool-call snapshot hook, run from inside the
    // view, reaches the snapshot daemon and snapshots the branch.
    let read_control =
        |name: &str| std::fs::read_to_string(fixture.control.join(name)).unwrap_or_default();
    let (snapshot_rc, snapshot_out) = (read_control("snapshot.rc"), read_control("snapshot.out"));
    fixture.record(&format!("snapshot hook: rc {snapshot_rc}\n{snapshot_out}"));
    assert!(
        snapshot_rc.trim() == "0" && snapshot_out.lines().any(|line| line.starts_with("snapshot:")),
        "`ah agent fs snapshot --fs-snapshots agentharborfs` inside the view took a snapshot \
         (rc {snapshot_rc:?}; see {}):\n{snapshot_out}",
        fixture.log_path.display()
    );

    let elsewhere = fixture.root.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("create the caller's directory");
    let probe = format!("pwd; cat {AGENT_FILE}; echo from-session-run > from-session-run.txt");
    let ran = fixture.ah_in(&elsewhere, &["session", "run", &session_id, "--", &probe]);
    let stdout = String::from_utf8_lossy(&ran.stdout).to_string();
    let lines: Vec<&str> = stdout.lines().collect();
    assert!(
        ran.status.success(),
        "`ah session run {session_id}` succeeds (see {}):\n{}",
        fixture.log_path.display(),
        describe(&ran)
    );
    assert_eq!(
        lines.first().map(PathBuf::from),
        Some(repo.clone()),
        "the command runs at the source path, where the agent works (see {}):\n{}",
        fixture.log_path.display(),
        describe(&ran)
    );
    assert_eq!(
        lines.get(1).copied(),
        Some(AGENT_FILE_CONTENT),
        "the command sees the file the agent wrote, at the same path (see {}):\n{}",
        fixture.log_path.display(),
        describe(&ran)
    );
    assert!(
        !repo.join("from-session-run.txt").exists(),
        "the command's write did not reach the source checkout (see {})",
        fixture.log_path.display()
    );
    assert_eq!(
        std::fs::read_to_string(branch_dir.join("from-session-run.txt")).ok().as_deref(),
        Some("from-session-run\n"),
        "the command's write landed in the session's branch (see {})",
        fixture.log_path.display()
    );
    let failed = fixture.ah_in(&elsewhere, &["session", "run", &session_id, "--", "exit 7"]);
    assert_eq!(
        failed.status.code(),
        Some(7),
        "a command that exits 7 makes `ah session run` exit 7 (see {}):\n{}",
        fixture.log_path.display(),
        describe(&failed)
    );

    let shown = fixture.ah_in(fixture.root.path(), &["session", "show", &session_id]);
    let text = combined(&shown);
    // The branch is named by its id on the `Isolated:` line below; the
    // branch directory is no longer printed (`specs/CLI/session.md`,
    // operator 2026-12-04).
    assert!(
        shown.status.success()
            && text.contains(&format!("{} (provider: agentharborfs)", repo.display())),
        "`ah session show` names the source path and the provider (see {}):\n{}",
        fixture.log_path.display(),
        describe(&shown)
    );
    // The `Isolated:` line names the AgentHarborFS branch and its transport,
    // and nothing more (`specs/CLI/session.md`, operator 2026-12-04); never a
    // clone with an empty dataset.
    let branch_id = workspace["branchId"].as_str().unwrap_or_default();
    let expected = format!("Isolated:  agentharborfs branch {branch_id} (fuse)");
    assert!(
        text.lines().any(|line| line == expected) && !text.contains(" clone  at "),
        "`ah session show` prints `{expected}` (see {}):\n{}",
        fixture.log_path.display(),
        describe(&shown)
    );

    fixture.release_and_wait_for_the_launch();
    // The launch prepared the branch, so it removes it when the run ends, as
    // it removes a clone.
    assert!(
        !branch_dir.exists(),
        "the launch removed its branch {} when the run ended (see {})",
        branch_dir.display(),
        fixture.log_path.display()
    );
}

/// A direct AgentHarborFS interpose launch (`--fs-snapshots
/// agentharborfs-interpose`) runs its agent in the interpose daemon's
/// host-visible branch view. It records that directory the same way
/// (provider `agentharborfs`, transport `interpose`), and `ah session run`
/// runs the command there.
///
/// @tag tui-workspace-tools
/// @tag e2e
/// @tag agentharborfs
/// @spec specs/CLI/session.md#ah-session-run
/// @spec specs/CLI/README.md#session-workspace-recording
#[test]
#[serial_test::file_serial(agentharborfs_interpose_session_run)]
fn e2e_session_run_in_an_agentharborfs_interpose_session_runs_in_its_branch_directory() {
    agentharborfs_session_runs_in_its_branch_directory(
        "e2e_session_run_in_an_agentharborfs_interpose_session_runs_in_its_branch_dir",
        Provider::AgentHarborFsInterpose,
        "agentharborfs-interpose",
        "interpose",
    );
}

/// A direct AgentHarborFS FSKit launch on macOS (`--fs-snapshots
/// agentharborfs-fskit`, on a test-owned FSKit mount) runs its agent in its
/// branch directory on the FSKit mount, which nothing binds over the source
/// path off Linux (option C). Its session row records the provider
/// `agentharborfs`, the transport `fskit`, the branch directory as the
/// workspace path, the opt-in and the branch's id; `ah session run` runs the
/// command in that directory with the caller's own rights and forwards the
/// exit status; `ah session show` names the branch and its transport.
///
/// It fails, never skips, without FSKit: the test mounts its own FSKit
/// volume through `ah system mount-fskit-image`, which needs the
/// AgentHarborFS FSKit extension enabled.
///
/// @tag tui-workspace-tools
/// @tag e2e
/// @tag agentharborfs
/// @tag fskit
/// @spec specs/CLI/session.md#ah-session-run
/// @spec specs/CLI/README.md#session-workspace-recording
#[cfg(target_os = "macos")]
#[test]
#[serial_test::file_serial(agentharborfs_fskit_session_run)]
fn e2e_session_run_in_an_agentharborfs_fskit_session_runs_in_its_branch_directory() {
    agentharborfs_session_runs_in_its_branch_directory(
        "e2e_session_run_in_an_agentharborfs_fskit_session_runs_in_its_branch_dir",
        Provider::AgentHarborFsFskit,
        "agentharborfs-fskit",
        "fskit",
    );
}

/// The same FSKit launch through the bare `--fs-snapshots agentharborfs`,
/// which on macOS takes FSKit when it is usable: the branch is made through
/// FSKit and the record says `fskit`, read from the branch's cleanup token
/// rather than from a selector that names the transport.
///
/// @tag tui-workspace-tools
/// @tag e2e
/// @tag agentharborfs
/// @tag fskit
/// @spec specs/CLI/README.md#session-workspace-recording
#[cfg(target_os = "macos")]
#[test]
#[serial_test::file_serial(agentharborfs_fskit_session_run)]
fn e2e_a_bare_agentharborfs_launch_on_macos_records_its_fskit_transport() {
    agentharborfs_session_runs_in_its_branch_directory(
        "e2e_a_bare_agentharborfs_launch_on_macos_records_its_fskit_transport",
        Provider::AgentHarborFsFskit,
        "agentharborfs",
        "fskit",
    );
}

/// The unbound AgentHarborFS case (interpose; FSKit on macOS), launched with
/// `--fs-snapshots <selector>`: the record holds the agent's working
/// directory, and `ah session run` prints it, sees the agent's file, runs
/// with the caller's own identity (on Linux in the caller's own user and
/// mount namespaces), and forwards the exit status.
fn agentharborfs_session_runs_in_its_branch_directory(
    name: &str,
    provider: Provider,
    selector: &'static str,
    recorded_transport: &str,
) {
    let mut fixture = Fixture::new(name, provider);
    fixture.fs_snapshots = selector;
    let session_id = fixture.launch_and_wait_for_the_agent();
    let repo = fixture.repo.clone();
    let branch_dir = fixture.agent_pwd();
    fixture.note_agentharborfs_mount(&branch_dir);
    #[cfg(target_os = "macos")]
    if let Some(mount) = fixture.fskit_mount.clone() {
        // Vacuity: the agent works on the test's own FSKit volume, which the
        // mount table lists as AgentHarborFS, in a branch of it.
        assert!(
            branch_dir.starts_with(mount.join("branches")) && fskit_volume_is_mounted(&mount),
            "the agent runs in a branch of the test's FSKit mount {}, not {} (see {})",
            mount.display(),
            branch_dir.display(),
            fixture.log_path.display()
        );
    }
    assert!(
        branch_dir != repo && branch_dir.join(AGENT_FILE).is_file(),
        "the agent runs in a host-visible branch directory {} holding its file, not in the \
         source checkout {} (see {})",
        branch_dir.display(),
        repo.display(),
        fixture.log_path.display()
    );
    assert!(
        !repo.join(AGENT_FILE).exists(),
        "vacuity: the source checkout does not hold the agent's file (see {})",
        fixture.log_path.display()
    );

    let workspace = fixture.recorded_workspace(&session_id);
    let recorded_dir = workspace["mountPath"].as_str().map(PathBuf::from);
    assert_eq!(
        recorded_dir.as_ref(),
        Some(&branch_dir),
        "the workspace path is the directory the agent works in (see {}): {workspace}",
        fixture.log_path.display()
    );
    assert_eq!(
        workspace["snapshotProvider"],
        "agentharborfs",
        "the provider is recorded as `agentharborfs`, whichever transport (see {}): {workspace}",
        fixture.log_path.display()
    );
    assert_eq!(
        workspace["transport"],
        recorded_transport,
        "the transport the branch was made through is its provider metadata (see {}): \
         {workspace}",
        fixture.log_path.display()
    );
    assert_eq!(
        workspace["continuousSnapshots"],
        "on",
        "a launch naming its provider records that it opted in (see {}): {workspace}",
        fixture.log_path.display()
    );
    assert_eq!(
        workspace["workingCopy"],
        "cow-overlay",
        "the resolved working-copy mode is recorded (see {}): {workspace}",
        fixture.log_path.display()
    );
    assert!(
        workspace.get("boundClone").is_none()
            && workspace["branchId"].as_str().is_some_and(|id| !id.trim().is_empty()),
        "no bound clone, and the branch's id (see {}): {workspace}",
        fixture.log_path.display()
    );

    let elsewhere = fixture.root.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("create the caller's directory");
    // Who the command runs as: on Linux its user and mount namespaces; macOS
    // has none, so its user id.
    #[cfg(target_os = "linux")]
    let identity_probe = "readlink /proc/self/ns/user; readlink /proc/self/ns/mnt";
    #[cfg(target_os = "macos")]
    let identity_probe = "id -u";
    let probe = format!("pwd; cat {AGENT_FILE}; {identity_probe}");
    let ran = fixture.ah_in(&elsewhere, &["session", "run", &session_id, "--", &probe]);
    let stdout = String::from_utf8_lossy(&ran.stdout).to_string();
    let lines: Vec<&str> = stdout.lines().collect();
    assert!(
        ran.status.success(),
        "`ah session run {session_id}` succeeds (see {}):\n{}",
        fixture.log_path.display(),
        describe(&ran)
    );
    assert_eq!(
        lines.first().map(PathBuf::from),
        Some(branch_dir.clone()),
        "the command runs in the agent's branch directory (see {}):\n{}",
        fixture.log_path.display(),
        describe(&ran)
    );
    assert_eq!(
        lines.get(1).copied(),
        Some(AGENT_FILE_CONTENT),
        "the command sees the file the agent wrote (see {}):\n{}",
        fixture.log_path.display(),
        describe(&ran)
    );
    #[cfg(target_os = "linux")]
    {
        let own = |kind: &str| {
            std::fs::read_link(format!("/proc/self/ns/{kind}"))
                .map(|link| link.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        assert_eq!(
            (lines.get(2).copied(), lines.get(3).copied()),
            (Some(own("user").as_str()), Some(own("mnt").as_str())),
            "the command runs in the caller's own user and mount namespaces, so `sudo` works \
             there (see {}):\n{}",
            fixture.log_path.display(),
            describe(&ran)
        );
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: getuid() has no preconditions and cannot fail.
        let own_uid = unsafe { libc::getuid() }.to_string();
        assert_eq!(
            lines.get(2).copied(),
            Some(own_uid.as_str()),
            "the command runs as the caller's own user (see {}):\n{}",
            fixture.log_path.display(),
            describe(&ran)
        );
    }

    let failed = fixture.ah_in(&elsewhere, &["session", "run", &session_id, "--", "exit 7"]);
    assert_eq!(
        failed.status.code(),
        Some(7),
        "a command that exits 7 makes `ah session run` exit 7 (see {}):\n{}",
        fixture.log_path.display(),
        describe(&failed)
    );

    let shown = fixture.ah_in(fixture.root.path(), &["session", "show", &session_id]);
    let text = combined(&shown);
    assert!(
        shown.status.success()
            && text.contains(&format!(
                "{} (provider: agentharborfs)",
                branch_dir.display()
            )),
        "`ah session show` names the branch directory and the provider (see {}):\n{}",
        fixture.log_path.display(),
        describe(&shown)
    );
    // The `Isolated:` line names the AgentHarborFS branch and its transport
    // even though nothing is bound over the workspace path
    // (`specs/CLI/session.md`, operator 2026-12-04).
    let branch_id = workspace["branchId"].as_str().unwrap_or_default();
    let expected = format!("Isolated:  agentharborfs branch {branch_id} ({recorded_transport})");
    assert!(
        text.lines().any(|line| line == expected),
        "`ah session show` prints `{expected}` (see {}):\n{}",
        fixture.log_path.display(),
        describe(&shown)
    );

    fixture.release_and_wait_for_the_launch();
}

/// The workspace provider a fixture launches with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Provider {
    /// A ZFS clone of the delegated test dataset.
    #[cfg(target_os = "linux")]
    Zfs,
    /// A Btrfs snapshot of a subvolume on the loop-device test filesystem.
    #[cfg(target_os = "linux")]
    Btrfs,
    /// AgentHarborFS through its kernel transport (FUSE), served by this
    /// checkout's snapshot daemon.
    #[cfg(target_os = "linux")]
    AgentHarborFs,
    /// AgentHarborFS through process interposition, served by a test-owned
    /// snapshot daemon's supervisor.
    AgentHarborFsInterpose,
    /// AgentHarborFS through FSKit (macOS), on a test-owned FSKit mount the
    /// launch is pinned to (`AGENTHARBORFS_FSKIT_MOUNT_POINT`).
    #[cfg(target_os = "macos")]
    AgentHarborFsFskit,
}

impl Provider {
    /// The `--fs-snapshots` value the launch names.
    fn fs_snapshots(self) -> &'static str {
        match self {
            #[cfg(target_os = "linux")]
            Self::Zfs => "zfs",
            #[cfg(target_os = "linux")]
            Self::Btrfs => "btrfs",
            #[cfg(target_os = "linux")]
            Self::AgentHarborFs => "agentharborfs",
            Self::AgentHarborFsInterpose => "agentharborfs-interpose",
            #[cfg(target_os = "macos")]
            Self::AgentHarborFsFskit => "agentharborfs-fskit",
        }
    }

    fn is_agentharborfs(self) -> bool {
        match self {
            #[cfg(target_os = "linux")]
            Self::Zfs | Self::Btrfs => false,
            #[cfg(target_os = "linux")]
            Self::AgentHarborFs => true,
            Self::AgentHarborFsInterpose => true,
            #[cfg(target_os = "macos")]
            Self::AgentHarborFsFskit => true,
        }
    }
}

/// One test's launch: everything but the repository under one temporary root
/// outside the test dataset; the repository where the provider serves it (the
/// ZFS test dataset, a fresh subvolume of the Btrfs test filesystem, or, for
/// AgentHarborFS, under the root).
struct Fixture {
    provider: Provider,
    /// The launch's `--fs-snapshots`: the provider's own name
    /// ([`Provider::fs_snapshots`]) unless a test sets another (`auto`).
    fs_snapshots: &'static str,
    root: tempfile::TempDir,
    /// The repository's temporary directory (ZFS, AgentHarborFS), removed on
    /// drop.
    repo_dir: Option<tempfile::TempDir>,
    /// The repository's Btrfs subvolume, deleted on drop.
    btrfs_subvolume: Option<PathBuf>,
    /// The canonical repository path: the source path.
    repo: PathBuf,
    ah_home: PathBuf,
    agent_dir: PathBuf,
    /// Where the stand-in and the test exchange files, outside the dataset.
    control: PathBuf,
    /// The snapshot daemon every `ah` of the test is pointed at
    /// (`AH_FS_SNAPSHOTS_DAEMON_SOCKET`): the interpose case's own, on Linux
    /// the checkout's test daemon; `None` for an FSKit launch, which mounts
    /// and branches in-process with no snapshot daemon, so the variable is
    /// removed and no `ah` of the test reaches a host daemon.
    socket: Option<String>,
    /// The interpose case's test-owned snapshot daemon; stopped on drop,
    /// after the launch, which reclaims the branch's runtime directory.
    interpose_daemon: Option<interpose_branches::SnapshotsDaemon>,
    /// The AgentHarborFS FUSE mounts present before the launch: the mount the
    /// launch's branch is on is unmounted on drop only when it is not one of
    /// them (the daemon mounted it for this launch).
    #[cfg(target_os = "linux")]
    fuse_mounts_before: Vec<PathBuf>,
    /// The mount the launch's AgentHarborFS branch directory is on, once
    /// known.
    #[cfg(target_os = "linux")]
    agentharborfs_mount: Option<PathBuf>,
    #[cfg(target_os = "linux")]
    host_snapshots: Option<host_zfs_isolation::HostBranchSnapshots>,
    /// The FSKit case's test-owned AgentHarborFS FSKit mount point
    /// ([`Fixture::mount_fskit`]); unmounted, its device detached and its
    /// image removed on drop, after the launch and its daemon have ended.
    #[cfg(target_os = "macos")]
    fskit_mount: Option<PathBuf>,
    /// The ZFS case's guard: removes the session's bound clone (adopted once
    /// the session row names it) from the test dataset when the test ends,
    /// and fails the test if it cannot. The launch's own end may already have
    /// removed it; this is what stops a failing test, or a launch that kept
    /// it, from leaving it on the shared dataset for good.
    #[cfg(target_os = "linux")]
    zfs: Option<host_zfs_isolation::ZfsTestBranches>,
    launch: Option<Child>,
    log: std::cell::RefCell<std::fs::File>,
    log_path: PathBuf,
}

impl Fixture {
    fn new(name: &str, provider: Provider) -> Self {
        let interpose_daemon = (provider == Provider::AgentHarborFsInterpose)
            .then(|| interpose_branches::SnapshotsDaemon::start("session-run"));
        let socket = match &interpose_daemon {
            Some(daemon) => Some(daemon.socket().to_string_lossy().into_owned()),
            None => default_snapshots_socket(),
        };
        #[cfg(target_os = "linux")]
        let host_snapshots =
            (provider == Provider::Zfs).then(host_zfs_isolation::HostBranchSnapshots::capture);
        // Before the launch allocates anything, so the guard can tell what
        // this test created from what was already on the test dataset.
        #[cfg(target_os = "linux")]
        let zfs =
            (provider == Provider::Zfs).then(|| host_zfs_isolation::ZfsTestBranches::capture(name));

        let root = tempfile::Builder::new()
            .prefix("session-run-snapshot-")
            .tempdir_in(fixture_root_base())
            .expect("tempdir");
        let ah_home = root.path().join("ah-home");
        let agent_dir = root.path().join("agent");
        let control = root.path().join("control");
        for dir in [&ah_home, &agent_dir, &control, &root.path().join("home")] {
            std::fs::create_dir_all(dir).expect("create a fixture directory");
        }
        let (repo_dir, btrfs_subvolume): (Option<tempfile::TempDir>, Option<PathBuf>) =
            match provider {
                #[cfg(target_os = "linux")]
                Provider::Zfs => (
                    Some(
                        tempfile::Builder::new()
                            .prefix("session-run-snapshot-")
                            .tempdir_in(host_zfs_isolation::zfs_fixture_root())
                            .expect("a directory on the ZFS test dataset"),
                    ),
                    None,
                ),
                #[cfg(target_os = "linux")]
                Provider::Btrfs => (None, Some(btrfs_subvolume_for(name))),
                // Every AgentHarborFS transport serves a repository anywhere.
                _ => (
                    Some(
                        tempfile::Builder::new()
                            .prefix("repo-")
                            .tempdir_in(root.path())
                            .expect("a repository directory"),
                    ),
                    None,
                ),
            };
        let repo_path = match (&repo_dir, &btrfs_subvolume) {
            (Some(dir), _) => dir.path().to_path_buf(),
            (None, Some(subvolume)) => subvolume.clone(),
            (None, None) => unreachable!("every provider has a repository"),
        };
        let repo = std::fs::canonicalize(&repo_path).expect("canonical repository path");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "fixture@test.invalid"]);
        git(&repo, &["config", "user.name", "Fixture"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("README.md"), "session run snapshot fixture\n").expect("seed");
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);

        let log_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/session-run-snapshot");
        std::fs::create_dir_all(&log_dir).expect("create the test log directory");
        let log_path = log_dir.join(format!("{name}-{}.log", std::process::id()));
        let log = std::fs::File::create(&log_path).expect("create the test log");
        #[cfg(target_os = "linux")]
        if let Some(zfs) = &zfs {
            zfs.set_hint(format!("see {}", log_path.display()));
        }
        #[allow(unused_mut)] // only the FSKit case (macOS) mounts after construction
        let mut fixture = Self {
            provider,
            fs_snapshots: provider.fs_snapshots(),
            root,
            repo_dir,
            btrfs_subvolume,
            repo,
            ah_home,
            agent_dir,
            control,
            socket,
            interpose_daemon,
            #[cfg(target_os = "linux")]
            fuse_mounts_before: agentharborfs_fuse_mounts(),
            #[cfg(target_os = "linux")]
            agentharborfs_mount: None,
            #[cfg(target_os = "linux")]
            host_snapshots,
            #[cfg(target_os = "macos")]
            fskit_mount: None,
            #[cfg(target_os = "linux")]
            zfs,
            launch: None,
            log: std::cell::RefCell::new(log),
            log_path,
        };
        fixture.record(&format!(
            "provider {provider:?}: repository {}; snapshot daemon {:?}",
            fixture.repo.display(),
            fixture.socket
        ));
        #[cfg(target_os = "macos")]
        if provider == Provider::AgentHarborFsFskit {
            fixture.mount_fskit();
        }
        fixture
    }

    /// Note the mount the session's AgentHarborFS branch directory `dir` is
    /// on (its path up to `/branches/`), to unmount it on drop when the
    /// daemon mounted it for this launch.
    fn note_agentharborfs_mount(&mut self, dir: &Path) {
        // Only the Linux FUSE mount can have been made for the launch; an
        // FSKit mount is the test's own, and interpose makes no mount.
        #[cfg(target_os = "linux")]
        {
            let text = dir.to_string_lossy();
            if let Some((mount, _)) = text.split_once("/branches/") {
                self.agentharborfs_mount = Some(PathBuf::from(mount));
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = dir;
    }

    /// The `workspace` object of the session's recorded runtime
    /// configuration.
    fn recorded_workspace(&self, session_id: &str) -> serde_json::Value {
        let row = self.session_row(session_id);
        let config: serde_json::Value = row
            .runtime_config
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_else(|| {
                panic!(
                    "the session row carries its runtime configuration (see {}): {row:?}",
                    self.log_path.display()
                )
            });
        self.record(&format!("runtime_config: {config:#}"));
        config["workspace"].clone()
    }

    /// Write the stand-in `claude`: it notes the session id and the
    /// directory it runs in, writes [`AGENT_FILE`] into its workspace, says
    /// it is ready and waits (bounded) for the release, then prints
    /// [`AGENT_ANSWER`] and exits 0.
    fn stand_in(&self) -> PathBuf {
        let script = self.agent_dir.join("claude");
        let control = shell_quote(&self.control.to_string_lossy());
        // The AgentHarborFS kernel-transport case also runs the per-tool-call
        // snapshot hook's command from inside the agent's view, as an
        // opted-in agent's hook does, and notes what it printed and its
        // status.
        #[cfg(target_os = "linux")]
        let runs_the_snapshot_hook = self.provider == Provider::AgentHarborFs;
        #[cfg(not(target_os = "linux"))]
        let runs_the_snapshot_hook = false;
        let snapshot_probe = if runs_the_snapshot_hook {
            format!(
                "{} agent fs snapshot --fs-snapshots agentharborfs > \"$c/snapshot.out\" 2>&1; \
                 echo $? > \"$c/snapshot.rc\"\n",
                shell_quote(AH)
            )
        } else {
            String::new()
        };
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n\
                 for arg in \"$@\"; do\n\
                 \x20 if [ \"$arg\" = --version ]; then echo '2.1.272 (Claude Code)'; exit 0; fi\n\
                 done\n\
                 c={control}\n\
                 printf '%s' \"$AH_SESSION_ID\" > \"$c/session-id.tmp\" && mv \"$c/session-id.tmp\" \"$c/session-id\"\n\
                 pwd -P > \"$c/agent-pwd\"\n\
                 echo {AGENT_FILE_CONTENT} > {AGENT_FILE}\n\
                 {snapshot_probe}\
                 touch \"$c/agent-ready\"\n\
                 i=0\n\
                 while [ ! -e \"$c/release\" ]; do i=$((i+1)); [ \"$i\" -lt 2400 ] || exit 4; sleep 0.1; done\n\
                 echo {AGENT_ANSWER}\n\
                 exit 0\n"
            ),
        )
        .expect("write the stand-in agent");
        let mut permissions = std::fs::metadata(&script).expect("stat").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
        std::fs::set_permissions(&script, permissions).expect("chmod");
        script
    }

    /// Start a recorded foreground `ah claude` launch with a `cow-overlay`
    /// workspace of the fixture's provider in the repository, wait until its
    /// agent is running in it, adopt a ZFS clone's dataset for teardown, and
    /// return the session id the launch handed it.
    fn launch_and_wait_for_the_agent(&mut self) -> String {
        let script = self.stand_in();
        let argv = [
            "claude",
            "--no-sandbox",
            "--home-isolation",
            "host",
            "--working-copy",
            "cow-overlay",
            "--fs-snapshots",
            self.fs_snapshots,
            "--",
            "-p",
            PROMPT,
        ];
        let mut invocation = self.ah_command(&self.repo, &argv);
        invocation
            .env("AH_CLAUDE_BINARY", script)
            .env("ANTHROPIC_API_KEY", "placeholder-not-a-key")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("NO_PROXY", "127.0.0.1,localhost");
        let stdout = std::fs::File::create(self.root.path().join("launch.stdout")).expect("stdout");
        let stderr = std::fs::File::create(self.root.path().join("launch.stderr")).expect("stderr");
        {
            use std::os::unix::process::CommandExt as _;
            invocation.process_group(0);
        }
        let child = invocation
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .expect("spawn ah claude");
        self.record(&format!("$ ah {} (pid {})", argv.join(" "), child.id()));
        self.launch = Some(child);

        let ready = self.control.join("agent-ready");
        let deadline = Instant::now() + STEP_BUDGET;
        while !ready.exists() {
            if let Some(status) = self.launch.as_mut().and_then(|child| child.try_wait().ok()?) {
                self.record_launch_output();
                panic!(
                    "the launch ended ({status}) before its agent was running (see {})",
                    self.log_path.display()
                );
            }
            if Instant::now() >= deadline {
                self.record_launch_output();
                panic!(
                    "the agent was not running within {STEP_BUDGET:?} (see {})",
                    self.log_path.display()
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let session_id = std::fs::read_to_string(self.control.join("session-id"))
            .ok()
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| {
                panic!(
                    "the agent was handed its session id (see {})",
                    self.log_path.display()
                )
            });
        // The launch records the bound clone before its agent starts, so it
        // is known by now. No `ah branch` command owns this clone, so the
        // guard destroys it by its dataset name when the test ends.
        #[cfg(target_os = "linux")]
        if let Some(zfs) = &self.zfs {
            let dataset = self.recorded_clone_dataset(&session_id);
            self.record(&format!(
                "adopting the session's bound clone {dataset} for teardown"
            ));
            zfs.adopt_dataset(&dataset);
        }
        session_id
    }

    /// Where the agent said it runs.
    fn agent_pwd(&self) -> PathBuf {
        PathBuf::from(
            std::fs::read_to_string(self.control.join("agent-pwd"))
                .expect("the agent noted where it runs")
                .trim(),
        )
    }

    /// Release the agent and wait for the launch to end; it must succeed and
    /// have run the agent to its end.
    fn release_and_wait_for_the_launch(&mut self) {
        std::fs::write(self.control.join("release"), b"").expect("release the agent");
        let mut child = self.launch.take().expect("a running launch");
        let deadline = Instant::now() + STEP_BUDGET;
        let status = loop {
            match child.try_wait().expect("wait on the launch") {
                Some(status) => break status,
                None if Instant::now() >= deadline => {
                    // SAFETY: a plain signal to the group this child leads.
                    unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL) };
                    let _ = child.wait();
                    self.record_launch_output();
                    panic!(
                        "the launch did not end within {STEP_BUDGET:?} of its release (see {})",
                        self.log_path.display()
                    );
                }
                None => std::thread::sleep(Duration::from_millis(50)),
            }
        };
        let stdout = self.record_launch_output();
        assert!(
            status.success() && stdout.contains(AGENT_ANSWER),
            "the launch ran its agent to the end and succeeded ({status}; see {})",
            self.log_path.display()
        );
    }

    /// Copy the launch's output into the log; returns its stdout and stderr.
    fn record_launch_output(&self) -> String {
        let read =
            |name: &str| std::fs::read_to_string(self.root.path().join(name)).unwrap_or_default();
        let text = format!(
            "--- launch stdout ---\n{}\n--- launch stderr ---\n{}",
            read("launch.stdout"),
            read("launch.stderr")
        );
        self.record(&text);
        text
    }

    /// The session's row in the fixture daemon's database.
    fn session_row(&self, session_id: &str) -> ah_local_db::SessionRecord {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime for the database read");
        let path = self.ah_home.join("daemon.sqlite");
        let row = runtime.block_on(async {
            let database =
                ah_local_db::Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
                    .await
                    .unwrap_or_else(|error| panic!("open {}: {error}", path.display()));
            let tenant =
                match ah_local_db::SessionStore::tenant_id_for_session(database.pool(), session_id)
                    .await
                    .expect("read the session's tenant")
                {
                    Some(id) => ah_local_db::TenantContext::new(
                        ah_local_db::TenantId::new(&id).expect("a tenant id"),
                    ),
                    None => ah_local_db::TenantContext::default(),
                };
            ah_local_db::SessionStore::new(database.pool(), &tenant)
                .get(session_id)
                .await
                .expect("read the session row")
        });
        row.unwrap_or_else(|| {
            panic!(
                "the launch registered session {session_id} (see {})",
                self.log_path.display()
            )
        })
    }

    /// The clone path the session's row records as its bound clone.
    #[cfg(target_os = "linux")]
    fn recorded_clone_path(&self, session_id: &str) -> PathBuf {
        let row = self.session_row(session_id);
        row.runtime_config
            .as_deref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
            .and_then(|config| {
                config["workspace"]["boundClone"]["clonePath"].as_str().map(PathBuf::from)
            })
            .unwrap_or_else(|| {
                panic!(
                    "the session row records its bound clone (see {}): {row:?}",
                    self.log_path.display()
                )
            })
    }

    /// The dataset the session's row records as its bound clone.
    #[cfg(target_os = "linux")]
    fn recorded_clone_dataset(&self, session_id: &str) -> String {
        let row = self.session_row(session_id);
        row.runtime_config
            .as_deref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
            .and_then(|config| {
                config["workspace"]["boundClone"]["dataset"]
                    .as_str()
                    .filter(|dataset| !dataset.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| {
                panic!(
                    "the session row records its bound clone's dataset (see {}): {row:?}",
                    self.log_path.display()
                )
            })
    }

    /// `ah <argv>` in `dir`, isolated from the developer's daemon,
    /// configuration, agent session and provider credentials, and reaching
    /// only the test snapshot daemon.
    fn ah_command(&self, dir: &Path, argv: &[&str]) -> Command {
        let mut invocation = Command::new(AH);
        ah_test_private_daemon::apply_env(
            &mut invocation,
            &ah_test_private_daemon::private_daemon_env(self.root.path(), &self.ah_home),
        );
        match &self.socket {
            Some(socket) => invocation.env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", socket),
            None => invocation.env_remove("AH_FS_SNAPSHOTS_DAEMON_SOCKET"),
        };
        // A caller's FSKit mount must not reach `ah`; the FSKit case pins
        // the test's own below.
        invocation.env_remove("AGENTHARBORFS_FSKIT_MOUNT_POINT");
        #[cfg(target_os = "macos")]
        if let Some(mount) = &self.fskit_mount {
            invocation.env("AGENTHARBORFS_FSKIT_MOUNT_POINT", mount);
        }
        invocation
            .current_dir(dir)
            .env("XDG_CONFIG_HOME", self.root.path().join("home/.config"))
            .env_remove("AH_PRIORITY")
            // The launch's opt-in is its own `--fs-snapshots`; a caller's
            // configured selector must not decide it.
            .env_remove("AH_FS_SNAPSHOTS")
            .env_remove("AH_TASK_MANAGER_SOCKET")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_SUPERVISOR_SESSION_ID")
            .env_remove("AH_NOTIFY_SESSION_ID")
            .env_remove("AH_PARENT_SESSION_ID")
            .env_remove("AH_TENANT_ID")
            .env_remove("AH_BRANCH_ID")
            .env_remove("AH_BRANCH_PATH")
            .env_remove("AH_BRANCH_EXEC_PATH")
            .env_remove("AH_BRANCH_EXEC_INODE")
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .env_remove("AH_TMUX_SOCKET")
            .env_remove("AH_RECORDER_IPC_SOCKET")
            .env_remove("AH_REQUEST_CAPTURE_ACTIVE")
            .env("GIT_AUTHOR_NAME", "fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@test.invalid")
            .env("GIT_COMMITTER_NAME", "fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@test.invalid")
            .args(argv);
        for (key, _) in std::env::vars_os() {
            let key = key.to_string_lossy();
            if key.starts_with("CLAUDE") || key.starts_with("ANTHROPIC") {
                invocation.env_remove(key.as_ref());
            }
        }
        if self.provider.is_agentharborfs() {
            // The caller's own interpose binding must not reach `ah`, and
            // the shim `ah` injects is this checkout's.
            for name in interpose_branches::CLEARED_ENV {
                invocation.env_remove(name);
            }
            let (name, shim) = interpose_branches::shim_env();
            invocation.env(name, shim);
        }
        if let Some(daemon) = &self.interpose_daemon {
            let (name, hint) = daemon.runtime_hint_env();
            invocation.env(name, hint);
        }
        invocation
    }

    /// `ah <argv>` in `dir`, run to completion within the budget and logged.
    fn ah_in(&self, dir: &Path, argv: &[&str]) -> Output {
        let output = run_within_budget(self.ah_command(dir, argv));
        self.record(&format!(
            "$ (cd {}) ah {}\n{}",
            dir.display(),
            argv.join(" "),
            describe(&output)
        ));
        output
    }

    fn record(&self, text: &str) {
        use std::io::Write as _;
        let _ = writeln!(self.log.borrow_mut(), "{text}");
    }
}

impl Drop for Fixture {
    /// Release and stop the launch this test started, remove the session's
    /// clone from the test dataset, stop the daemon it started, remove the
    /// repository, and check that no branch snapshot appeared outside the
    /// test dataset; on failure, point at the log.
    fn drop(&mut self) {
        if let Some(mut child) = self.launch.take() {
            let _ = std::fs::write(self.control.join("release"), b"");
            let deadline = Instant::now() + Duration::from_secs(60);
            while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
            }
            if matches!(child.try_wait(), Ok(None)) {
                // SAFETY: a plain signal to the group this child leads.
                unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL) };
            }
            let _ = child.wait();
            self.record_launch_output();
        }
        // Only once the launch has ended: its agent's mount namespace binds
        // the clone, which cannot be destroyed while in use. The guard
        // destroys through the isolated snapshot daemon, not the private
        // `ah` daemon, so stopping that daemon afterwards is fine. A teardown
        // failure is held until the daemon is stopped and the repository
        // removed, so it does not leave them behind too.
        let teardown = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            #[cfg(target_os = "linux")]
            if let Some(zfs) = &self.zfs {
                zfs.finish();
            }
        }));
        if let Some(pid) = ah_test_private_daemon::stop_private_daemon(&self.ah_home) {
            self.record(&format!("stopped daemon pid {pid}"));
        }
        #[cfg(target_os = "linux")]
        self.unmount_the_launchs_fuse_mount();
        #[cfg(target_os = "macos")]
        self.unmount_the_fskit_mount();
        drop(self.repo_dir.take());
        if let Some(subvolume) = self.btrfs_subvolume.take() {
            let deleted = Command::new("btrfs")
                .args(["subvolume", "delete"])
                .arg(&subvolume)
                .reliable_output();
            self.record(&format!(
                "btrfs subvolume delete {}: {deleted:?}",
                subvolume.display()
            ));
        }
        let panicking = std::thread::panicking() || teardown.is_err();
        if panicking {
            let size = std::fs::metadata(&self.log_path).map(|meta| meta.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.log_path.display());
        }
        if let Err(payload) = teardown {
            std::panic::resume_unwind(payload);
        }
        #[cfg(target_os = "linux")]
        if !panicking {
            if let Some(host_snapshots) = &self.host_snapshots {
                host_snapshots.assert_none_new(&format!("see {}", self.log_path.display()));
            }
        }
    }
}

#[cfg(target_os = "linux")]
impl Fixture {
    /// Ask the snapshot daemon to unmount the AgentHarborFS FUSE mount the
    /// launch's branch is on, when the daemon mounted it for this launch (it
    /// was not mounted before the launch), as the daemon's own
    /// `UnmountAgentHarborFsFuse` request does. A mount that stays is
    /// recorded in the log.
    fn unmount_the_launchs_fuse_mount(&mut self) {
        if self.provider != Provider::AgentHarborFs {
            return;
        }
        let Some(mount) = self.agentharborfs_mount.take() else {
            return;
        };
        if self.fuse_mounts_before.contains(&mount) || !agentharborfs_fuse_mounts().contains(&mount)
        {
            return;
        }
        let Some(socket) = self.socket.as_deref() else {
            return;
        };
        let client = ah_fs_snapshots_daemon::client::DaemonClient::with_socket_path(socket);
        let result = client.unmount_agentharborfs_fuse(mount.to_string_lossy().as_bytes());
        let still_mounted = agentharborfs_fuse_mounts().contains(&mount);
        self.record(&format!(
            "unmount {}: {result:?}; still mounted: {still_mounted}",
            mount.display()
        ));
    }
}

/// The mount points of the AgentHarborFS FUSE mounts in this process's mount
/// table (`/proc/self/mountinfo`: field 5 the mount point, the field after
/// `-` the filesystem type, the next its source; see proc_pid_mountinfo(5)).
#[cfg(target_os = "linux")]
fn agentharborfs_fuse_mounts() -> Vec<PathBuf> {
    let table = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    table
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(' ').collect();
            let separator = fields.iter().position(|field| *field == "-")?;
            let fs_type = fields.get(separator + 1)?;
            let source = fields.get(separator + 2)?;
            if fs_type.starts_with("fuse") && *source == "agentharborfs" {
                Some(PathBuf::from(fields.get(4)?.replace("\\040", " ")))
            } else {
                None
            }
        })
        .collect()
}

/// A fresh subvolume for test `name` on the Btrfs test filesystem: the Btrfs
/// provider snapshots a subvolume, so the repository is one. Fails, never
/// skips, without the filesystem.
#[cfg(target_os = "linux")]
fn btrfs_subvolume_for(name: &str) -> PathBuf {
    let mount = ah_cli::test_config::get_btrfs_test_mount_point().unwrap_or_else(|error| {
        panic!(
            "the Btrfs test filesystem is not available ({error:#}); run `just create-test-filesystems`"
        )
    });
    let subvolume = mount.join(format!(
        "session-run-{}-{}",
        name.chars().take(40).collect::<String>(),
        std::process::id()
    ));
    let made = Command::new("btrfs")
        .args(["subvolume", "create"])
        .arg(&subvolume)
        .reliable_output()
        .expect("btrfs subvolume create");
    assert!(
        made.status.success(),
        "btrfs subvolume create {}: {}",
        subvolume.display(),
        String::from_utf8_lossy(&made.stderr)
    );
    subvolume
}

/// The source (for ZFS, the dataset) of the mount `path` is on, from this
/// process's mount table: the mount with the longest mount point containing
/// `path` (`/proc/self/mountinfo`, field 5 the mount point, the field after
/// `-` and the filesystem type the source; see proc_pid_mountinfo(5)).
#[cfg(target_os = "linux")]
fn mount_source_of(path: &Path) -> Option<String> {
    let table = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
    table
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(' ').collect();
            let point = PathBuf::from(fields.get(4)?.replace("\\040", " "));
            let separator = fields.iter().position(|field| *field == "-")?;
            let source = fields.get(separator + 2)?.to_string();
            path.starts_with(&point).then_some((point, source))
        })
        .max_by_key(|(point, _)| point.components().count())
        .map(|(_, source)| source)
}

/// Where a fixture's temporary root is made. On Linux, Cargo's per-target
/// temporary directory, outside the test dataset the view replaces.
#[cfg(target_os = "linux")]
fn fixture_root_base() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
}

/// On macOS, the system temporary directory (the test runner's short
/// per-run one): the private daemon's sockets live under the root, and a
/// Unix-domain socket path is limited to 104 bytes there (`sun_path`, see
/// unix(4)), which a root under a deep target directory exceeds.
#[cfg(target_os = "macos")]
fn fixture_root_base() -> PathBuf {
    std::env::temp_dir()
}

/// The snapshot daemon a fixture without its own (every case but interpose)
/// points `ah` at: on Linux the checkout's test daemon, which serves the
/// ZFS, Btrfs and AgentHarborFS FUSE cases.
#[cfg(target_os = "linux")]
fn default_snapshots_socket() -> Option<String> {
    Some(host_zfs_isolation::isolated_snapshots_socket())
}

/// On macOS the only case without its own daemon is FSKit, which needs none.
#[cfg(target_os = "macos")]
fn default_snapshots_socket() -> Option<String> {
    None
}

/// The FSKit case's own AgentHarborFS volume, the way
/// `scripts/create-test-filesystems.sh` provisions the shared one but owned
/// by the test: a sparse in-memory-backstore image, attached and mounted
/// through FSKit by `ah system mount-fskit-image`, and torn down by
/// `ah system unmount-fskit`. The launch is pinned to it
/// (`AGENTHARBORFS_FSKIT_MOUNT_POINT`, the provider's highest-priority
/// mount), so it neither uses nor disturbs a host mount and its branch can
/// be handed from `ah branch create` to the launch (an FSKit mount the
/// provider makes for itself owns process-local resources and cannot be).
#[cfg(target_os = "macos")]
impl Fixture {
    /// The image, device file and mount point under the fixture's root.
    fn fskit_paths(&self) -> (PathBuf, PathBuf, PathBuf) {
        let root = self.root.path();
        (
            root.join("fskit.img"),
            root.join("fskit.device"),
            root.join("fskit-mount"),
        )
    }

    /// Create and mount the test's FSKit volume; fails, never skips, when
    /// FSKit cannot mount it.
    fn mount_fskit(&mut self) {
        let (image, device, mount) = self.fskit_paths();
        std::fs::create_dir_all(&mount).expect("create the FSKit mount point");
        let mount = std::fs::canonicalize(&mount).expect("canonical FSKit mount point");
        let root = self.root.path().to_path_buf();
        let image_arg = image.to_string_lossy().into_owned();
        let created = self.ah_in(
            &root,
            &[
                "system",
                "create-fskit-image",
                "--backstore",
                "in-memory",
                "--capacity-mb",
                "2048",
                &image_arg,
            ],
        );
        assert!(
            created.status.success(),
            "`ah system create-fskit-image` (see {}):\n{}",
            self.log_path.display(),
            describe(&created)
        );
        let mount_arg = mount.to_string_lossy().into_owned();
        let device_arg = device.to_string_lossy().into_owned();
        let mounted = self.ah_in(
            &root,
            &[
                "system",
                "mount-fskit-image",
                "--image",
                &image_arg,
                "--mount-point",
                &mount_arg,
                "--device-file",
                &device_arg,
            ],
        );
        // Recorded before the assertion, so the drop tears down whatever
        // part of it was made.
        self.fskit_mount = Some(mount.clone());
        assert!(
            mounted.status.success() && fskit_volume_is_mounted(&mount),
            "FSKit mounted the test's AgentHarborFS volume at {}: this test needs the \
             AgentHarborFS FSKit extension (`com.agentharbor.AgentHarbor.AgentHarborFS`) \
             enabled (see {}):\n{}",
            mount.display(),
            self.log_path.display(),
            describe(&mounted)
        );
    }

    /// Unmount the test's FSKit volume, detach its device and remove its
    /// image; when the test has not already failed, assert that the mount is
    /// gone.
    fn unmount_the_fskit_mount(&mut self) {
        let Some(mount) = self.fskit_mount.take() else {
            return;
        };
        let (image, device, _) = self.fskit_paths();
        let root = self.root.path().to_path_buf();
        let unmounted = self.ah_in(
            &root,
            &[
                "system",
                "unmount-fskit",
                "--mount-point",
                &mount.to_string_lossy(),
                "--device-file",
                &device.to_string_lossy(),
                "--remove-image",
                &image.to_string_lossy(),
            ],
        );
        let still_mounted = fskit_volume_is_mounted(&mount);
        self.record(&format!(
            "FSKit volume {} still mounted: {still_mounted}",
            mount.display()
        ));
        if !std::thread::panicking() {
            assert!(
                unmounted.status.success() && !still_mounted,
                "the test's FSKit volume {} was unmounted (see {}):\n{}",
                mount.display(),
                self.log_path.display(),
                describe(&unmounted)
            );
        }
    }
}

/// Whether the mount table (`mount`, one `<source> on <mount point> (<type>,
/// …)` line per mount; see mount(8)) lists an AgentHarborFS volume at
/// `mount`.
#[cfg(target_os = "macos")]
fn fskit_volume_is_mounted(mount: &Path) -> bool {
    let Ok(table) = Command::new("mount").reliable_output() else {
        return false;
    };
    let needle = format!(" on {} (AgentHarborFS", mount.display());
    String::from_utf8_lossy(&table.stdout)
        .lines()
        .any(|line| line.contains(&needle))
}

fn describe(output: &Output) -> String {
    format!(
        "status {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn combined(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// `value` as one POSIX shell word.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// Run `invocation`, killing its whole process group (which it leads, and
/// which this test started) if it outstays the budget.
fn run_within_budget(mut invocation: Command) -> Output {
    use std::os::unix::process::CommandExt as _;

    invocation.process_group(0);
    let mut child = invocation
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ah");
    let pid = child.id();
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let (out_tx, out_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stdout.read_to_end(&mut buffer);
        let _ = out_tx.send(buffer);
    });
    let (err_tx, err_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stderr.read_to_end(&mut buffer);
        let _ = err_tx.send(buffer);
    });

    let deadline = Instant::now() + STEP_BUDGET;
    let status = loop {
        match child.try_wait().expect("wait on ah") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                // SAFETY: a plain signal to the group this child leads.
                unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
                break child.wait().expect("reap the killed ah");
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    Output {
        status,
        stdout: out_rx.recv().unwrap_or_default(),
        stderr: err_rx.recv().unwrap_or_default(),
    }
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@test.invalid")
        .env("GIT_COMMITTER_NAME", "fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@test.invalid")
        .reliable_output()
        .unwrap_or_else(|error| panic!("git {args:?} in {}: {error}", dir.display()));
    assert!(
        output.status.success(),
        "git {args:?} in {} failed: {}{}",
        dir.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
