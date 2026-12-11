// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The indexes of a workspace's repositories, queried as one (SI-AREQ4,
//! `specs/Semantic-Index.md` § Workspace Search).
//!
//! Each repository keeps its own index, scanned from its own root. A query
//! fuses the candidates of every index as one list, so the scores are
//! comparable across repositories, and each result names its repository.
//! Which repositories a workspace has is the caller's business (`ah search`
//! asks Reprobuild); this module takes them as a list.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::docset_ingester::DOCSET_ID_PREFIX;
use crate::scanner::{ScannerConfig, scan_documents};
use crate::sqlite_backend::{FusionMethod, FusionWeights, SqliteSemanticIndex};
use crate::{KeywordOnly, QueryOptions, RankedResult, Result, VectorCoverage};

/// A repository of a workspace: its name and the root of its checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repository {
    pub name: String,
    pub root: PathBuf,
}

/// The directory of a workspace's indexes: `<user cache>/agent-harbor/
/// semantic-index`. Outside the checkouts, whose working trees must stay
/// clean for the pre-push gate.
pub fn default_index_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("agent-harbor")
        .join("semantic-index")
}

/// The file name of the index of the checkout at `root` named `name`:
/// `<name>-<hash>.db`, the hash of the checkout's real path, so two
/// checkouts of one repository (sibling workspaces) keep separate indexes
/// and the name stays readable.
pub fn index_file_name(name: &str, root: &Path) -> String {
    let real = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let digest = Sha256::digest(real.to_string_lossy().as_bytes());
    let hash: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    // A repository name is a manifest name; keep it a plain file name.
    let name: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{name}-{hash}.db")
}

/// The scanner configuration of `repository` in a workspace of
/// `repositories`: a file whose real path is inside another of them is
/// that one's document, not this one's ([`crate::scanner`]).
pub fn scanner_config(repository: &Repository, repositories: &[Repository]) -> ScannerConfig {
    let mut config = ScannerConfig::new(&repository.root);
    config.other_repositories = repositories
        .iter()
        .filter(|other| other.root != repository.root)
        .map(|other| other.root.clone())
        .collect();
    config
}

/// What [`reindex_documents`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReindexSummary {
    /// Documents the scan found.
    pub documents: usize,
    /// Of those, documents whose content or chunking changed.
    pub changed: usize,
    /// Documents removed because their files are gone.
    pub removed: usize,
}

/// Bring `index` up to date with the documents `config` scans (Incremental
/// Updates, steps 2 to 4): re-index each whose content or chunking changed
/// and remove each whose file is gone. Docset entries are not files of the
/// scan and are kept. Vectors are [`SqliteSemanticIndex::refresh_embeddings`]'s.
///
/// # Errors
///
/// The index cannot be read or written.
pub async fn reindex_documents(
    index: &SqliteSemanticIndex,
    config: &ScannerConfig,
) -> Result<ReindexSummary> {
    use crate::SemanticIndex as _;
    let docs = scan_documents(config);
    let mut changed = 0;
    for doc in &docs {
        changed += usize::from(index.update(&doc.meta, &doc.content).await?);
    }
    let present: HashSet<&str> = docs.iter().map(|d| d.meta.id.as_str()).collect();
    let mut removed = 0;
    for id in index.document_ids()? {
        if !present.contains(id.as_str()) && !id.starts_with(DOCSET_ID_PREFIX) {
            index.remove(&id).await?;
            removed += 1;
        }
    }
    Ok(ReindexSummary {
        documents: docs.len(),
        changed,
        removed,
    })
}

/// A result of a workspace query: a [`RankedResult`] and the repository it
/// is in. Its JSON is the result's, with a `repository` field.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceResult {
    pub repository: String,
    #[serde(flatten)]
    pub result: RankedResult,
}

impl WorkspaceResult {
    /// `<repository>: <path>#<anchor>`.
    pub fn location(&self) -> String {
        format!("{}: {}", self.repository, self.result.location())
    }
}

/// Why a repository's index could not rank by vectors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepositoryKeywordOnly {
    pub repository: String,
    #[serde(flatten)]
    pub reason: KeywordOnly,
}

