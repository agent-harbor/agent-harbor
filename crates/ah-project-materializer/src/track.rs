// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tracked branches: the branches of a repository that the workspace event
//! feed follows (`specs/Workspace-Repositories.md` §"Tracked branches";
//! `specs/Coordinator-Agent.md` §"What it is fed").
//!
//! A `plan` reports them as each repository's `track`. They affect neither
//! the closure nor what is materialized, so they are not one of the
//! preparer's plan checks ([`crate::validate`]); they are checked where they
//! are declared (the plain Git membership file) and where they are consumed
//! (the server's commit sweep), both through [`check_tracked_branches`].
//!
//! Each entry is a branch name written without `refs/heads/`, valid under
//! `git check-ref-format --branch`
//! (<https://git-scm.com/docs/git-check-ref-format>). The rules are applied
//! here in Rust, without running Git, because the plain Git adapter checks
//! its membership inside the pure, sandboxed `plan` as well as in `resolve`.
//! The unit tests compare this implementation with the real
//! `git check-ref-format --branch` over a corpus of names.

use std::collections::BTreeSet;

/// Why `name` is not a tracked branch name, or `Ok` when it is one.
///
/// Beyond `git check-ref-format --branch`, a tracked branch may not be
/// written with a `refs/` prefix (it is a branch name, not a ref) and may not
/// contain a glob character: `track` names branches, it does not match them.
pub fn check_tracked_branch(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("a tracked branch may not be empty".to_string());
    }
    if name.starts_with("refs/") {
        return Err(format!(
            "tracked branch {name:?} is written as a ref; name the branch without `refs/heads/`"
        ));
    }
    if name.contains(['*', '?', '[']) {
        return Err(format!(
            "tracked branch {name:?} contains a glob character; `track` lists branch names"
        ));
    }
    check_ref_format_branch(name).map_err(|why| format!("tracked branch {name:?} {why}"))
}

/// Check a whole `track` list: every entry valid, none repeated.
pub fn check_tracked_branches(track: &[String]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for name in track {
        check_tracked_branch(name)?;
        if !seen.insert(name.as_str()) {
            return Err(format!("tracked branch {name:?} is listed twice"));
        }
    }
    Ok(())
}

/// The rules of `git check-ref-format --branch <name>`: `refs/heads/<name>`
/// must be a valid ref name, and the name may not start with `-` nor be
/// `HEAD`. See the numbered rules of
/// <https://git-scm.com/docs/git-check-ref-format#_description>.
fn check_ref_format_branch(name: &str) -> Result<(), &'static str> {
    if name.starts_with('-') {
        return Err("may not start with '-'");
    }
    if name == "HEAD" {
        return Err("may not be HEAD");
    }
    // Rule 9: the single character `@` is not a valid name.
    if name == "@" {
        return Err("may not be '@'");
    }
    // Rule 6: no leading or trailing slash, no empty component.
    if name.starts_with('/') || name.ends_with('/') || name.contains("//") {
        return Err("has an empty path component");
    }
    // Rule 7: may not end with a dot.
    if name.ends_with('.') {
        return Err("may not end with '.'");
    }
    // Rule 3: no `..` anywhere; rule 8: no `@{`.
    if name.contains("..") {
        return Err("may not contain '..'");
    }
    if name.contains("@{") {
        return Err("may not contain '@{'");
    }
    // Rules 4, 5 and 10: no control characters, space, `~ ^ : ? * [ \`.
    if name.chars().any(|c| {
        c.is_ascii_control() || matches!(c, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\')
    }) {
        return Err("contains a character a ref name may not contain");
    }
    // Rule 1: no component starts with `.` or ends with `.lock`.
    for component in name.split('/') {
        if component.starts_with('.') {
            return Err("has a path component starting with '.'");
        }
        if component.ends_with(".lock") {
            return Err("has a path component ending with '.lock'");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    //! # Mocks
    //!
    //! None: the oracle is the real `git check-ref-format --branch`.

    use super::*;
    use ah_process_output::ReliableOutput;
    use std::process::Command;

    /// Names that exercise every rule, valid and invalid.
    const CORPUS: &[&str] = &[
        "main",
        "release",
        "feature/login",
        "release/2026.10",
        "a.b",
        "v1",
        "x-y_z",
        "-main",
        "HEAD",
        "a@b",
        "a@{1}",
        "/main",
        "main/",
        "a//b",
        "main.",
        "a..b",
        ".hidden",
        "a/.hidden",
        "main.lock",
        "a/b.lock/c",
        "a b",
        "a~1",
        "a^",
        "a:b",
        "a\\b",
        "a\tb",
        "\u{7f}x",
    ];

    fn git_accepts(name: &str) -> bool {
        Command::new("git")
            .args(["check-ref-format", "--branch", name])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .reliable_output()
            .expect("run git check-ref-format")
            .status
            .success()
    }

    /// The Rust rules agree with `git check-ref-format --branch` on every name
    /// of the corpus (glob characters and `refs/` are refused on top of it and
    /// are checked separately below).
    #[test]
    fn agrees_with_git_check_ref_format_branch() {
        for name in CORPUS {
            assert_eq!(
                check_ref_format_branch(name).is_ok(),
                git_accepts(name),
                "disagreement with git on {name:?}"
            );
        }
    }

    /// Empty names, `refs/` prefixes, globs and repeats are refused.
    #[test]
    fn track_lists_are_names_without_refs_globs_or_repeats() {
        // `@` alone is never a ref name (rule 9); `git check-ref-format --branch`
        // expands it to the current branch instead, so it is not in the corpus.
        assert!(check_tracked_branch("@").is_err());
        assert!(check_tracked_branches(&["main".into(), "release".into()]).is_ok());
        assert!(check_tracked_branches(&[]).is_ok());
        for bad in ["", "refs/heads/main", "feature/*", "rel?", "a[b]"] {
            assert!(check_tracked_branch(bad).is_err(), "{bad:?} accepted");
        }
        assert!(check_tracked_branches(&["main".into(), "main".into()]).is_err());
    }
}
