// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The plain Git adapter's membership file.
//!
//! A TOML file in the workspace source repository (by default
//! `.agents/projects.toml`) lists the repositories with their paths, URLs and
//! refs, and the projects that group them:
//!
//! ```toml
//! [repositories.shared]
//! path = "libs/shared"
//! url = "https://example.invalid/shared.git"
//! ref = "main"                 # branch, tag or commit; default HEAD
//! track = ["main", "release"]  # branches the workspace event feed follows
//!
//! [repositories.frontend]
//! path = "frontend"
//! url = "https://example.invalid/frontend.git"
//! depends-on = ["shared"]
//! credential = "github-org"    # a credential reference, never a secret
//!
//! [repositories.frontend.path-inputs]  # a monorepo's build inputs by path
//! "apps/web" = ["libs/ui"]     # selecting apps/web also needs libs/ui
//!
//! [repositories.frontend.llm-policy]
//! classification = "proprietary"
//! allowed-accounts = ["company-a-work"]
//!
//! [projects.web]
//! description = "The web front end"
//! repositories = ["frontend"]
//! ```
//!
//! There are no build hooks: an unknown key anywhere is an error, so a file
//! that tries to declare one is refused rather than half-honoured.

use crate::git::redact_userinfo;
use ah_project_materializer::track::check_tracked_branches;
use ah_project_materializer::validate::classify_path;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The default membership file path in the source repository.
pub const DEFAULT_MEMBERSHIP_PATH: &str = ".agents/projects.toml";

/// The membership file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Membership {
    /// Repositories by ID.
    #[serde(default)]
    pub repositories: BTreeMap<String, RepositoryEntry>,
    /// Projects by name.
    #[serde(default)]
    pub projects: BTreeMap<String, ProjectEntry>,
}

/// One repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct RepositoryEntry {
    /// Path relative to the workspace root.
    pub path: String,
    /// Where to fetch it from.
    pub url: String,
    /// Branch, tag or commit (default `HEAD`).
    #[serde(rename = "ref", default = "default_ref")]
    pub git_ref: String,
    /// Repositories it needs beside it.
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Credential reference for fetching it.
    #[serde(default)]
    pub credential: Option<String>,
    /// The branches the workspace event feed follows
    /// (`specs/Workspace-Repositories.md` §"Tracked branches"). `None` (the
    /// key is absent) follows the default that `resolve` derives from `ref`
    /// ([`crate::default_track`]); `Some([])` follows nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<Vec<String>>,
    /// The repository's LLM provider/account policy and routing attributes
    /// (`[repositories.<id>.llm-policy]`; `specs/Workspace-Repositories.md`
    /// §"Per-repository LLM provider and account restrictions"). The membership
    /// file is read from the enrolled workspace source at the accepted revision,
    /// so this is a **trusted** layer: its `classification` / `organization` /
    /// `tags` select routing rules, which the repository's own in-tree
    /// `.agents/config.toml` may not do.
    #[serde(
        default,
        rename = "llm-policy",
        skip_serializing_if = "Option::is_none"
    )]
    pub llm_policy: Option<ah_config_types::repo::RepoLlmPolicyConfig>,
    /// The build inputs of a monorepo's paths (`[repositories.<id>.path-inputs]`):
    /// a directory of the repository → the other directories it needs to
    /// build. A path-prefix selection's `plan` reports, for its prefixes, the
    /// inputs of every declared directory that contains a prefix or lies
    /// below one, transitively (`specs/Workspace-Repositories.md`
    /// § "Path-prefix selections"). Keys and values are paths inside the
    /// repository; whether they exist is checked when a selection is planned.
    #[serde(
        default,
        rename = "path-inputs",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub path_inputs: BTreeMap<String, Vec<String>>,
}

fn default_ref() -> String {
    "HEAD".to_string()
}

/// One project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectEntry {
    /// Human description.
    #[serde(default)]
    pub description: Option<String>,
    /// Member repositories.
    pub repositories: Vec<String>,
}

impl Membership {
    /// Parse and check a membership file.
    pub fn parse(text: &str) -> Result<Self, String> {
        // A TOML error quotes the offending line, which may be a `url` with
        // user information (#664).
        let membership: Membership =
            toml::from_str(text).map_err(|e| redact_userinfo(&e.to_string(), &[]))?;
        membership.check()?;
        Ok(membership)
    }

    /// Internal consistency: valid IDs and paths, every reference defined.
    ///
    /// An error quotes what it refuses, which may be a repository URL, or a
    /// URL written where an ID belongs: none carries user information
    /// (#664).
    pub fn check(&self) -> Result<(), String> {
        self.check_entries().map_err(|error| {
            let urls: Vec<&str> =
                self.repositories.values().map(|repo| repo.url.as_str()).collect();
            redact_userinfo(&error, &urls)
        })
    }

