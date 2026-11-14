// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // the review commands narrate themselves on stdout

//! What an `ah review` run reviews: the diff and its summary for `changes`,
//! the tracked inventory for `codebase`.
//!
//! Resolved by the dispatcher before anything exists — an empty changeset is
//! answered with "No changes to review." and costs nothing — and handed to the
//! loop, which renders it into every reviewer's prompt
//! (`ah-lib/loops/review-prompts.ts`).

use ah_process_output::ReliableOutput;
use anyhow::Context as _;
use std::path::PathBuf;

/// What a run reviews: the diff and its summary for `changes`, the tracked
/// inventory for `codebase`.
pub(crate) fn review_subject(
    kind: ReviewSubjectKind,
    target: Option<&str>,
    paths: &[PathBuf],
) -> anyhow::Result<ReviewSubject> {
    match kind {
        ReviewSubjectKind::Changes => {
            let diff = get_diff(target, paths)?;
            let diff_stat = get_diff_stat(target, paths)?;
            let changed_files = changed_files(target, paths)?;
            let summary = build_changes_summary(target, &diff_stat, &changed_files, paths);
            Ok(ReviewSubject {
                kind,
                summary,
                file_list: changed_files,
                diff: Some(diff),
            })
        }
        ReviewSubjectKind::Codebase => {
            let tracked_files = tracked_files(paths)?;
            if tracked_files.is_empty() {
                anyhow::bail!("no tracked files matched the requested codebase review target");
            }
            let path_filter = if paths.is_empty() {
                "all tracked files".to_string()
            } else {
                format_path_filter(paths)
            };
            let summary = format!(
                "Codebase review over {path_filter}\nTracked files: {}",
                tracked_files.len()
            );
            Ok(ReviewSubject {
                kind,
                summary,
                file_list: tracked_files,
                diff: None,
            })
        }
    }
}

pub(crate) fn get_diff(target: Option<&str>, pathspecs: &[PathBuf]) -> anyhow::Result<String> {
    if let Some(range) = target {
        return run_git(&["diff", range], pathspecs);
    }

    let staged = run_git(&["diff", "--cached"], pathspecs)?;
    if !staged.trim().is_empty() {
        return Ok(staged);
    }

    let unstaged = run_git(&["diff"], pathspecs)?;
    if !unstaged.trim().is_empty() {
        return Ok(unstaged);
    }

    run_git(&["diff", "HEAD~1..HEAD"], pathspecs)
}

pub(crate) fn get_diff_stat(target: Option<&str>, pathspecs: &[PathBuf]) -> anyhow::Result<String> {
    if let Some(range) = target {
        return run_git(&["diff", "--stat", range], pathspecs);
    }

    let staged = run_git(&["diff", "--cached", "--stat"], pathspecs)?;
    if !staged.trim().is_empty() {
        return Ok(staged);
    }

    let unstaged = run_git(&["diff", "--stat"], pathspecs)?;
    if !unstaged.trim().is_empty() {
        return Ok(unstaged);
    }

    run_git(&["diff", "--stat", "HEAD~1..HEAD"], pathspecs)
}

pub(crate) fn changed_files(
    target: Option<&str>,
    pathspecs: &[PathBuf],
) -> anyhow::Result<Vec<String>> {
    if let Some(range) = target {
        return git_lines(&["diff", "--name-only", range], pathspecs);
    }

    let staged = git_lines(&["diff", "--cached", "--name-only"], pathspecs)?;
    if !staged.is_empty() {
        return Ok(staged);
    }

    let unstaged = git_lines(&["diff", "--name-only"], pathspecs)?;
    if !unstaged.is_empty() {
        return Ok(unstaged);
    }

    git_lines(&["diff", "--name-only", "HEAD~1..HEAD"], pathspecs)
}

/// Run a git command and capture stdout.
pub(crate) fn run_git(args: &[&str], pathspecs: &[PathBuf]) -> anyhow::Result<String> {
    let output = git_command(args, pathspecs).reliable_output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("git {} failed: {}", args.join(" "), stderr.trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

pub(crate) fn git_lines(args: &[&str], pathspecs: &[PathBuf]) -> anyhow::Result<Vec<String>> {
    Ok(run_git(args, pathspecs)?
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

pub(crate) fn git_command(args: &[&str], pathspecs: &[PathBuf]) -> std::process::Command {
    let mut command = std::process::Command::new("git");
    command.args(args);
    if !pathspecs.is_empty() {
        command.arg("--");
        command.args(pathspecs.iter().map(|path| path.as_os_str()));
    }
    command
}

pub(crate) fn git_repo_root() -> anyhow::Result<PathBuf> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .reliable_output()
        .context("failed to run git rev-parse --show-toplevel")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("failed to locate git repository root: {}", stderr.trim());
    }
    Ok(PathBuf::from(
        String::from_utf8_lossy(&output.stdout).trim(),
    ))
}

pub(crate) fn tracked_files(pathspecs: &[PathBuf]) -> anyhow::Result<Vec<String>> {
    git_lines(&["ls-files"], pathspecs)
}

pub(crate) fn build_changes_summary(
    target: Option<&str>,
    diff_stat: &str,
    changed_files: &[String],
    pathspecs: &[PathBuf],
) -> String {
    let mut summary = String::new();
    match target {
        Some(target) => {
            summary.push_str("Git changes review for ");
            summary.push_str(target);
            summary.push('\n');
        }
        None => summary.push_str("Git changes review\n"),
    }
    if !pathspecs.is_empty() {
        summary.push_str("Path filter: ");
        summary.push_str(&format_path_filter(pathspecs));
        summary.push('\n');
    }
    if !diff_stat.trim().is_empty() {
        summary.push_str(diff_stat.trim());
        summary.push('\n');
    }
    summary.push_str(&format!("Changed files: {}", changed_files.len()));
    summary
}

pub(crate) fn format_path_filter(pathspecs: &[PathBuf]) -> String {
    pathspecs
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// What an `ah review` run reviews: a diff (`changes`) or the tracked tree
/// (`codebase`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum ReviewSubjectKind {
    Changes,
    Codebase,
}

impl ReviewSubjectKind {
    /// The subcommand spelling.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Changes => "changes",
            Self::Codebase => "codebase",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ReviewSubject {
    pub(crate) kind: ReviewSubjectKind,
    pub(crate) summary: String,
    pub(crate) file_list: Vec<String>,
    pub(crate) diff: Option<String>,
}

impl ReviewSubject {
    pub(crate) fn is_empty_changeset(&self) -> bool {
        matches!(self.kind, ReviewSubjectKind::Changes)
            && self.diff.as_deref().is_none_or(|diff| diff.trim().is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    use std::ffi::OsStr;

    #[test]
    #[serial_test::parallel(env)]
    fn git_command_appends_pathspec_after_separator() {
        let command = git_command(&["diff", "--stat"], &[Path::new("crates/ah-cli").into()]);
        let args: Vec<_> = command.get_args().map(OsStr::to_string_lossy).collect();

        assert_eq!(args, vec!["diff", "--stat", "--", "crates/ah-cli"]);
    }
}
