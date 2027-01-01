// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The one builder of the decomposed branch operations (WA3b G1-3).
//!
//! `ah branch create`, `ah branch exec`, `ah branch delete`,
//! `ah snapshot create` and `ah snapshot delete` are the separable operations
//! every launcher composes (`specs/CLI/snapshot.md`,
//! `specs/Composable-Branch-Agent-Workflow.md`). Each caller used to spell
//! the command line itself, so their flags drifted apart
//! (`issues/2026-11-20-three-call-sites-each-build-the-ah-branch-create-command-line.org`).
//! This module builds each command line and parses each `--json` answer
//! once; the callers keep only their real choices, as parameters.

use std::ffi::OsString;
use std::path::PathBuf;

use ah_domain_types::WorkspacePrepareOutput;
use serde::Deserialize;

/// The variable that hands cleanup of an allocated branch to the ledger
/// obligation of the caller, not to the `ah` that allocated it.
pub const ENV_BRANCH_EPHEMERAL_OWNER: &str = "AH_BRANCH_EPHEMERAL_OWNER";

/// The option by which a launcher tells `ah branch create` that the branch is
/// the workspace of a sandboxed session. The command then refuses, before it
/// runs a hook or copies anything, a workspace whose copy would show a place
/// that every sandbox hides (`specs/Sandboxing/Local-Sandboxing-on-Linux.md`
/// §5.2), and it skips the hooks of the repository and of the workspace
/// (`specs/Configuration.md` § "[branch] Section"). Hidden and internal.
pub const FOR_SANDBOX_OPTION: &str = "--for-sandbox";

/// [`FOR_SANDBOX_OPTION`], to pass after [`BranchCreate::args`] for a session
/// that runs in a sandbox, or nothing for one that does not.
#[must_use]
pub fn sandbox_arg(sandboxed: bool) -> Option<&'static str> {
    sandboxed.then_some(FOR_SANDBOX_OPTION)
}

/// The option by which a launcher tells `ah branch create` that the branch is
/// the working copy of a program it starts without binding it to the branch.
/// The command then refuses, before it runs a hook or makes anything, a branch
/// only bound programs see (`specs/CLI/snapshot.md` § `ah branch create`,
/// "Working copies of launches"). Hidden and internal.
pub const FOR_LAUNCH_OPTION: &str = "--for-launch";

/// Starts a line of `ah branch create --for-launch` on stderr that the
/// launcher passes on to its user ([`launch_notices`]).
pub const LAUNCH_NOTICE_PREFIX: &str = "launch notice: ";

/// What `ah branch create --for-launch` tells the launcher's user, from its
/// `stderr`.
pub fn launch_notices(stderr: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(stderr)
        .lines()
        .filter_map(|line| line.strip_prefix(LAUNCH_NOTICE_PREFIX))
        .map(str::to_string)
        .collect()
}

/// Why AgentHarborFS interpose cannot branch on Windows until WA3d (A6): the
/// approved text `ah branch create` refuses with, and the reason a session
/// subset falls back with there (Q6).
pub const WINDOWS_INTERPOSE_UNAVAILABLE: &str = "AgentHarborFS interpose branches on Windows need \
     a long-lived interpose daemon, which is not available yet";

/// Why an operation's answer was refused.
#[derive(Debug, thiserror::Error)]
pub enum BranchOpsError {
    /// The answer was not the JSON the operation prints.
    #[error("`ah {operation}` printed no valid --json answer: {reason}")]
    Malformed {
        operation: &'static str,
        reason: String,
    },
    /// `ah branch create --branch-id <id>` answered for another branch: a
    /// branch no obligation names.
    #[error("`ah branch create` allocated branch '{allocated}' but '{requested}' was asked for")]
    BranchIdMismatch {
        requested: String,
        allocated: String,
    },
}

/// `ah branch create --json` with the caller's choices.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BranchCreate {
    /// `--branch-id`: the id the caller's obligation already names.
    pub branch_id: Option<String>,
    /// `--name`: a handle `exec`, `show` and `delete` accept in place of the
    /// id, unique among live branches and refused on a clash before
    /// anything is allocated (`specs/CLI/snapshot.md`, "Name").
    pub name: Option<String>,
    /// `--working-copy` (omitted: the command's default, `isolated`).
    pub working_copy: Option<String>,
    /// `--fs-snapshots` (omitted: `auto`).
    pub fs_snapshots: Option<String>,
    /// `--cwd`: the source.
    pub cwd: Option<PathBuf>,
    /// `--from-snapshot`: a starting point or snapshot selector.
    pub from_snapshot: Option<String>,
    /// `--task-id`: the git task branch to create in the working copy.
    pub task_id: Option<String>,
    /// `--base-branch`: the branch the task branch starts from.
    pub base_branch: Option<String>,
    /// Hand cleanup to the caller's obligation ([`ENV_BRANCH_EPHEMERAL_OWNER`]).
    pub ephemeral_owner: bool,
}