    fn check_entries(&self) -> Result<(), String> {
        for (id, repo) in &self.repositories {
            if !valid_id(id) {
                return Err(format!(
                    "repository ID {id:?} must be letters, digits, '.', '_' or '-'"
                ));
            }
            if let Err((class, why)) = classify_path(&repo.path) {
                return Err(format!(
                    "repository {id} has path {:?} ({class}: {why})",
                    repo.path
                ));
            }
            if repo.url.trim().is_empty() || repo.url.starts_with('-') {
                return Err(format!("repository {id} has an invalid url {:?}", repo.url));
            }
            if repo.git_ref.trim().is_empty() || repo.git_ref.starts_with('-') {
                return Err(format!(
                    "repository {id} has an invalid ref {:?}",
                    repo.git_ref
                ));
            }
            if let Some(track) = &repo.track {
                check_tracked_branches(track).map_err(|e| format!("repository {id}: {e}"))?;
            }
            for (path, inputs) in &repo.path_inputs {
                for checked in std::iter::once(path).chain(inputs) {
                    let normalized = checked.strip_suffix('/').unwrap_or(checked);
                    if let Err((class, why)) = classify_path(normalized) {
                        return Err(format!(
                            "repository {id} declares path input {checked:?} ({class}: {why})"
                        ));
                    }
                }
            }
            for dependency in &repo.depends_on {
                if !self.repositories.contains_key(dependency) {
                    return Err(format!(
                        "repository {id} depends on undefined repository {dependency}"
                    ));
                }
            }
        }
        for (name, project) in &self.projects {
            for member in &project.repositories {
                if !self.repositories.contains_key(member) {
                    return Err(format!(
                        "project {name} lists undefined repository {member}"
                    ));
                }
            }
        }
        Ok(())
    }
}

fn valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && id.len() <= 128
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A build hook (an unknown key) is refused, not ignored.
    #[test]
    fn unknown_keys_such_as_build_hooks_are_refused() {
        let text = "[repositories.a]\npath = \"a\"\nurl = \"u\"\nbuild = \"make\"\n";
        assert!(Membership::parse(text).is_err());
        let text = "[repositories.a]\npath = \"a\"\nurl = \"u\"\n";
        assert!(Membership::parse(text).is_ok());
    }

    /// NSP6: `path-inputs` is parsed, and a path outside the repository in
    /// it is refused.
    #[test]
    fn path_inputs_are_parsed_and_checked() {
        let text = "[repositories.m]\npath = \"m\"\nurl = \"u\"\n\
                    [repositories.m.path-inputs]\n\"apps/web\" = [\"libs/ui\"]\n";
        let membership = Membership::parse(text).expect("parses");
        assert_eq!(
            membership.repositories["m"].path_inputs["apps/web"],
            vec!["libs/ui".to_string()]
        );
        for bad in ["../x", "/abs", "a/.git/b", ""] {
            let text = format!(
                "[repositories.m]\npath = \"m\"\nurl = \"u\"\n\
                 [repositories.m.path-inputs]\n\"apps/web\" = [\"{bad}\"]\n"
            );
            assert!(Membership::parse(&text).is_err(), "{bad:?} accepted");
        }
    }

    /// RAR2: a repository entry carries its LLM policy table, and a misspelled
    /// key inside it is refused like any other unknown key.
    #[test]
    fn repository_llm_policy_is_parsed_and_unknown_keys_refused() {
        let text = "[repositories.a]\npath = \"a\"\nurl = \"u\"\n\
                    [repositories.a.llm-policy]\nclassification = \"personal\"\n\
                    allowed-accounts = [\"personal-1\"]\n";
        let membership = Membership::parse(text).expect("parses");
        let policy = membership.repositories["a"].llm_policy.clone().expect("policy");
        assert_eq!(policy.classification.as_deref(), Some("personal"));
        assert_eq!(
            policy.allowed_accounts,
            Some(vec!["personal-1".to_string()])
        );
        let bad = "[repositories.a]\npath = \"a\"\nurl = \"u\"\n\
                   [repositories.a.llm-policy]\nallowed-acounts = [\"x\"]\n";
        assert!(Membership::parse(bad).is_err());
    }

    /// References and paths are checked.
    #[test]
    fn dangling_references_and_unsafe_paths_are_refused() {
        for text in [
            "[repositories.a]\npath = \"a\"\nurl = \"u\"\ndepends-on = [\"b\"]\n",
            "[projects.p]\nrepositories = [\"a\"]\n",
            "[repositories.a]\npath = \"../a\"\nurl = \"u\"\n",
            "[repositories.a]\npath = \"/a\"\nurl = \"u\"\n",
            "[repositories.a]\npath = \"a\"\nurl = \"u\"\nref = \"--upload-pack=x\"\n",
        ] {
            assert!(Membership::parse(text).is_err(), "{text}");
        }
    }
}
