// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A Codex Cloud thread's changes as a patch bundle
//! (`specs/Cloud-Environments.md` § Per-service routes, "Result").
//!
//! How a cloud thread's changes reach GitHub since `codex apply` was removed
//! is a CENV-M0 probe; what the ThreadService does answer is every completed
//! file change with its diff (`ListItems`). This module writes those changes
//! as the bundle form `ah cloud land` already lands with `git am --3way`
//! (`ah_claude_cloud::bundle`, CLD-AREQ8): one `git format-patch` mbox
//! message (<https://git-scm.com/docs/git-format-patch>) whose diff is
//! assembled from the changes, with the thread's base commit as its
//! `base-commit:` trailer, so `git am --3way` can fall back on it.
//!
//! The Codex diff forms (`codex-rs` `FileChange`, as the app server reports
//! it): an update's `diff` is unified-diff hunks without file headers (a
//! diff that already has them is kept as it is); an added file's is its new
//! content, a deleted file's its old content. Successive changes to one file
//! stay successive sections of the one patch, in thread order, which `git
//! apply` applies in turn.

use crate::threads::{ChangeKind, FileChangeView};

/// The all-zero commit of the mbox separator: the patch is not a commit
/// that exists anywhere (git's own `format-patch` of a commit that does not
/// exist uses the same form).
pub const SEPARATOR_COMMIT: &str = "0000000000000000000000000000000000000000";
/// The author of a thread's patch when the caller names none.
pub const DEFAULT_AUTHOR: &str = "Codex Cloud <codex-cloud@users.noreply.agent-harbor.invalid>";
/// The fixed date line (the patch's author date is not known).
const DATE: &str = "Thu, 1 Jan 1970 00:00:00 +0000";

/// Why no patch was written.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PatchError {
    /// The thread changed no file.
    #[error("Codex thread {thread_id} changed no file")]
    Empty {
        /// The thread.
        thread_id: String,
    },
    /// A path that would write outside the repository.
    #[error("Codex thread {thread_id} changed a path outside the repository: {path:?}")]
    UnsafePath {
        /// The thread.
        thread_id: String,
        /// The path.
        path: String,
    },
}

impl PatchError {
    /// The stable code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Empty { .. } => "no_changes",
            Self::UnsafePath { .. } => "unsafe_path",
        }
    }
}

/// Whether `path` stays inside the repository: relative, no `..`, no empty
/// component, no `.git`.
pub fn is_repo_relative(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.contains('\n')
        && path.split('/').all(|c| !c.is_empty() && c != "." && c != ".." && c != ".git")
}

/// One mbox message holding every change of `changes` (module docs).
/// `subject` is its first line (the thread's title); `base` its base commit.
pub fn format_patch(
    thread_id: &str,
    subject: &str,
    author: Option<&str>,
    base: Option<&str>,
    changes: &[FileChangeView],
) -> Result<String, PatchError> {
    if changes.is_empty() {
        return Err(PatchError::Empty {
            thread_id: thread_id.to_owned(),
        });
    }
    for change in changes {
        let targets = [Some(change.path.as_str()), move_path(change)];
        for path in targets.into_iter().flatten() {
            if !is_repo_relative(path) {
                return Err(PatchError::UnsafePath {
                    thread_id: thread_id.to_owned(),
                    path: path.to_owned(),
                });
            }
        }
    }
    let subject = one_line(subject);
    let subject = if subject.is_empty() {
        format!("Codex Cloud thread {thread_id}")
    } else {
        subject
    };
    let mut out = String::new();
    out.push_str(&format!(
        "From {SEPARATOR_COMMIT} Mon Sep 17 00:00:00 2001\n"
    ));
    out.push_str(&format!("From: {}\n", author.unwrap_or(DEFAULT_AUTHOR)));
    out.push_str(&format!("Date: {DATE}\n"));
    out.push_str(&format!("Subject: [PATCH] {subject}\n\n"));
    out.push_str(&format!("Codex Cloud thread: {thread_id}\n---\n\n"));
    for change in changes {
        out.push_str(&file_diff(change));
    }
    out.push('\n');
    if let Some(base) = base.filter(|b| is_object_id(b)) {
        out.push_str(&format!("base-commit: {base}\n"));
    }
    out.push_str("-- \nah-codex-cloud\n\n");
    Ok(out)
}

fn move_path(change: &FileChangeView) -> Option<&str> {
    match &change.kind {
        ChangeKind::Update { move_path } => move_path.as_deref(),
        _ => None,
    }
}

/// A SHA-1 or SHA-256 object id in lower-case hex.
fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `text`'s first non-empty line, trimmed and at most 200 characters.
fn one_line(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    line.chars().take(200).collect()
}

