// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The launch plan of a task that changes several repositories
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Patch bundles
//! (CLD-AREQ8)", "Launching").
//!
//! A cloud session can push only to the repositories its environment
//! attached. [`plan_launch`] decides, for the repositories of one task, which
//! are attached and which receive their change as a patch bundle beside the
//! issue, and writes the instruction the session's prompt carries for each
//! bundle. The launcher (CLD-M3) calls it; `ah cloud land --bundle-from-session`
//! (CLD-AREQ9) reads what the session wrote at the planned path.
//!
//! Whether a session can attach several repositories is not yet measured
//! (CLD-M2's live check on a cleared account). Until it is, the launcher
//! passes [`AttachSupport::PrimaryOnly`].

use crate::bundle::bundle_path_for;
use crate::repo_url::{redact_url, repo_identity, repo_name};

/// What the session environment can attach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachSupport {
    /// Only the first repository; every other one gets a patch bundle.
    PrimaryOnly,
    /// Every repository of the task.
    All,
}

/// A repository that receives its change as a patch bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleTarget {
    /// The repository's URL, as given (without user information).
    pub repo_url: String,
    /// Its name, the `<repo>` of the bundle's file name.
    pub repo_name: String,
    /// The bundle's path inside the primary repository, beside the issue.
    pub path: String,
}

/// What to launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    /// The repositories the session attaches, primary first.
    pub attached: Vec<String>,
    /// The repositories it hands a patch bundle for.
    pub bundles: Vec<BundleTarget>,
    /// The text appended to the session's prompt; empty without bundles.
    pub prompt_addendum: String,
}

/// Why no plan can be made.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlanError {
    /// No repository was given.
    #[error("a launch names at least one repository")]
    NoRepository,
    /// A repository URL without a name (no path).
    #[error("repository {0} has no name")]
    Unnamed(String),
    /// One repository given twice.
    #[error("repository {0} is given twice")]
    Duplicate(String),
    /// Two bundled repositories share a name, so their bundles would share a
    /// path.
    #[error("two repositories are named {0}; their patch bundles would collide")]
    NameCollision(String),
    /// The issue path is not a relative `….md` path in the primary repository.
    #[error("the issue path {0:?} is not a relative path to a .md file")]
    IssuePath(String),
}

/// The plan for a task over `repos` (primary first) whose issue is
/// `issue_path` in the primary repository.
pub fn plan_launch(
    repos: &[String],
    attach: AttachSupport,
    issue_path: &str,
) -> Result<LaunchPlan, PlanError> {
    let primary = repos.first().ok_or(PlanError::NoRepository)?;
    let mut seen_ids: Vec<String> = Vec::new();
    let mut seen_names: Vec<String> = Vec::new();
    for repo in repos {
        let id = repo_identity(repo);
        if seen_ids.contains(&id) {
            return Err(PlanError::Duplicate(redact_url(repo)));
        }
        seen_ids.push(id);
        let name = repo_name(repo).ok_or_else(|| PlanError::Unnamed(redact_url(repo)))?;
        if seen_names.contains(&name) {
            return Err(PlanError::NameCollision(name));
        }
        seen_names.push(name);
    }
    let bundled: &[String] = match attach {
        AttachSupport::All => &[],
        AttachSupport::PrimaryOnly => &repos[1..],
    };
    let attached: Vec<String> = match attach {
        AttachSupport::All => repos.iter().map(|r| redact_url(r)).collect(),
        AttachSupport::PrimaryOnly => vec![redact_url(primary)],
    };
    let mut bundles = Vec::new();
    for repo in bundled {
        let name = repo_name(repo).ok_or_else(|| PlanError::Unnamed(redact_url(repo)))?;
        let path = bundle_path_for(issue_path, &name)
            .ok_or_else(|| PlanError::IssuePath(issue_path.to_string()))?;
        bundles.push(BundleTarget {
            repo_url: redact_url(repo),
            repo_name: name,
            path,
        });
    }
    let prompt_addendum = prompt_addendum(&redact_url(primary), &bundles);
    Ok(LaunchPlan {
        attached,
        bundles,
        prompt_addendum,
    })
}

/// The instruction for each bundle: the session can push only `primary`;
/// the change to each other repository goes into its bundle, in the format
/// `land` applies.
fn prompt_addendum(primary: &str, bundles: &[BundleTarget]) -> String {
    if bundles.is_empty() {
        return String::new();
    }
    let mut text = format!(
        "Repositories you cannot push: this session can push only to {primary}. \
         Do not try to push to any other repository. For each repository below, \
         make and test the change in a clone of it, starting from its landing \
         branch, commit it there, and write the commits as a patch bundle into \
         this repository at the path given, with \
         `git format-patch --stdout --base=<base> <base>..HEAD > <path>`, \
         where <base> is the landing-branch commit you started from. Commit the \
         bundle with the rest of your work in this repository and push it with \
         your branch. Do not edit a bundle by hand.\n"
    );
    for bundle in bundles {
        text.push_str(&format!("- {}: {}\n", bundle.repo_url, bundle.path));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repos(urls: &[&str]) -> Vec<String> {
        urls.iter().map(|u| (*u).to_string()).collect()
    }

    #[test]
    fn primary_only_attaches_the_first_and_bundles_the_rest() {
        let plan = plan_launch(
            &repos(&[
                "https://github.com/metacraft-labs/reprobuild-pm",
                "https://github.com/metacraft-labs/reprobuild.git",
                "git@github.com:metacraft-labs/io-mon.git",
            ]),
            AttachSupport::PrimaryOnly,
            "issues/2026-11-12-x.md",
        )
        .unwrap();
        assert_eq!(
            plan.attached,
            ["https://github.com/metacraft-labs/reprobuild-pm"]
        );
        let paths: Vec<&str> = plan.bundles.iter().map(|b| b.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "issues/2026-11-12-x.reprobuild.patch",
                "issues/2026-11-12-x.io-mon.patch"
            ]
        );
        assert!(plan.prompt_addendum.contains("issues/2026-11-12-x.io-mon.patch"));
        assert!(plan.prompt_addendum.contains("git format-patch --stdout --base="));
    }

    #[test]
    fn all_attached_needs_no_bundle() {
        let plan = plan_launch(
            &repos(&["https://h/o/a", "https://u:secret@h/o/b"]),
            AttachSupport::All,
            "issues/x.md",
        )
        .unwrap();
        assert_eq!(
            plan.attached,
            ["https://h/o/a", "https://h/o/b"],
            "no user information"
        );
        assert!(plan.bundles.is_empty());
        assert!(plan.prompt_addendum.is_empty());
    }

    #[test]
    fn plans_that_cannot_work_are_refused() {
        let one = |urls: &[&str], issue: &str| {
            plan_launch(&repos(urls), AttachSupport::PrimaryOnly, issue).unwrap_err()
        };
        assert_eq!(
            plan_launch(&[], AttachSupport::PrimaryOnly, "x.md").unwrap_err(),
            PlanError::NoRepository
        );
        assert!(matches!(
            one(&["https://h/o/a", "git@h:O/A.git"], "x.md"),
            PlanError::Duplicate(_)
        ));
        assert_eq!(
            one(&["https://h/o/a", "https://h/p/b", "https://g/q/b"], "x.md"),
            PlanError::NameCollision("b".to_string())
        );
        assert!(matches!(
            one(&["https://h/o/a", "https://h/o/b"], "../x.md"),
            PlanError::IssuePath(_)
        ));
        assert!(matches!(
            one(&["https://h/"], "x.md"),
            PlanError::Unnamed(_)
        ));
    }
}
