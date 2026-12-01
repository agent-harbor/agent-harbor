// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Patch bundles: how a cloud session hands over a change to a repository it
//! could not push (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Patch
//! bundles (CLD-AREQ8)").
//!
//! A bundle is a file beside the session's issue, in the repository the
//! session can push, named `<issue stem>.<repo>.patch` or
//! `<issue stem>.<repo>-<variant>.patch`, and holding the output of
//! `git format-patch --stdout --base=<base> <base>..HEAD`
//! (<https://git-scm.com/docs/git-format-patch>): an mbox of one or more
//! commits, each opened by a `From <commit> Mon Sep 17 00:00:00 2001` line,
//! with an optional `base-commit: <sha>` trailer. That is the form the
//! manual run of November 2026 used, landed by fleet sessions with `git am`.
//!
//! This module only reads names and contents; `ah cloud land` applies the
//! bundle with `git am --3way` (crate `ah-cli`, `cloud::land`).

/// The largest bundle `land` reads, in bytes.
pub const MAX_BUNDLE_BYTES: usize = 16 * 1024 * 1024;

/// The fixed date `git format-patch` writes on every `From ` separator line
/// (<https://git-scm.com/docs/git-format-patch#_discussion>).
const MBOX_MAGIC_DATE: &str = " Mon Sep 17 00:00:00 2001";

/// A bundle file name taken apart: `<stem>.<target>.patch`, where `target`
/// is `<repo>` or `<repo>-<variant>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleName {
    /// The issue stem (the issue's file name without `.md`).
    pub stem: String,
    /// `<repo>` or `<repo>-<variant>`; [`Self::variant_for`] splits it once
    /// the repository is known, because repository names and variants both
    /// contain hyphens (`io-mon-option-a`).
    pub target: String,
}

impl BundleName {
    /// The parts of `file_name` (a file name, not a path), or `None` when it
    /// is not `<stem>.<target>.patch` with both parts non-empty.
    pub fn parse(file_name: &str) -> Option<Self> {
        let base = file_name.strip_suffix(".patch")?;
        let (stem, target) = base.rsplit_once('.')?;
        if stem.is_empty() || target.is_empty() || file_name.contains('/') {
            return None;
        }
        Some(Self {
            stem: stem.to_string(),
            target: target.to_string(),
        })
    }

    /// Whether the bundle targets the repository named `repo`: `Some(None)`
    /// for `<stem>.<repo>.patch`, `Some(Some(variant))` for
    /// `<stem>.<repo>-<variant>.patch`, `None` for another repository.
    ///
    /// Names and variants both contain hyphens, so `x.io-mon.patch` targets
    /// `io-mon` and also reads as `io` with the variant `mon`. The name is
    /// a guard against landing a bundle in the wrong repository, checked
    /// against the one repository being landed in, not a way to find it.
    pub fn variant_for(&self, repo: &str) -> Option<Option<String>> {
        if repo.is_empty() {
            return None;
        }
        if self.target == repo {
            return Some(None);
        }
        let variant = self.target.strip_prefix(repo)?.strip_prefix('-')?;
        (!variant.is_empty()).then(|| Some(variant.to_string()))
    }
}

/// The bundle path for `repo` beside the issue at `issue_path`
/// (`issues/x.md` gives `issues/x.<repo>.patch`). `None` when the issue path
/// is not a relative `….md` path inside its repository.
pub fn bundle_path_for(issue_path: &str, repo: &str) -> Option<String> {
    if !is_relative_repo_path(issue_path) || repo.is_empty() || repo.contains(['/', '.']) {
        return None;
    }
    let stem = issue_path.strip_suffix(".md")?;
    let name = stem.rsplit('/').next()?;
    (!name.is_empty()).then(|| format!("{stem}.{repo}.patch"))
}

/// Whether `path` is a relative path that stays inside a repository: not
/// empty, not absolute, no `..`, `.` or empty component, no leading `-`, no
/// backslash or control character.
pub fn is_relative_repo_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.starts_with('-')
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
}

