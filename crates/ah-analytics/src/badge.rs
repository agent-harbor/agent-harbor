// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public-telemetry-badge derivations: session-attributed Git throughput and
//! deep research (`specs/Public-Telemetry-Badges.md` § "Analytics Store &
//! Rollup Extensions").
//!
//! Two [`Derivation`]s on the generic processor, registered like any other:
//!
//! - [`GitThroughputDerivation`] turns `SessionGitCommitAttributed`,
//!   `SessionPullRequestAttributed` and `SessionRepoInventorySample` events
//!   into [`Metric::SessionCommits`], [`Metric::LinesAdded`],
//!   [`Metric::LinesRemoved`], [`Metric::SessionPullRequests`] counters and
//!   [`Metric::WorkspaceInventory`] samples;
//! - [`DeepResearchDerivation`] turns `SessionDeepResearchCompleted` into
//!   [`Metric::DeepResearchBriefs`] counters.
//!
//! **Only attributed work counts.** An event is counted only when it is
//! attributed to the session being replayed (its `session_id` is the
//! session's) and its identities are well-formed blinded digests and object
//! ids. Anything else — a commit recorded for another session, a frame
//! carrying a raw repository name where a fingerprint belongs — is ignored,
//! never counted. Commits outside Agent Harbor sessions never become events
//! at all (`crates/ah-badge-attribution`); this is the reader's half of the
//! same invariant.
//!
//! **Session-tier deduplication.** One session may record the same commit
//! twice — once when its command-trace observer saw `git commit` create it,
//! again from the `start..end` range at finalization — and the same request
//! once per CLI invocation. Commits dedup on `(repo_fingerprint,
//! commit_sha)`, requests on `(repo_fingerprint, forge_kind, pr_number,
//! state)`, briefs on `brief_id`. Cross-session deduplication (rebases,
//! cherry-picks) is the per-user ledger's job, not this one's: [`ledger_observations`]
//! hands the same validated commits and requests to it
//! (`ah_local_db::BadgeLedgerStore`), and [`crate::user_rollup`] counts the
//! ledger.

use crate::processor::{Derivation, SessionContext};
use crate::store::{AnalyticsStore, Metric, SamplePoint, Scope};
use ah_domain_types::telemetry_badge::{
    BadgeCommitObservation, BadgePullRequestAction, BadgePullRequestObservation,
};
use ah_rest_api_contract::{
    BadgePullRequestState, SessionEvent, SessionGitCommitAttributedEvent,
    SessionPullRequestAttributedEvent,
};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

/// Whether `bytes` is 64 lowercase hex characters (a blinded fingerprint).
fn is_fingerprint(bytes: &[u8]) -> bool {
    bytes.len() == 64 && is_lower_hex(bytes)
}

/// Whether `bytes` is a 40- or 64-character lowercase hex Git object id.
fn is_object_id(bytes: &[u8]) -> bool {
    matches!(bytes.len(), 40 | 64) && is_lower_hex(bytes)
}

fn is_lower_hex(bytes: &[u8]) -> bool {
    bytes.iter().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
}

/// The event names the session being replayed.
fn attributed_to(ctx: &SessionContext, session_id: &[u8]) -> bool {
    session_id == ctx.session_id.as_bytes()
}

/// Insert `key` into a dedup set, returning whether it was new. A poisoned
/// lock is recovered: the set holds only keys, so it stays consistent.
fn first_sighting(seen: &Mutex<HashSet<String>>, key: String) -> bool {
    match seen.lock() {
        Ok(mut guard) => guard.insert(key),
        Err(poisoned) => poisoned.into_inner().insert(key),
    }
}

/// Lossless here: every field passed has been validated as ASCII hex.
fn ascii(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap_or_default()
}