/// One file's section of the patch.
fn file_diff(change: &FileChangeView) -> String {
    let path = &change.path;
    match &change.kind {
        ChangeKind::Add => {
            let mut out = format!(
                "diff --git a/{path} b/{path}\nnew file mode 100644\n--- /dev/null\n+++ b/{path}\n"
            );
            out.push_str(&whole_file_hunk(&change.diff, '+'));
            out
        }
        ChangeKind::Delete => {
            let mut out = format!(
                "diff --git a/{path} b/{path}\ndeleted file mode 100644\n--- a/{path}\n+++ /dev/null\n"
            );
            out.push_str(&whole_file_hunk(&change.diff, '-'));
            out
        }
        ChangeKind::Update { move_path } => {
            let to = move_path.as_deref().unwrap_or(path);
            let diff = &change.diff;
            if diff.starts_with("diff --git ") {
                return ensure_newline(diff);
            }
            let mut out = format!("diff --git a/{path} b/{to}\n");
            if to != path {
                out.push_str(&format!("rename from {path}\nrename to {to}\n"));
            }
            if diff.starts_with("--- ") {
                out.push_str(&ensure_newline(diff));
            } else if !diff.trim().is_empty() {
                out.push_str(&format!("--- a/{path}\n+++ b/{to}\n"));
                out.push_str(&ensure_newline(diff));
            }
            out
        }
    }
}

fn ensure_newline(text: &str) -> String {
    if text.ends_with('\n') {
        text.to_owned()
    } else {
        format!("{text}\n")
    }
}

/// The one hunk adding (`+`) or removing (`-`) all of `content`.
fn whole_file_hunk(content: &str, sign: char) -> String {
    if content.is_empty() {
        return String::new();
    }
    let lines: Vec<&str> = content.split_inclusive('\n').collect();
    let n = lines.len();
    let mut out = if sign == '+' {
        format!("@@ -0,0 +1,{n} @@\n")
    } else {
        format!("@@ -1,{n} +0,0 @@\n")
    };
    for line in lines {
        out.push(sign);
        out.push_str(line);
    }
    if !content.ends_with('\n') {
        out.push_str("\n\\ No newline at end of file\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(path: &str, kind: ChangeKind, diff: &str) -> FileChangeView {
        FileChangeView {
            turn_id: None,
            path: path.into(),
            kind,
            diff: diff.into(),
        }
    }

    #[test]
    fn a_patch_is_one_format_patch_message_with_its_base() {
        let base = "a".repeat(40);
        let text = format_patch(
            "t-1",
            "Fix the parser\nmore",
            None,
            Some(&base),
            &[
                change("new.txt", ChangeKind::Add, "one\ntwo"),
                change(
                    "src/a.rs",
                    ChangeKind::Update { move_path: None },
                    "@@ -1 +1 @@\n-a\n+b\n",
                ),
                change("old.txt", ChangeKind::Delete, "gone\n"),
            ],
        )
        .unwrap();
        assert!(text.starts_with(&format!(
            "From {SEPARATOR_COMMIT} Mon Sep 17 00:00:00 2001\n"
        )));
        assert!(text.contains("Subject: [PATCH] Fix the parser\n"));
        assert!(text.contains("@@ -0,0 +1,2 @@\n+one\n+two\n\\ No newline at end of file\n"));
        assert!(text.contains("--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n"));
        assert!(text.contains(
            "deleted file mode 100644\n--- a/old.txt\n+++ /dev/null\n@@ -1,1 +0,0 @@\n-gone\n"
        ));
        assert!(text.contains(&format!("base-commit: {base}\n")));
    }

    #[test]
    fn no_change_and_unsafe_paths_are_refused() {
        assert_eq!(
            format_patch("t", "s", None, None, &[]).unwrap_err().code(),
            "no_changes"
        );
        for bad in [
            "../x",
            "/etc/passwd",
            "a/../../b",
            ".git/hooks/pre-push",
            "a//b",
        ] {
            let err = format_patch("t", "s", None, None, &[change(bad, ChangeKind::Add, "x\n")])
                .unwrap_err();
            assert_eq!(err.code(), "unsafe_path", "{bad}");
        }
        let moved = change(
            "a.txt",
            ChangeKind::Update {
                move_path: Some("../b.txt".into()),
            },
            "",
        );
        assert_eq!(
            format_patch("t", "s", None, None, &[moved]).unwrap_err().code(),
            "unsafe_path"
        );
    }

    #[test]
    fn a_base_that_is_not_an_object_id_is_left_out() {
        let text = format_patch(
            "t",
            "",
            None,
            Some("main"),
            &[change("a", ChangeKind::Add, "x\n")],
        )
        .unwrap();
        assert!(!text.contains("base-commit"));
        assert!(text.contains("Subject: [PATCH] Codex Cloud thread t\n"));
    }
}
