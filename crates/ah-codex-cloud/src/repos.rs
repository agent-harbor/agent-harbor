// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resolving a declared repository (`owner/name`) to the id and ref Codex
//! Cloud's environment configurations take (`specs/Cloud-Environments.md` §
//! Rendered artifacts per service: "repositories as slugs; apply resolves
//! their ids").
//!
//! A configuration names a repository as `github-<numeric id>` with a `ref`
//! (CODEX-M1 notes). The numeric id and the default branch are GitHub's,
//! read through the operator's `gh` login (`gh api repos/<owner>/<name>`,
//! <https://docs.github.com/en/rest/repos/repos#get-a-repository>), so a
//! private repository the operator can read resolves too.

use std::process::Command;

use ah_process_output::ReliableOutput as _;

use crate::model::Repository;

/// Why a repository did not resolve.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("cannot resolve repository {slug} for Codex Cloud: {detail}")]
pub struct ResolveError {
    /// The `owner/name`.
    pub slug: String,
    /// Why.
    pub detail: String,
}

/// Resolves `owner/name` slugs.
#[async_trait::async_trait]
pub trait RepoResolver: Send + Sync {
    /// The configuration's repository entry for `slug`.
    async fn resolve(&self, slug: &str) -> Result<Repository, ResolveError>;
}

/// The `repository_id` of a GitHub numeric id.
pub fn github_repository_id(id: u64) -> String {
    format!("github-{id}")
}

/// Reads the `id` and `default_branch` of `gh api repos/<slug>`'s answer.
pub fn parse_repo_answer(slug: &str, text: &str) -> Result<Repository, ResolveError> {
    let error = |detail: String| ResolveError {
        slug: slug.to_owned(),
        detail,
    };
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| error(format!("the answer is not JSON ({e})")))?;
    let id = value
        .get("id")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| error("the answer has no numeric id".into()))?;
    let branch = value
        .get("default_branch")
        .and_then(serde_json::Value::as_str)
        .filter(|b| !b.is_empty())
        .ok_or_else(|| error("the answer has no default branch".into()))?;
    Ok(Repository {
        repository_id: github_repository_id(id),
        git_ref: branch.to_owned(),
        mount_path: None,
        github_link_id: None,
    })
}

/// [`RepoResolver`] through the GitHub CLI.
#[derive(Clone, Debug)]
pub struct GhRepoResolver {
    program: String,
}

impl Default for GhRepoResolver {
    fn default() -> Self {
        Self {
            program: "gh".into(),
        }
    }
}

impl GhRepoResolver {
    /// A resolver running `program` instead of `gh`.
    pub fn with_program(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
        }
    }
}

#[async_trait::async_trait]
impl RepoResolver for GhRepoResolver {
    async fn resolve(&self, slug: &str) -> Result<Repository, ResolveError> {
        if !ah_cloud_sessions::declaration::is_repo_slug(slug) {
            return Err(ResolveError {
                slug: slug.to_owned(),
                detail: "not an owner/name slug".into(),
            });
        }
        let program = self.program.clone();
        let path = format!("repos/{slug}");
        let output = tokio::task::spawn_blocking(move || {
            Command::new(program).args(["api", &path]).reliable_output()
        })
        .await
        .map_err(|e| ResolveError {
            slug: slug.to_owned(),
            detail: e.to_string(),
        })?
        .map_err(|e| ResolveError {
            slug: slug.to_owned(),
            detail: format!("could not run gh: {e}"),
        })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(ResolveError {
                slug: slug.to_owned(),
                detail: format!("gh api answered {}: {}", output.status, stderr.trim()),
            });
        }
        parse_repo_answer(slug, &String::from_utf8_lossy(&output.stdout))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_gives_the_id_and_default_branch() {
        let repo = parse_repo_answer(
            "o/r",
            r#"{"id":1490519412,"full_name":"o/r","default_branch":"main","private":true}"#,
        )
        .unwrap();
        assert_eq!(repo.repository_id, "github-1490519412");
        assert_eq!(repo.git_ref, "main");
        assert_eq!(
            parse_repo_answer("o/r", r#"{"id":"x"}"#).unwrap_err().slug,
            "o/r"
        );
        assert!(parse_repo_answer("o/r", r#"{"id":1}"#).is_err());
    }
}
