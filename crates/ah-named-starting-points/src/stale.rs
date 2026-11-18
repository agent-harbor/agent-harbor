// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Detecting a stale prepared starting point
//! (`specs/Named-Starting-Points.md` § "Definition" → "Staleness").
//!
//! A prepared starting point records a [`PreparationStamp`]: the definition's
//! content digest, the materializer and its version, the commit and path of
//! every closure repository, and the commit of every tracked ref. A current
//! resolution whose stamp differs is **stale**, and [`Freshness::Stale`] names
//! what changed. The workspace source's own commit is deliberately not in the
//! stamp: a commit that touches only files outside the selected repositories
//! does not make a starting point stale. Stale is what triggers preparation
//! (NSP3).
//!
//! The stamps are kept by a [`StampStore`], one JSON file per workspace and
//! name, written atomically (a temporary file renamed over the record).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_domain_types::workspace_starting_point::DescriptorRepository;
use ah_process_output::ReliableOutput;
use serde::{Deserialize, Serialize};

use crate::definition::valid_id;
use crate::resolve::NamedStartingPointResolution;

/// What a preparation was made from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreparationStamp {
    /// The definition's content digest.
    pub definition_digest: String,
    /// `<materializer id>@<version>`.
    pub materializer: String,
    /// Commit and path of every closure repository.
    pub commit_map: BTreeMap<String, DescriptorRepository>,
    /// `<repository>:<branch>` → commit of every tracked ref; a branch the
    /// remote lacks maps to `None`.
    pub tracked_heads: BTreeMap<String, Option<String>>,
}

/// One kind of change between two stamps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum StaleReason {
    /// The definition's content changed.
    Definition,
    /// Another materializer or version.
    Materializer {
        /// Recorded.
        was: String,
        /// Now.
        now: String,
    },
    /// Repositories whose commit or path changed, or that entered or left
    /// the closure.
    Repositories {
        /// Their ids.
        repositories: Vec<String>,
    },
    /// Tracked refs that moved, appeared or disappeared.
    TrackedRefs {
        /// `<repository>:<branch>`.
        refs: Vec<String>,
    },
}

/// Whether a prepared starting point is current.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum Freshness {
    /// Nothing was prepared yet.
    Unprepared,
    /// The recorded preparation matches.
    Current,
    /// It does not; preparation is due.
    Stale {
        /// What changed.
        reasons: Vec<StaleReason>,
    },
}

impl PreparationStamp {
    /// The stamp of `resolution` with the tracked refs' heads `heads`
    /// (`<repository>:<branch>` → commit).
    pub fn of(
        resolution: &NamedStartingPointResolution,
        heads: BTreeMap<String, Option<String>>,
    ) -> Self {
        let materializer = &resolution.descriptor.inputs.materializer;
        Self {
            definition_digest: resolution.definition_digest.clone(),
            materializer: format!("{}@{}", materializer.id, materializer.version),
            commit_map: resolution.descriptor.inputs.commit_map.clone(),
            tracked_heads: heads,
        }
    }

    /// How `self` (the current stamp) differs from `recorded`.
    pub fn compare(&self, recorded: &PreparationStamp) -> Freshness {
        let mut reasons = Vec::new();
        if self.definition_digest != recorded.definition_digest {
            reasons.push(StaleReason::Definition);
        }
        if self.materializer != recorded.materializer {
            reasons.push(StaleReason::Materializer {
                was: recorded.materializer.clone(),
                now: self.materializer.clone(),
            });
        }
        let repositories = changed_keys(&self.commit_map, &recorded.commit_map);
        if !repositories.is_empty() {
            reasons.push(StaleReason::Repositories { repositories });
        }
        let refs = changed_keys(&self.tracked_heads, &recorded.tracked_heads);
        if !refs.is_empty() {
            reasons.push(StaleReason::TrackedRefs { refs });
        }
        if reasons.is_empty() {
            Freshness::Current
        } else {
            Freshness::Stale { reasons }
        }
    }
}

