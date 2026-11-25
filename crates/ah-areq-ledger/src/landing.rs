// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Landing an AREQ write (`specs/Manager-Agent.md` § Approving, rewording
//! and rejecting): "every such edit lands the way any change to that
//! repository lands: through the landing queue for a repository with an
//! `agents` branch, or as a pull request to `latest` for a spec repository.
//! The server never commits to a mainline directly."
//!
//! A write is prepared as a branch `areq/<kind>-<id>` (`crate::writes`),
//! which the ledger shows at once with `approval.landing.state: pending`.
//! [`land`] hands the card's newest write to its route: it registers the
//! branch with the landing queue and pushes it (`queued`), or pushes it and
//! opens a pull request into its target (`pr_open`). Pushing runs the
//! repository's pre-push gate and needs credentials, so it runs where a
//! developer would push: `ah agent areq land` in a dev shell, not the
//! daemon. Once the card is on its target the ledger reports `landed`,
//! computed like every stage.

use std::path::Path;
use std::process::{Command, Stdio};

use ah_process_output::ReliableOutput;
use ah_rest_api_contract::areq_ledger::{AreqLandingState, AreqLandingVia};

use crate::ledger::{LedgerInput, route_for, writes_on};
use crate::ops::OpError;
use crate::spec_edit::git;
use crate::writes::parse_key;

/// The landing queue's script, relative to a repository's root.
pub const LAND_QUEUE_SCRIPT: &str = "scripts/land_queue.py";
/// The remote a prepared branch is pushed to.
pub const PUSH_REMOTE: &str = "origin";

/// What [`land`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Landed {
    pub branch: String,
    pub target: String,
    pub via: AreqLandingVia,
    pub state: AreqLandingState,
    /// The pull request, for [`AreqLandingVia::PullRequest`].
    pub url: Option<String>,
    pub message: String,
}

/// Push the newest write prepared on the card `key` along its route, as
/// `session` (the handle the landing queue's notices go to).
pub fn land(input: &LedgerInput, key: &str, session: &str) -> Result<Landed, OpError> {
    let (repo_name, id, _) = parse_key(key)?;
    let repo = input
        .repos
        .iter()
        .find(|r| r.roles.name == repo_name)
        .ok_or_else(|| OpError::NotFound(format!("repository `{repo_name}`")))?;
    let edit = writes_on(&repo.edits, id)
        .into_iter()
        .next()
        .ok_or_else(|| OpError::NotFound(format!("no prepared write on `{key}`")))?;
    if !edit.local {
        return Err(OpError::Conflict(format!(
            "{} is only on {PUSH_REMOTE}; it was pushed from another checkout",
            edit.branch
        )));
    }
    let target = edit.target.clone().ok_or_else(|| {
        OpError::Conflict(format!(
            "{} names no target branch (Areq-Target)",
            edit.branch
        ))
    })?;
    let via = route_for(&repo.roles, &target);
    run_route(&repo.roles.path, &edit.branch, &target, via, session, id).map_err(OpError::Conflict)
}

fn run_route(
    repo: &Path,
    branch: &str,
    target: &str,
    via: AreqLandingVia,
    session: &str,
    id: &str,
) -> Result<Landed, String> {
    match via {
        AreqLandingVia::LandQueue => {
            if !repo.join(LAND_QUEUE_SCRIPT).is_file() {
                return Err(format!(
                    "{} has no {LAND_QUEUE_SCRIPT}; land {branch} into {target} the way that repository lands changes",
                    repo.display()
                ));
            }
            run(
                repo,
                "python3",
                &[
                    LAND_QUEUE_SCRIPT,
                    "register",
                    "--branch",
                    branch,
                    "--session",
                    session,
                ],
            )?;
            git(repo, &["push", PUSH_REMOTE, branch], &[], None)?;
            Ok(Landed {
                branch: branch.to_string(),
                target: target.to_string(),
                via,
                state: AreqLandingState::Queued,
                url: None,
                message: format!(
                    "{branch} registered with the landing queue and pushed; it lands in {target}"
                ),
            })
        }
        AreqLandingVia::PullRequest => {
            git(repo, &["push", PUSH_REMOTE, branch], &[], None)?;
            let subject = git(repo, &["log", "-1", "--format=%s", branch], &[], None)?;
            let body = format!(
                "The AREQ write on {id}, prepared from the changes sidebar or `ah agent areq`."
            );
            let url = run(
                repo,
                "gh",
                &[
                    "pr", "create", "--base", target, "--head", branch, "--title", &subject,
                    "--body", &body,
                ],
            )?;
            let url = url.lines().last().unwrap_or_default().trim().to_string();
            Ok(Landed {
                branch: branch.to_string(),
                target: target.to_string(),
                via,
                state: AreqLandingState::PrOpen,
                url: Some(url.clone()),
                message: format!("pull request {url} into {target}"),
            })
        }
    }
}

fn run(dir: &Path, program: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(program)
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .reliable_output()
        .map_err(|e| format!("could not run {program}: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "`{program} {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