impl BranchCreate {
    /// The arguments after the `ah` executable.
    pub fn args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec!["branch".into(), "create".into(), "--json".into()];
        let mut push = |flag: &str, value: Option<OsString>| {
            if let Some(value) = value {
                args.push(flag.into());
                args.push(value);
            }
        };
        push("--branch-id", self.branch_id.clone().map(Into::into));
        push("--name", self.name.clone().map(Into::into));
        push("--working-copy", self.working_copy.clone().map(Into::into));
        push("--fs-snapshots", self.fs_snapshots.clone().map(Into::into));
        push("--cwd", self.cwd.clone().map(Into::into));
        push(
            "--from-snapshot",
            self.from_snapshot.clone().map(Into::into),
        );
        push("--task-id", self.task_id.clone().map(Into::into));
        push("--base-branch", self.base_branch.clone().map(Into::into));
        args
    }

    /// The environment the command needs besides the caller's own.
    pub fn env(&self) -> Vec<(&'static str, OsString)> {
        if self.ephemeral_owner {
            vec![(ENV_BRANCH_EPHEMERAL_OWNER, "1".into())]
        } else {
            Vec::new()
        }
    }

    /// Parse the command's `--json` answer, refusing one for another branch
    /// than the `--branch-id` asked for.
    pub fn parse_output(&self, stdout: &[u8]) -> Result<WorkspacePrepareOutput, BranchOpsError> {
        let output: WorkspacePrepareOutput =
            serde_json::from_slice(stdout).map_err(|error| BranchOpsError::Malformed {
                operation: "branch create",
                reason: error.to_string(),
            })?;
        if let (Some(requested), Some(allocated)) = (&self.branch_id, &output.branch_id) {
            if requested != allocated {
                return Err(BranchOpsError::BranchIdMismatch {
                    requested: requested.clone(),
                    allocated: allocated.clone(),
                });
            }
        }
        Ok(output)
    }
}

/// `ah snapshot create --json` of a directory, with no REST target: the
/// local form (`specs/CLI/snapshot.md` § `ah snapshot`), which captures with
/// the provider the shared selection picks for the path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SnapshotCreate {
    /// `--workspace-path`: the directory to capture.
    pub workspace_path: PathBuf,
    /// `--fs-snapshots` (omitted: the `fs-snapshots` key, else `auto`).
    pub fs_snapshots: Option<String>,
    /// `--name`.
    pub name: Option<String>,
}

/// What `ah snapshot create --json` reports (the fields callers use).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SnapshotCreated {
    /// The snapshot id `ah branch create --from-snapshot` and
    /// `ah snapshot delete` take.
    pub id: String,
    /// The provider that captured it (`zfs`, `btrfs`, `agentharborfs`,
    /// `git`).
    pub provider: Option<String>,
    /// The provider's own name for it (a ZFS `<dataset>@<snapshot>`).
    #[serde(default)]
    pub snapshot_id: Option<String>,
}

impl SnapshotCreate {
    /// The arguments after the `ah` executable.
    pub fn args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec![
            "snapshot".into(),
            "create".into(),
            "--json".into(),
            "--workspace-path".into(),
            self.workspace_path.clone().into(),
        ];
        if let Some(kind) = &self.fs_snapshots {
            args.extend(["--fs-snapshots".into(), kind.into()]);
        }
        if let Some(name) = &self.name {
            args.extend(["--name".into(), name.into()]);
        }
        args
    }

    /// Parse the command's `--json` answer.
    pub fn parse_output(&self, stdout: &[u8]) -> Result<SnapshotCreated, BranchOpsError> {
        parse_json("snapshot create", stdout)
    }
}

/// `ah snapshot delete <ID> --json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotDelete {
    /// The snapshot id.
    pub id: String,
}

impl SnapshotDelete {
    /// The arguments after the `ah` executable.
    pub fn args(&self) -> Vec<OsString> {
        vec![
            "snapshot".into(),
            "delete".into(),
            self.id.clone().into(),
            "--json".into(),
        ]
    }
}

