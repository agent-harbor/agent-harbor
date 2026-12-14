// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What is reported about a loaded workspace file: the commit it was loaded
//! at, the source it was read from, and why it carries its trust tier.
//!
//! `specs/Workspace-Repositories.md` §"Configuration source and precedence":
//! `ah config --explain` and `ah workspace show` report the selected source's
//! repository, revision and path and the workspace file's trust tier, and a
//! loaded workspace file is configured only when its bytes are the content of
//! the enrolled commit of the enrolled source; "an uncommitted edit, another
//! commit, or another file of the enrolled commit is untrusted". The doc
//! comments of `config_core::workspace_file` are the other contract:
//! `SourceRevision::as_str` is "the commit id", a `SourceLocator` is "the
//! repository ... and the file's path inside it", and
//! `WorkspaceFileLayer::trust_reason` says "why `trust_tier` answered as it
//! did".

mod support;

use ah_config_types::policy_floor::ConfigScopeTier;
use config_core::workspace_file::{
    EnrolledSource, LoadedRevision, SourceLocator, SourceRevision, WORKSPACE_FILE_PATH,
    WorkspaceFileLayer,
};
use support::logged;

/// A full SHA-1 commit id.
const SHA1_A: &str = "0123456789abcdef0123456789abcdef01234567";
/// Another full SHA-1 commit id.
const SHA1_B: &str = "89abcdef0123456789abcdef0123456789abcdef";
/// A full SHA-256 commit id.
const SHA256: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

fn revision(raw: &str) -> Result<SourceRevision, String> {
    SourceRevision::parse(raw).map_err(|error| error.to_string())
}

fn locator(repository: &str, path: &str) -> SourceLocator {
    SourceLocator {
        repository: repository.to_string(),
        path: path.to_string(),
    }
}

/// The root checkout's workspace file.
fn root_file() -> SourceLocator {
    locator(".", WORKSPACE_FILE_PATH)
}

/// A workspace-file layer read from `source` at `loaded`, in a workspace whose
/// enrollment (if any) accepted `enrolled`.
fn layer(
    source: SourceLocator,
    loaded: LoadedRevision,
    enrolled: Option<(SourceLocator, SourceRevision)>,
) -> WorkspaceFileLayer {
    WorkspaceFileLayer {
        origin: "test".to_string(),
        locator: source,
        contents: String::new(),
        loaded_revision: loaded,
        enrolled: enrolled.map(|(locator, revision)| EnrolledSource { locator, revision }),
    }
}

/// A full commit id reads back exactly as it was written, as the commit id
/// and as the revision `ah workspace show` prints, for SHA-1 and SHA-256.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Workspace-Repositories.md#configuration-source-and-precedence
#[test]
fn a_full_commit_id_reads_back_as_written() {
    logged("a_full_commit_id_reads_back_as_written", |log| {
        for raw in [SHA1_A, SHA256] {
            let parsed = revision(raw)?;
            // The commit id itself: what an enrollment record stores and what
            // a pinned dedicated source is compared with.
            ensure_eq!(log, parsed.as_str(), raw, "the commit id of {raw}");
            ensure_eq!(log, parsed.to_string(), raw, "the rendered commit id");
            // The `Revision:` line of `ah workspace show` for a file loaded at
            // that commit.
            ensure_eq!(
                log,
                LoadedRevision::Commit(parsed).to_string(),
                raw,
                "the rendered loaded revision"
            );
        }
        Ok(())
    });
}