impl std::fmt::Display for RepositoryKeywordOnly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (in {})", self.reason, self.repository)
    }
}

/// A workspace query's results, and how they were ranked.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkspaceReport {
    pub results: Vec<WorkspaceResult>,
    /// Each repository that could not rank by vectors although they were
    /// asked for; when there is one, every repository ranked by keywords.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keyword_only: Vec<RepositoryKeywordOnly>,
    /// The vectors of the configured model, summed over the repositories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vectors: Option<VectorCoverage>,
}

/// The indexes of a workspace's repositories, each under its repository's
/// name, queried as one.
pub struct WorkspaceIndex {
    members: Vec<(String, SqliteSemanticIndex)>,
    weights: FusionWeights,
    method: FusionMethod,
}

impl WorkspaceIndex {
    /// The workspace of `members`, fused with `weights` by `method`. Every
    /// member should share one provider
    /// ([`SqliteSemanticIndex::with_shared_embeddings`]), so the query is
    /// embedded once.
    pub fn new(
        members: Vec<(String, SqliteSemanticIndex)>,
        weights: FusionWeights,
        method: FusionMethod,
    ) -> Self {
        Self {
            members,
            weights,
            method,
        }
    }

    /// The members, in the order they were given.
    pub fn members(&self) -> &[(String, SqliteSemanticIndex)] {
        &self.members
    }

    /// Rank `text` over every member that has chunks. A member with none,
    /// such as a repository without specs, has nothing to rank and no say in
    /// whether vectors rank.
    ///
    /// # Errors
    ///
    /// An index cannot be read.
    pub fn query_with_report(&self, text: &str, options: &QueryOptions) -> Result<WorkspaceReport> {
        let mut ranked = vec![];
        for (name, index) in &self.members {
            if !index.is_empty()? {
                ranked.push((name.as_str(), index));
            }
        }
        let indexes: Vec<&SqliteSemanticIndex> = ranked.iter().map(|(_, index)| *index).collect();
        let ranking =
            SqliteSemanticIndex::rank_many(&indexes, text, options, self.weights, self.method)?;
        let name = |i: usize| ranked[i].0.to_string();
        Ok(WorkspaceReport {
            results: ranking
                .results
                .into_iter()
                .map(|(i, result)| WorkspaceResult {
                    repository: name(i),
                    result,
                })
                .collect(),
            keyword_only: ranking
                .keyword_only
                .into_iter()
                .map(|(i, reason)| RepositoryKeywordOnly {
                    repository: name(i),
                    reason,
                })
                .collect(),
            vectors: sum_coverage(ranking.vectors.into_iter().map(|(_, coverage)| coverage)),
        })
    }
}

/// The coverage of several indexes of one provider as one: the counts
/// summed, the first refusal's reason.
fn sum_coverage(coverages: impl IntoIterator<Item = VectorCoverage>) -> Option<VectorCoverage> {
    coverages.into_iter().reduce(|mut total, coverage| {
        total.embedded += coverage.embedded;
        total.chunks += coverage.chunks;
        total.rejected += coverage.rejected;
        total.rejection = total.rejection.or(coverage.rejection);
        total
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_file_names_differ_per_checkout_and_stay_plain() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let name_a = index_file_name("agent-harbor", a.path());
        assert!(name_a.starts_with("agent-harbor-") && name_a.ends_with(".db"));
        assert_ne!(name_a, index_file_name("agent-harbor", b.path()));
        assert_eq!(name_a, index_file_name("agent-harbor", a.path()));
        assert!(index_file_name("../x/y", a.path()).starts_with("___x_y-"));
    }

    #[test]
    fn coverage_is_summed_over_repositories() {
        let coverage = |embedded, chunks, rejected, rejection: Option<&str>| VectorCoverage {
            model: "m".into(),
            embedded,
            chunks,
            rejected,
            rejection: rejection.map(String::from),
        };
        let total =
            sum_coverage([coverage(3, 4, 0, None), coverage(5, 7, 2, Some("too long"))]).unwrap();
        assert_eq!((total.embedded, total.chunks, total.rejected), (8, 11, 2));
        assert_eq!(total.rejection.as_deref(), Some("too long"));
        assert!(sum_coverage([]).is_none());
    }
}