/// `ah snapshot list --json`: the local snapshots this host records.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SnapshotList;

/// One entry of [`SnapshotList`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ListedSnapshot {
    /// The snapshot id.
    pub id: String,
}

impl SnapshotList {
    /// The arguments after the `ah` executable.
    pub fn args(&self) -> Vec<OsString> {
        vec!["snapshot".into(), "list".into(), "--json".into()]
    }

    /// Parse the command's `--json` answer.
    pub fn parse_output(&self, stdout: &[u8]) -> Result<Vec<ListedSnapshot>, BranchOpsError> {
        #[derive(Deserialize)]
        struct Answer {
            snapshots: Vec<ListedSnapshot>,
        }
        parse_json::<Answer>("snapshot list", stdout).map(|answer| answer.snapshots)
    }
}

/// `ah branch exec <BRANCH> -- <CMD>...`: `CMD` runs inside the branch,
/// bound to it under interpose, with the branch context exported
/// (`AH_BRANCH_PATH` names where the branch is for `CMD`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchExec {
    /// The branch id or live `--name`.
    pub branch: String,
    /// The command and its arguments.
    pub command: Vec<OsString>,
}

impl BranchExec {
    /// The arguments after the `ah` executable.
    pub fn args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec![
            "branch".into(),
            "exec".into(),
            self.branch.clone().into(),
            "--".into(),
        ];
        args.extend(self.command.iter().cloned());
        args
    }
}

/// `ah branch delete <BRANCH> --json`: deletes that branch only and
/// discharges its cleanup obligation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchDelete {
    /// The branch id or live `--name`.
    pub branch: String,
}

impl BranchDelete {
    /// The arguments after the `ah` executable.
    pub fn args(&self) -> Vec<OsString> {
        vec![
            "branch".into(),
            "delete".into(),
            self.branch.clone().into(),
            "--json".into(),
        ]
    }
}

/// `ah branch list --json`: the live branches this host owns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BranchList;

/// One entry of [`BranchList`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ListedBranch {
    /// The branch id.
    pub branch_id: String,
    /// Its `--name`, if it has one.
    #[serde(default)]
    pub name: Option<String>,
}

impl BranchList {
    /// The arguments after the `ah` executable.
    pub fn args(&self) -> Vec<OsString> {
        vec!["branch".into(), "list".into(), "--json".into()]
    }

    /// Parse the command's `--json` answer.
    pub fn parse_output(&self, stdout: &[u8]) -> Result<Vec<ListedBranch>, BranchOpsError> {
        #[derive(Deserialize)]
        struct Answer {
            #[serde(default)]
            branches: Vec<ListedBranch>,
        }
        parse_json::<Answer>("branch list", stdout).map(|answer| answer.branches)
    }
}