/// One commit of a bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundlePatch {
    /// The commit id on the `From ` line (the session's commit).
    pub commit: String,
    /// The `Subject:` line, without the `[PATCH n/m]` prefix; empty when absent.
    pub subject: String,
}

/// A bundle's contents, as far as `land` needs them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchBundle {
    /// The commits, in order.
    pub patches: Vec<BundlePatch>,
    /// The `base-commit:` trailer, when `--base` was given.
    pub base_commit: Option<String>,
}

/// Why a bundle is refused (`invalid_bundle`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BundleError {
    /// More than [`MAX_BUNDLE_BYTES`].
    #[error("the bundle is larger than {MAX_BUNDLE_BYTES} bytes")]
    TooLarge,
    /// No `From <commit> Mon Sep 17 00:00:00 2001` line opens it.
    #[error(
        "the bundle is not git format-patch output (it does not start with a `From <commit>` line)"
    )]
    NotFormatPatch,
}

/// Reads a bundle's commits and base. The bundle must start with a
/// `format-patch` separator line; its contents need not be UTF-8 (a patch
/// carries file contents as they are).
pub fn parse_bundle(bytes: &[u8]) -> Result<PatchBundle, BundleError> {
    if bytes.len() > MAX_BUNDLE_BYTES {
        return Err(BundleError::TooLarge);
    }
    let mut patches: Vec<BundlePatch> = Vec::new();
    let mut base_commit = None;
    let mut in_header = false;
    for (index, raw) in bytes.split(|b| *b == b'\n').enumerate() {
        let line = String::from_utf8_lossy(raw);
        let line = line.trim_end_matches('\r');
        if let Some(commit) = separator_commit(line) {
            patches.push(BundlePatch {
                commit,
                subject: String::new(),
            });
            in_header = true;
            continue;
        }
        if index == 0 {
            return Err(BundleError::NotFormatPatch);
        }
        if in_header {
            if line.is_empty() {
                in_header = false;
            } else if let Some(subject) = line.strip_prefix("Subject: ") {
                if let Some(patch) = patches.last_mut() {
                    patch.subject = strip_patch_prefix(subject).to_string();
                }
            }
            continue;
        }
        if let Some(sha) = line.strip_prefix("base-commit: ") {
            let sha = sha.trim();
            if is_object_id(sha) {
                base_commit = Some(sha.to_string());
            }
        }
    }
    if patches.is_empty() {
        return Err(BundleError::NotFormatPatch);
    }
    Ok(PatchBundle {
        patches,
        base_commit,
    })
}

/// The commit of a `From <commit> Mon Sep 17 00:00:00 2001` line.
fn separator_commit(line: &str) -> Option<String> {
    let rest = line.strip_prefix("From ")?;
    let commit = rest.strip_suffix(MBOX_MAGIC_DATE)?;
    is_object_id(commit).then(|| commit.to_string())
}