/// Whether a commit event counts for `session_id`: attributed to it, with
/// well-formed fingerprints and commit id. The one
/// rule both the session-tier counter and the per-user ledger apply.
fn valid_commit(session_id: &str, e: &SessionGitCommitAttributedEvent) -> bool {
    e.session_id == session_id.as_bytes()
        && is_fingerprint(&e.repo_fingerprint)
        && is_fingerprint(&e.project_fingerprint)
        && is_object_id(&e.commit_sha)
}

/// Whether a request event names a real request of `session_id`'s.
fn valid_request(session_id: &str, e: &SessionPullRequestAttributedEvent) -> bool {
    e.session_id == session_id.as_bytes() && is_fingerprint(&e.repo_fingerprint) && e.pr_number != 0
}

/// The commits and requests one session attributed, validated for the
/// per-user ledger.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BadgeObservations {
    /// Validated commit observations, in event order (repeats included; the
    /// ledger deduplicates).
    pub commits: Vec<BadgeCommitObservation>,
    /// Validated request observations, `updated` included (the ledger uses
    /// it to track a request's head).
    pub pull_requests: Vec<BadgePullRequestObservation>,
}

/// The patch ids `session_id`'s `SessionGitCommitPatchId` events give its
/// commits, by repository fingerprint and commit id. A patch id travels in an
/// event of its own, after the commit event it refines, so that the commit
/// event keeps the layout older builds decode (`specs/Live-Upgrades.md`
/// LU-AREQ7). An event of another session, or with anything but a digest
/// where a fingerprint, object id or patch id belongs, gives none; a commit
/// with no such event (a merge, an empty commit, or a producer that predates
/// patch ids) has none.
fn commit_patch_ids<'e>(
    session_id: &str,
    events: &'e [SessionEvent],
) -> HashMap<(&'e [u8], &'e [u8]), &'e [u8]> {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::SessionGitCommitPatchId(e)
                if e.session_id == session_id.as_bytes()
                    && is_fingerprint(&e.repo_fingerprint)
                    && is_object_id(&e.commit_sha)
                    && is_fingerprint(&e.patch_id_sha256) =>
            {
                Some((
                    (e.repo_fingerprint.as_slice(), e.commit_sha.as_slice()),
                    e.patch_id_sha256.as_slice(),
                ))
            }
            _ => None,
        })
        .collect()
}

/// The message digests `session_id`'s `SessionGitCommitMessageDigest`
/// events give its commits, by repository fingerprint and commit id, under
/// the validation [`commit_patch_ids`] applies. A commit with no such event
/// (an empty message, or a producer that predates message digests) has
/// none.
fn commit_message_digests<'e>(
    session_id: &str,
    events: &'e [SessionEvent],
) -> HashMap<(&'e [u8], &'e [u8]), &'e [u8]> {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::SessionGitCommitMessageDigest(e)
                if e.session_id == session_id.as_bytes()
                    && is_fingerprint(&e.repo_fingerprint)
                    && is_object_id(&e.commit_sha)
                    && is_fingerprint(&e.message_digest_sha256) =>
            {
                Some((
                    (e.repo_fingerprint.as_slice(), e.commit_sha.as_slice()),
                    e.message_digest_sha256.as_slice(),
                ))
            }
            _ => None,
        })
        .collect()
}