fn parse_json<T: serde::de::DeserializeOwned>(
    operation: &'static str,
    stdout: &[u8],
) -> Result<T, BranchOpsError> {
    serde_json::from_slice(stdout).map_err(|error| BranchOpsError::Malformed {
        operation,
        reason: error.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WA3b G1-3: the builder spells every flag the callers use, in one
    /// order, and adds the ephemeral-owner variable only when asked; the
    /// parser accepts the answer for the requested branch and refuses one
    /// for another (a branch no obligation names). The callers' own
    /// parameter mappings are tested beside them (`start.rs`, `executor.rs`,
    /// `local_task_manager.rs`).
    #[test]
    fn wa3b_one_builder_composes_branch_create_for_every_caller() {
        let create = BranchCreate {
            branch_id: Some("b-1".into()),
            name: Some("subset-1".into()),
            working_copy: Some("cow-overlay".into()),
            fs_snapshots: Some("zfs".into()),
            cwd: Some(PathBuf::from("/src")),
            from_snapshot: Some("sp-1".into()),
            task_id: Some("task".into()),
            base_branch: Some("main".into()),
            ephemeral_owner: true,
        };
        let args: Vec<String> =
            create.args().into_iter().map(|a| a.into_string().unwrap()).collect();
        assert_eq!(
            args,
            [
                "branch",
                "create",
                "--json",
                "--branch-id",
                "b-1",
                "--name",
                "subset-1",
                "--working-copy",
                "cow-overlay",
                "--fs-snapshots",
                "zfs",
                "--cwd",
                "/src",
                "--from-snapshot",
                "sp-1",
                "--task-id",
                "task",
                "--base-branch",
                "main",
            ]
        );
        assert_eq!(
            create.env(),
            vec![(ENV_BRANCH_EPHEMERAL_OWNER, OsString::from("1"))]
        );
        assert_eq!(
            BranchCreate::default().args(),
            ["branch", "create", "--json"].map(OsString::from).to_vec()
        );
        assert!(BranchCreate::default().env().is_empty());

        let answer = |id: &str| {
            format!(
                r#"{{"exec_path":"/w","working_copy":"cow-overlay","provider":"zfs","cleanup_token":null,"branch_id":"{id}"}}"#
            )
        };
        assert_eq!(
            create.parse_output(answer("b-1").as_bytes()).unwrap().branch_id.as_deref(),
            Some("b-1")
        );
        assert!(matches!(
            create.parse_output(answer("other").as_bytes()),
            Err(BranchOpsError::BranchIdMismatch { .. })
        ));
        assert!(matches!(
            create.parse_output(b"not json"),
            Err(BranchOpsError::Malformed { .. })
        ));
    }

    #[test]
    fn only_the_marked_lines_are_passed_on_to_the_user() {
        let stderr = format!("warning: other\n{LAUNCH_NOTICE_PREFIX}a worktree\nmore\n");
        assert_eq!(launch_notices(stderr.as_bytes()), ["a worktree"]);
        assert!(launch_notices(b"a launch notice: no\n").is_empty());
    }

    fn strings(args: Vec<OsString>) -> Vec<String> {
        args.into_iter().map(|a| a.into_string().unwrap()).collect()
    }

    /// WA3b G1-3: the snapshot, exec, delete and list operations the subset
    /// store composes are spelled once, and their answers parsed once.
    #[test]
    fn wa3b_one_builder_composes_the_other_branch_operations() {
        let create = SnapshotCreate {
            workspace_path: PathBuf::from("/baseline"),
            fs_snapshots: Some("btrfs".into()),
            name: Some("baseline-1".into()),
        };
        assert_eq!(
            strings(create.args()),
            [
                "snapshot",
                "create",
                "--json",
                "--workspace-path",
                "/baseline",
                "--fs-snapshots",
                "btrfs",
                "--name",
                "baseline-1"
            ]
        );
        assert_eq!(
            strings(
                SnapshotCreate {
                    workspace_path: PathBuf::from("/b"),
                    ..SnapshotCreate::default()
                }
                .args()
            ),
            ["snapshot", "create", "--json", "--workspace-path", "/b"]
        );
        let created = create
            .parse_output(
                br#"{"id":"sp-1","snapshot_id":"s","provider":"zfs","workspace_path":"/baseline"}"#,
            )
            .unwrap();
        assert_eq!(
            created,
            SnapshotCreated {
                id: "sp-1".into(),
                provider: Some("zfs".into()),
                snapshot_id: Some("s".into()),
            }
        );
        assert!(matches!(
            create.parse_output(b"{}"),
            Err(BranchOpsError::Malformed { .. })
        ));

        assert_eq!(
            strings(SnapshotDelete { id: "sp-1".into() }.args()),
            ["snapshot", "delete", "sp-1", "--json"]
        );
        assert_eq!(strings(SnapshotList.args()), ["snapshot", "list", "--json"]);
        assert_eq!(
            SnapshotList
                .parse_output(br#"{"snapshots":[{"id":"sp-1","provider":"zfs"}]}"#)
                .unwrap(),
            vec![ListedSnapshot { id: "sp-1".into() }]
        );

        let exec = BranchExec {
            branch: "subset-1".into(),
            command: vec!["/bin/ah".into(), "agent".into(), "--x".into()],
        };
        assert_eq!(
            strings(exec.args()),
            [
                "branch", "exec", "subset-1", "--", "/bin/ah", "agent", "--x"
            ]
        );
        assert_eq!(
            strings(
                BranchDelete {
                    branch: "subset-1".into()
                }
                .args()
            ),
            ["branch", "delete", "subset-1", "--json"]
        );
        assert_eq!(strings(BranchList.args()), ["branch", "list", "--json"]);
        assert_eq!(
            BranchList
                .parse_output(
                    br#"{"branches":[{"branch_id":"branch-1","name":"subset-1","x":1},{"branch_id":"branch-2"}],"count":2}"#
                )
                .unwrap(),
            vec![
                ListedBranch {
                    branch_id: "branch-1".into(),
                    name: Some("subset-1".into())
                },
                ListedBranch {
                    branch_id: "branch-2".into(),
                    name: None
                }
            ]
        );
    }
}