fn changed_keys<V: PartialEq>(a: &BTreeMap<String, V>, b: &BTreeMap<String, V>) -> Vec<String> {
    let mut keys: Vec<String> = a
        .iter()
        .filter(|(key, value)| b.get(*key) != Some(*value))
        .map(|(key, _)| key.clone())
        .chain(b.keys().filter(|key| !a.contains_key(*key)).cloned())
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

/// Reads the head commit of tracked branches.
pub trait TrackedRefHeads {
    /// The commit `branch` of the repository at `url` points at, `None` when
    /// the remote has no such branch.
    fn head(&self, url: &str, branch: &str) -> Result<Option<String>, String>;
}

/// [`TrackedRefHeads`] through `git ls-remote` (no clone, no write). Git runs
/// with no terminal prompt.
#[derive(Clone, Debug, Default)]
pub struct GitLsRemote;

impl TrackedRefHeads for GitLsRemote {
    fn head(&self, url: &str, branch: &str) -> Result<Option<String>, String> {
        if url.starts_with('-') {
            return Err(format!("refusing repository URL {url:?}"));
        }
        // https://git-scm.com/docs/git-ls-remote: `<refs>` are patterns
        // matched against the full ref name, so the full name is passed.
        let reference = format!("refs/heads/{branch}");
        let output = Command::new("git")
            .args(["ls-remote", "--", url, &reference])
            .env("GIT_TERMINAL_PROMPT", "0")
            .reliable_output()
            .map_err(|e| format!("cannot run git ls-remote: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "git ls-remote {url} {reference}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        Ok(text
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .find(|(_, name)| *name == reference)
            .map(|(commit, _)| commit.to_string()))
    }
}

/// The heads of `resolution`'s tracked refs, read with `heads`.
pub fn tracked_heads(
    resolution: &NamedStartingPointResolution,
    heads: &dyn TrackedRefHeads,
) -> Result<BTreeMap<String, Option<String>>, String> {
    let mut out = BTreeMap::new();
    for (repository, branches) in &resolution.tracked_refs {
        let url = resolution
            .repository_urls
            .get(repository)
            .ok_or_else(|| format!("tracked repository {repository} has no URL in the plan"))?;
        for branch in branches {
            out.insert(format!("{repository}:{branch}"), heads.head(url, branch)?);
        }
    }
    Ok(out)
}

/// Durable preparation stamps: `<dir>/<workspace>/<name>.json`.
#[derive(Clone, Debug)]
pub struct StampStore {
    dir: PathBuf,
}

impl StampStore {
    /// A store under `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn path(&self, workspace: &str, name: &str) -> Result<PathBuf, String> {
        // Both are checked identities, so neither can name a path outside
        // the store.
        if !crate::definition::valid_workspace_id(workspace) || !valid_id(name) {
            return Err(format!("invalid stamp key {workspace}/{name}"));
        }
        Ok(self.dir.join(workspace).join(format!("{name}.json")))
    }

    /// Record the stamp of a finished preparation.
    pub fn record(
        &self,
        workspace: &str,
        name: &str,
        stamp: &PreparationStamp,
    ) -> Result<(), String> {
        let path = self.path(workspace, name)?;
        let parent = path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        let text = serde_json::to_vec_pretty(stamp).map_err(|e| e.to_string())?;
        let temporary = parent.join(format!(".{name}.json.{}", std::process::id()));
        std::fs::write(&temporary, text)
            .map_err(|e| format!("cannot write {}: {e}", temporary.display()))?;
        std::fs::rename(&temporary, &path)
            .map_err(|e| format!("cannot publish {}: {e}", path.display()))
    }

    /// The recorded stamp, if any.
    pub fn load(&self, workspace: &str, name: &str) -> Result<Option<PreparationStamp>, String> {
        let path = self.path(workspace, name)?;
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|e| format!("{}: {e}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("cannot read {}: {error}", path.display())),
        }
    }

    /// The freshness of `current` against the recorded stamp.
    pub fn freshness(
        &self,
        workspace: &str,
        name: &str,
        current: &PreparationStamp,
    ) -> Result<Freshness, String> {
        Ok(match self.load(workspace, name)? {
            None => Freshness::Unprepared,
            Some(recorded) => current.compare(&recorded),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(commit: &str, head: &str) -> PreparationStamp {
        PreparationStamp {
            definition_digest: "sha256:d".into(),
            materializer: "plain-git@1".into(),
            commit_map: BTreeMap::from([(
                "app".to_string(),
                DescriptorRepository {
                    commit: commit.into(),
                    path: "app".into(),
                },
            )]),
            tracked_heads: BTreeMap::from([("app:main".to_string(), Some(head.to_string()))]),
        }
    }

    #[test]
    fn compare_names_what_changed() {
        assert_eq!(
            stamp("c1", "h1").compare(&stamp("c1", "h1")),
            Freshness::Current
        );
        assert_eq!(
            stamp("c2", "h1").compare(&stamp("c1", "h1")),
            Freshness::Stale {
                reasons: vec![StaleReason::Repositories {
                    repositories: vec!["app".into()]
                }]
            }
        );
        assert_eq!(
            stamp("c1", "h2").compare(&stamp("c1", "h1")),
            Freshness::Stale {
                reasons: vec![StaleReason::TrackedRefs {
                    refs: vec!["app:main".into()]
                }]
            }
        );
    }

    #[test]
    fn store_round_trips_and_refuses_bad_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = StampStore::new(dir.path());
        let ws = "ws_01JC0000000000000000000000";
        assert_eq!(
            store.freshness(ws, "web", &stamp("c1", "h1")).expect("fresh"),
            Freshness::Unprepared
        );
        store.record(ws, "web", &stamp("c1", "h1")).expect("record");
        assert_eq!(
            store.freshness(ws, "web", &stamp("c1", "h1")).expect("fresh"),
            Freshness::Current
        );
        assert!(store.record("../x", "web", &stamp("c1", "h1")).is_err());
        assert!(store.record(ws, "../web", &stamp("c1", "h1")).is_err());
    }
}