/// Extract from `session_id`'s recorded events what the per-user ledger
/// records (`specs/Public-Telemetry-Badges.md` § "Commit & PR Deduplication
/// Ledger"), under exactly the validation [`GitThroughputDerivation`]
/// applies: frames attributed to another session, or carrying anything but a
/// digest where a fingerprint, object id, patch id or message digest
/// belongs, are dropped.
pub fn ledger_observations(session_id: &str, events: &[SessionEvent]) -> BadgeObservations {
    let patch_ids = commit_patch_ids(session_id, events);
    let message_digests = commit_message_digests(session_id, events);
    let mut observations = BadgeObservations::default();
    for event in events {
        match event {
            SessionEvent::SessionGitCommitAttributed(e) if valid_commit(session_id, e) => {
                observations.commits.push(BadgeCommitObservation {
                    session_id: session_id.to_string(),
                    repo_fingerprint: ascii(&e.repo_fingerprint).to_string(),
                    project_fingerprint: ascii(&e.project_fingerprint).to_string(),
                    commit_sha: ascii(&e.commit_sha).to_string(),
                    patch_id_sha256: patch_ids
                        .get(&(e.repo_fingerprint.as_slice(), e.commit_sha.as_slice()))
                        .map(|patch_id| ascii(patch_id).to_string()),
                    message_digest_sha256: message_digests
                        .get(&(e.repo_fingerprint.as_slice(), e.commit_sha.as_slice()))
                        .map(|digest| ascii(digest).to_string()),
                    lines_added: e.lines_added,
                    lines_removed: e.lines_removed,
                    doc_lines_delta: e.doc_lines_delta,
                    observed_at: e.timestamp,
                });
            }
            SessionEvent::SessionPullRequestAttributed(e) if valid_request(session_id, e) => {
                observations.pull_requests.push(BadgePullRequestObservation {
                    session_id: session_id.to_string(),
                    repo_fingerprint: ascii(&e.repo_fingerprint).to_string(),
                    forge_kind: e.forge_kind.as_str().to_string(),
                    pr_number: e.pr_number,
                    head_sha: is_object_id(&e.head_sha).then(|| ascii(&e.head_sha).to_string()),
                    action: match e.state {
                        BadgePullRequestState::Opened => BadgePullRequestAction::Opened,
                        BadgePullRequestState::Updated => BadgePullRequestAction::Updated,
                        BadgePullRequestState::Merged => BadgePullRequestAction::Merged,
                    },
                    observed_at: e.timestamp,
                });
            }
            _ => {}
        }
    }
    observations
}

/// Session-attributed commits, line counts, requests and inventory.
///
/// Holds per-run dedup sets; construct one per processor run (like
/// [`crate::PreventedHaltsDerivation`]).
#[derive(Default)]
pub struct GitThroughputDerivation {
    commits: Mutex<HashSet<String>>,
    requests: Mutex<HashSet<String>>,
}

impl GitThroughputDerivation {
    /// A fresh derivation with empty dedup sets.
    pub fn new() -> Self {
        Self::default()
    }
}

impl Derivation for GitThroughputDerivation {
    fn name(&self) -> &'static str {
        "git_throughput"
    }

    fn observe(&self, ctx: &SessionContext, event: &SessionEvent, store: &mut AnalyticsStore) {
        let scope = Scope::Session(ctx.session_id.clone());
        match event {
            SessionEvent::SessionGitCommitAttributed(e) => {
                if !valid_commit(&ctx.session_id, e) {
                    return;
                }
                let repo = ascii(&e.repo_fingerprint);
                let key = format!(
                    "{}\u{1f}{repo}\u{1f}{}",
                    ctx.session_id,
                    ascii(&e.commit_sha)
                );
                if !first_sighting(&self.commits, key) {
                    return;
                }
                store.add_counter(
                    scope.clone(),
                    Metric::SessionCommits,
                    format!(
                        "repo_fingerprint={repo};project_fingerprint={}",
                        ascii(&e.project_fingerprint)
                    ),
                    1,
                );
                let bucket = format!("repo_fingerprint={repo}");
                if e.lines_added > 0 {
                    store.add_counter(
                        scope.clone(),
                        Metric::LinesAdded,
                        bucket.clone(),
                        e.lines_added,
                    );
                }
                if e.lines_removed > 0 {
                    store.add_counter(scope, Metric::LinesRemoved, bucket, e.lines_removed);
                }
            }
            SessionEvent::SessionPullRequestAttributed(e) => {
                // `updated` is recorded for the ledger (badge M2/M3 track the
                // request's latest head) but the counter counts only opened
                // and merged requests, the two states the badge shows.
                if !valid_request(&ctx.session_id, e) || e.state == BadgePullRequestState::Updated {
                    return;
                }
                let repo = ascii(&e.repo_fingerprint);
                let key = format!(
                    "{}\u{1f}{repo}\u{1f}{}\u{1f}{}\u{1f}{}",
                    ctx.session_id,
                    e.forge_kind.as_str(),
                    e.pr_number,
                    e.state.as_str()
                );
                if first_sighting(&self.requests, key) {
                    store.add_counter(
                        scope,
                        Metric::SessionPullRequests,
                        format!("repo_fingerprint={repo};state={}", e.state.as_str()),
                        1,
                    );
                }
            }
            SessionEvent::SessionRepoInventorySample(e) => {
                if !attributed_to(ctx, &e.session_id) || !is_fingerprint(&e.repo_fingerprint) {
                    return;
                }
                let repo = ascii(&e.repo_fingerprint);
                // A test count is written only when the sample reports one.
                // An unknown count (`None`) writes no `field=tests` point, so
                // a repository whose test count was never reported has no
                // point at all, which a reader can tell from a reported 0.
                let fields = [
                    ("code_loc", Some(e.tracked_code_loc)),
                    ("doc_loc", Some(e.tracked_doc_loc)),
                    ("tests", e.tracked_test_count),
                ];
                for (field, value) in fields {
                    let Some(value) = value else { continue };
                    store.set_latest_sample(SamplePoint {
                        scope: scope.clone(),
                        metric: Metric::WorkspaceInventory,
                        bucket: format!("repo_fingerprint={repo};field={field}"),
                        timestamp: e.timestamp,
                        value: value as f64,
                    });
                }
            }
            _ => {}
        }
    }
}