/// A SHA-1 or SHA-256 object id in lower-case hex.
fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn strip_patch_prefix(subject: &str) -> &str {
    match subject.find(']') {
        Some(end) if subject.starts_with("[PATCH") => subject[end + 1..].trim_start(),
        _ => subject,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const C1: &str = "147b054d0c42f9013db4f2689c12ff28f6908673";
    const C2: &str = "2c1b67202ffa55ad312cd7bfa0b8ecb2f2667899";

    fn two_patch_bundle(base: Option<&str>) -> String {
        let mut text = format!(
            "From {C1} Mon Sep 17 00:00:00 2001\nFrom: Claude <noreply@anthropic.com>\n\
             Date: Mon, 16 Nov 2026 22:25:35 +0000\nSubject: [PATCH 1/2] engine: withhold a record\n\n\
             body\n---\n a.nim | 1 +\n\ndiff --git a/a.nim b/a.nim\n+x\n-- \n2.43.0\n\n\
             From {C2} Mon Sep 17 00:00:00 2001\nFrom: Claude <noreply@anthropic.com>\n\
             Subject: [PATCH 2/2] engine: refuse to serve\n\nbody\n---\n"
        );
        if let Some(base) = base {
            text.push_str(&format!("\nbase-commit: {base}\n"));
        }
        text.push_str("-- \n2.43.0\n");
        text
    }

    #[test]
    fn a_format_patch_mbox_gives_its_commits_and_base() {
        let bundle = parse_bundle(two_patch_bundle(Some(C2)).as_bytes()).unwrap();
        assert_eq!(bundle.patches.len(), 2);
        assert_eq!(bundle.patches[0].commit, C1);
        assert_eq!(bundle.patches[0].subject, "engine: withhold a record");
        assert_eq!(bundle.patches[1].subject, "engine: refuse to serve");
        assert_eq!(bundle.base_commit.as_deref(), Some(C2));
        let no_base = parse_bundle(two_patch_bundle(None).as_bytes()).unwrap();
        assert_eq!(
            no_base.base_commit, None,
            "the manual run's bundles had none"
        );
        let mut latin1 = two_patch_bundle(None).into_bytes();
        latin1.extend_from_slice(b"+caf\xe9\n");
        assert!(
            parse_bundle(&latin1).is_ok(),
            "file contents need not be UTF-8"
        );
    }

    #[test]
    fn anything_else_is_refused() {
        assert_eq!(parse_bundle(b""), Err(BundleError::NotFormatPatch));
        assert_eq!(
            parse_bundle(b"diff --git a/x b/x\n+1\n"),
            Err(BundleError::NotFormatPatch)
        );
        assert_eq!(
            parse_bundle(format!("\nFrom {C1} Mon Sep 17 00:00:00 2001\n").as_bytes()),
            Err(BundleError::NotFormatPatch),
            "the separator opens the file"
        );
        let big = vec![b'x'; MAX_BUNDLE_BYTES + 1];
        assert_eq!(parse_bundle(&big), Err(BundleError::TooLarge));
    }

    #[test]
    fn names_carry_the_target_repository_and_variant() {
        let plain = BundleName::parse("2026-11-12-host-apply-lock.reprobuild.patch").unwrap();
        assert_eq!(plain.stem, "2026-11-12-host-apply-lock");
        assert_eq!(plain.variant_for("reprobuild"), Some(None));
        assert_eq!(plain.variant_for("reprobuild-cmake"), None);
        assert_eq!(plain.variant_for("io-mon"), None);
        let variant = BundleName::parse("2026-11-12-io-mon-es.io-mon-option-a.patch").unwrap();
        assert_eq!(
            variant.variant_for("io-mon"),
            Some(Some("option-a".to_string()))
        );
        assert_eq!(
            variant.variant_for("i"),
            None,
            "a prefix must end at a hyphen"
        );
        let hyphenated = BundleName::parse("x.nim-stackable-hooks.patch").unwrap();
        assert_eq!(hyphenated.variant_for("nim-stackable-hooks"), Some(None));
        assert_eq!(
            hyphenated.variant_for("nim"),
            Some(Some("stackable-hooks".to_string()))
        );
        for bad in ["x.patch", ".r.patch", "x..patch", "x.r.diff", "a/x.r.patch"] {
            assert_eq!(BundleName::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn bundle_paths_sit_beside_the_issue() {
        assert_eq!(
            bundle_path_for("issues/2026-11-12-x.md", "reprobuild").as_deref(),
            Some("issues/2026-11-12-x.reprobuild.patch")
        );
        assert_eq!(
            bundle_path_for("x.md", "io-mon").as_deref(),
            Some("x.io-mon.patch")
        );
        for (issue, repo) in [
            ("/abs/x.md", "r"),
            ("../x.md", "r"),
            ("issues/x.txt", "r"),
            ("issues/.md", "r"),
            ("issues/x.md", "a/b"),
            ("issues/x.md", ""),
        ] {
            assert_eq!(bundle_path_for(issue, repo), None, "{issue} {repo}");
        }
        assert!(is_relative_repo_path("issues/x.r.patch"));
        assert!(!is_relative_repo_path("issues/../x"));
        assert!(!is_relative_repo_path("-x"));
    }
}
