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

/// The variable that hands cleanup of an allocated branch to the ledger
/// obligation of the caller, not to the `ah` that allocated it.
pub const ENV_BRANCH_EPHEMERAL_OWNER: &str = "AH_BRANCH_EPHEMERAL_OWNER";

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
}