/// A source renders as `<repository>:<path>`, the notation a pinned source's
/// origin uses without the revision, so two files of one repository (or one
/// path in two repositories) never read alike in a diagnostic.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Workspace-Repositories.md#configuration-source-and-precedence
#[test]
fn a_source_renders_as_its_repository_and_path() {
    logged("a_source_renders_as_its_repository_and_path", |log| {
        ensure_eq!(
            log,
            root_file().to_string(),
            ".:.agents/workspace.toml",
            "the root checkout's workspace file"
        );
        ensure_eq!(
            log,
            locator("workspace-config", "agents/workspace.toml").to_string(),
            "workspace-config:agents/workspace.toml",
            "a dedicated repository's file"
        );
        // Enrollment trusts a revision only together with its source, so a
        // diagnostic must tell another file of the same repository apart.
        ensure!(
            log,
            locator("workspace-config", "agents/workspace.toml").to_string()
                != locator("workspace-config", "agents/other.toml").to_string(),
            "two files of one repository render differently"
        );
        Ok(())
    });
}

/// The trust reason names the cause of the tier: no enrollment, an
/// uncommitted read, another file of the enrolled commit, another commit of
/// the enrolled file, or (the only configured case) the enrolled revision of
/// the enrolled source.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Workspace-Repositories.md#configuration-source-and-precedence
#[test]
fn the_trust_reason_names_why_the_tier_was_given() {
    logged("the_trust_reason_names_why_the_tier_was_given", |log| {
        let enrolled_a = || -> Result<_, String> { Ok(Some((root_file(), revision(SHA1_A)?))) };
        // (situation, layer, expected tier, a phrase the reason must hold)
        let cells = [
            (
                "a commit of a workspace with no enrollment",
                layer(root_file(), LoadedRevision::Commit(revision(SHA1_A)?), None),
                ConfigScopeTier::Untrusted,
                "no enrolled",
            ),
            (
                "an uncommitted read of a workspace with no enrollment",
                layer(root_file(), LoadedRevision::Uncommitted, None),
                ConfigScopeTier::Untrusted,
                "no enrolled",
            ),
            (
                "an uncommitted read of the enrolled file",
                layer(root_file(), LoadedRevision::Uncommitted, enrolled_a()?),
                ConfigScopeTier::Untrusted,
                "not committed",
            ),
            (
                "another file of the enrolled commit",
                layer(
                    locator(".", "other/workspace.toml"),
                    LoadedRevision::Commit(revision(SHA1_A)?),
                    enrolled_a()?,
                ),
                ConfigScopeTier::Untrusted,
                "not the enrolled source",
            ),
            (
                "another commit of the enrolled file",
                layer(
                    root_file(),
                    LoadedRevision::Commit(revision(SHA1_B)?),
                    enrolled_a()?,
                ),
                ConfigScopeTier::Untrusted,
                "not the enrolled revision",
            ),
            (
                "the enrolled commit of the enrolled file",
                layer(
                    root_file(),
                    LoadedRevision::Commit(revision(SHA1_A)?),
                    enrolled_a()?,
                ),
                ConfigScopeTier::Configured,
                "is the enrolled revision",
            ),
        ];
        for (situation, layer, tier, phrase) in &cells {
            let reason = layer.trust_reason();
            log.line(format!("{situation}: {:?} — {reason}", layer.trust_tier()));
            ensure_eq!(log, layer.trust_tier(), *tier, "the tier of {situation}");
            ensure!(
                log,
                reason.contains(phrase),
                "the reason for {situation} ({reason:?}) says {phrase:?}"
            );
            // Only an untrusted answer explains a mismatch: the reason for the
            // configured tier affirms the match and denies nothing.
            ensure_eq!(
                log,
                reason.contains("not ") || reason.contains("no "),
                *tier == ConfigScopeTier::Untrusted,
                "whether the reason for {situation} ({reason:?}) names a mismatch"
            );
        }
        // Each distinct cause reads differently: the reason of one never
        // stands for another.
        let distinct: std::collections::BTreeSet<&str> =
            cells.iter().map(|(_, layer, _, _)| layer.trust_reason()).collect();
        ensure_eq!(
            log,
            distinct.len(),
            5,
            "five causes (no enrollment, uncommitted, other file, other commit, the \
             enrolled revision) give five reasons: {distinct:?}"
        );
        Ok(())
    });
}
