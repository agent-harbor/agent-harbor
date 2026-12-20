// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What build of `llm-api-proxy` is running: the package version and the
//! source commit, for `llm-api-proxy --version` and the `build` object of the
//! `serve-remote` status document (`specs/Remote-LLM-Proxy.md`
//! § Observability: the admin surface).
//!
//! The commit comes from the build-time `GIT_SHA` / `GIT_DIRTY` variables,
//! the mechanism `ah --version` already reads (`crates/ah-cli/src/version.rs`).
//! A build that sets neither reports the commit `unknown`: a plain
//! `cargo build`, and the Nix packages, which by the operator's decision of
//! 2026-11-04 set neither (every fleet build bumps the version instead;
//! `issues/2026-11-04-a-release-build-embeds-no-commit-so-a-hub-cannot-tell-fleet-pins-apart.org`).
//! The `ah_build_info` series reads its own input, `AH_BUILD_SOURCE_REVISION`
//! (`ah_domain_types::build_info_version`), which only the Nix dev outputs set;
//! the packaged `llm-api-proxy` builds embed no commit there either.
//! No git command runs at build time
//! (the reason is in `crates/ah-cli/build.rs`): a commit or a checkout never
//! forces a rebuild, and a dirty tree is never reported as its commit.

use serde::Serialize;

/// The package version (`CARGO_PKG_VERSION`, the workspace version).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The `GIT_SHA` the build was given; empty when none.
const GIT_SHA: &str = match option_env!("GIT_SHA") {
    Some(sha) => sha,
    None => "",
};

/// The `GIT_DIRTY` the build was given (`true` for an uncommitted tree).
const GIT_DIRTY: &str = match option_env!("GIT_DIRTY") {
    Some(dirty) => dirty,
    None => "false",
};

/// The commit spelling for `sha` and `dirty`: `unknown` without a commit,
/// `<sha>-dirty` for an uncommitted tree, else `<sha>`.
fn commit_of(sha: &str, dirty: &str) -> String {
    let sha = sha.trim();
    if sha.is_empty() {
        "unknown".to_string()
    } else if dirty.trim() == "true" {
        format!("{sha}-dirty")
    } else {
        sha.to_string()
    }
}

/// This build's version and source commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BuildInfo {
    /// The package version.
    pub version: &'static str,
    /// The source commit (a short hash, `-dirty` for an uncommitted tree),
    /// or `unknown` when the build was given none.
    pub commit: String,
}

impl BuildInfo {
    /// The running binary's build.
    pub fn current() -> Self {
        Self {
            version: VERSION,
            commit: commit_of(GIT_SHA, GIT_DIRTY),
        }
    }

    /// The `--version` text after the program name:
    /// `<version> (commit <commit>)`.
    pub fn version_line(&self) -> String {
        format!("{} (commit {})", self.version, self.commit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_commit_is_unknown_without_a_sha_and_marked_when_dirty() {
        assert_eq!(commit_of("", "false"), "unknown");
        assert_eq!(commit_of("  ", "true"), "unknown");
        assert_eq!(commit_of("abc1234", "false"), "abc1234");
        assert_eq!(commit_of("abc1234", "true"), "abc1234-dirty");
        let build = BuildInfo {
            version: "1.2.3",
            commit: "abc1234".to_string(),
        };
        assert_eq!(build.version_line(), "1.2.3 (commit abc1234)");
        assert_eq!(BuildInfo::current().version, env!("CARGO_PKG_VERSION"));
        assert!(!BuildInfo::current().commit.is_empty());
    }
}
