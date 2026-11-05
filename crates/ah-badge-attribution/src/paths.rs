// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Path classification for the badge counters
//! (`specs/Public-Telemetry-Badges.md` § "Recorded `.ahr` Event Payloads").
//!
//! The spec draws two documentation sets, and they differ on purpose:
//!
//! - a commit's `doc_lines_delta` counts `*.md`, `*.org`, `*.rst`, `docs/**`
//!   and `specs/**` ([`is_commit_doc_path`]);
//! - an inventory sample's `tracked_doc_loc` counts `docs/`, `specs/`,
//!   `milestones/`, `*.md` and `*.org` ([`INVENTORY_DOC_PATHSPECS`]).
//!
//! All paths are repository-relative with `/` separators, as Git prints them.

/// Whether a changed path counts toward a commit's `doc_lines_delta`.
pub fn is_commit_doc_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.starts_with("docs/")
        || lower.starts_with("specs/")
        || [".md", ".org", ".rst"].iter().any(|ext| lower.ends_with(ext))
}

/// Git pathspecs (glob magic, <https://git-scm.com/docs/gitglossary#Documentation/gitglossary.txt-aiddefpathspecapathspec>)
/// selecting an inventory's documentation lines.
pub const INVENTORY_DOC_PATHSPECS: &[&str] = &[
    ":(glob)docs/**",
    ":(glob)specs/**",
    ":(glob)milestones/**",
    ":(glob)**/*.md",
    ":(glob)**/*.org",
];

/// Git pathspecs excluding vendored and third-party trees from every
/// inventory count: the badge measures the code a user's sessions maintain,
/// not the dependencies checked in beside it.
pub const VENDORED_EXCLUDE_PATHSPECS: &[&str] = &[
    ":(exclude,glob)**/vendor/**",
    ":(exclude,glob)**/third_party/**",
    ":(exclude,glob)**/third-party/**",
    ":(exclude,glob)**/node_modules/**",
    ":(exclude,glob)**/.yarn/**",
];

/// The inventory's documentation pathspecs turned into exclusions, so code
/// lines never include documentation lines.
pub fn inventory_doc_exclusions() -> Vec<String> {
    INVENTORY_DOC_PATHSPECS
        .iter()
        .map(|spec| spec.replacen(":(glob)", ":(exclude,glob)", 1))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_doc_paths_follow_the_spec_set() {
        for path in [
            "README.md",
            "docs/guide.txt",
            "specs/A.md",
            "notes/x.org",
            "a/b.RST",
        ] {
            assert!(is_commit_doc_path(path), "{path}");
        }
        for path in [
            "src/main.rs",
            "milestones/plan.txt",
            "mydocs/x.txt",
            "src/docs/x.rs",
        ] {
            assert!(!is_commit_doc_path(path), "{path}");
        }
    }

    #[test]
    fn doc_exclusions_mirror_the_doc_pathspecs() {
        let exclusions = inventory_doc_exclusions();
        assert_eq!(exclusions.len(), INVENTORY_DOC_PATHSPECS.len());
        assert!(exclusions.iter().all(|spec| spec.starts_with(":(exclude,glob)")));
    }
}