/// Deep-research briefs a session completed, by provider.
#[derive(Default)]
pub struct DeepResearchDerivation {
    briefs: Mutex<HashSet<String>>,
}

impl DeepResearchDerivation {
    /// A fresh derivation with an empty dedup set.
    pub fn new() -> Self {
        Self::default()
    }
}

impl Derivation for DeepResearchDerivation {
    fn name(&self) -> &'static str {
        "deep_research"
    }

    fn observe(&self, ctx: &SessionContext, event: &SessionEvent, store: &mut AnalyticsStore) {
        let SessionEvent::SessionDeepResearchCompleted(e) = event else {
            return;
        };
        if !attributed_to(ctx, &e.session_id) || e.brief_id.is_empty() {
            return;
        }
        let key = format!(
            "{}\u{1f}{}",
            ctx.session_id,
            String::from_utf8_lossy(&e.brief_id)
        );
        if first_sighting(&self.briefs, key) {
            store.add_counter(
                Scope::Session(ctx.session_id.clone()),
                Metric::DeepResearchBriefs,
                format!("provider={}", e.provider.as_str()),
                1,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::processor::MetricProcessor;

    #[test]
    fn both_register_on_the_processor() {
        let mut processor = MetricProcessor::empty();
        processor.register(Box::new(GitThroughputDerivation::new()));
        processor.register(Box::new(DeepResearchDerivation::new()));
        assert_eq!(
            processor.derivation_names(),
            vec!["git_throughput", "deep_research"]
        );
    }

    #[test]
    fn validation_helpers() {
        assert!(is_fingerprint("a".repeat(64).as_bytes()));
        assert!(!is_fingerprint(b"github.com/org/repo"));
        assert!(is_object_id("0".repeat(40).as_bytes()));
        assert!(!is_object_id("G".repeat(40).as_bytes()));
    }

    #[test]
    fn latest_inventory_sample_wins() {
        let mut store = AnalyticsStore::new();
        let point = |timestamp, value| SamplePoint {
            scope: Scope::Session("s".into()),
            metric: Metric::WorkspaceInventory,
            bucket: "repo_fingerprint=x;field=code_loc".into(),
            timestamp,
            value,
        };
        store.set_latest_sample(point(10, 1.0));
        store.set_latest_sample(point(5, 2.0));
        store.set_latest_sample(point(20, 3.0));
        let values: Vec<f64> = store.samples().map(|s| s.value).collect();
        assert_eq!(values, vec![3.0]);
    }
}
