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
    SessionPullRequestAttributedEvent, SessionPullRequestBaseBranchEvent,
    SessionPullRequestMergeObservedEvent, is_plain_ref_name,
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

/// Whether a merge observation names a real request of `session_id`'s
/// owner at a well-formed head: an observation without one could match no
/// ledger row (§ "Merges observed in Git").
fn valid_merge_observation(session_id: &str, e: &SessionPullRequestMergeObservedEvent) -> bool {
    e.session_id == session_id.as_bytes()
        && is_fingerprint(&e.repo_fingerprint)
        && e.pr_number != 0
        && is_object_id(&e.head_sha)
}

/// Whether a base-branch event names a real request of `session_id`'s and
/// a base the merge check may read: a [plain ref name](is_plain_ref_name),
/// so a stored event never brings an option or revision syntax to `git`.
fn valid_base_branch(session_id: &str, e: &SessionPullRequestBaseBranchEvent) -> bool {
    e.session_id == session_id.as_bytes()
        && is_fingerprint(&e.repo_fingerprint)
        && e.pr_number != 0
        && std::str::from_utf8(&e.base_branch).is_ok_and(is_plain_ref_name)
}

/// The base (target) branch a command of a session named for one of its
/// requests (§ "Merges observed in Git", "Target branch"). Not a ledger
/// observation: the ledger keeps no base; only the finalization's merge
/// check reads it, through [`open_pull_requests`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadgePullRequestBase {
    /// 64 lowercase hex characters. Private, like every fingerprint.
    pub repo_fingerprint: String,
    /// The forge label (`github`, `gitlab`, `gitea`, `other`).
    pub forge_kind: String,
    /// The request's number (never 0).
    pub pr_number: u64,
    /// The base branch's name, a plain ref name. Private.
    pub base_branch: String,
    /// When the command named it, Unix seconds.
    pub observed_at: u64,
}

/// The commits and requests one session attributed, validated for the
/// per-user ledger.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BadgeObservations {
    /// Validated commit observations, in event order (repeats included; the
    /// ledger deduplicates).
    pub commits: Vec<BadgeCommitObservation>,
    /// Validated request observations, `updated` included (the ledger uses
    /// it to track a request's head), and the merges the session observed in
    /// Git (`merge_observed`, which only mark a request the ledger has).
    pub pull_requests: Vec<BadgePullRequestObservation>,
    /// The base branches the session's commands named for its requests, in
    /// event order. The ledger does not read them.
    pub pull_request_bases: Vec<BadgePullRequestBase>,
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
            SessionEvent::SessionPullRequestMergeObserved(e)
                if valid_merge_observation(session_id, e) =>
            {
                observations.pull_requests.push(BadgePullRequestObservation {
                    session_id: session_id.to_string(),
                    repo_fingerprint: ascii(&e.repo_fingerprint).to_string(),
                    forge_kind: e.forge_kind.as_str().to_string(),
                    pr_number: e.pr_number,
                    head_sha: Some(ascii(&e.head_sha).to_string()),
                    action: BadgePullRequestAction::MergeObserved,
                    observed_at: e.timestamp,
                });
            }
            SessionEvent::SessionPullRequestBaseBranch(e) if valid_base_branch(session_id, e) => {
                observations.pull_request_bases.push(BadgePullRequestBase {
                    repo_fingerprint: ascii(&e.repo_fingerprint).to_string(),
                    forge_kind: e.forge_kind.as_str().to_string(),
                    pr_number: e.pr_number,
                    base_branch: String::from_utf8_lossy(&e.base_branch).into_owned(),
                    observed_at: e.timestamp,
                });
            }
            _ => {}
        }
    }
    observations
}

/// A pull/merge request of a badge owner that no session has seen merged
/// yet, with the head a merge check is made for (§ "Merges observed in
/// Git").
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct BadgeOpenPullRequest {
    /// 64 lowercase hex characters. Private, like every fingerprint.
    pub repo_fingerprint: String,
    /// The forge label (`github`, `gitlab`, `gitea`, `other`).
    pub forge_kind: String,
    /// The request's number (never 0).
    pub pr_number: u64,
    /// The most recently observed non-empty head (the ledger's
    /// `latest_head_sha`).
    pub head_sha: String,
    /// The most recently recorded base (target) branch, `None` when no
    /// session's command named one (the default branch then decides).
    /// Private, like the fingerprint.
    pub base_branch: Option<String>,
    /// When a session first opened the request, Unix seconds: the periodic
    /// detector stops watching a request older than the badge's longest
    /// window (§1 item 5, "Periodic detection").
    pub opened_at: u64,
}

/// The requests the owner's sessions opened and none has seen merged, folded
/// from those sessions' [`ledger_observations`] as the ledger folds them (§
/// "Request ledger rules"): a request counts as opened once any session
/// opened it, as merged once any session merged it or observed its merge in
/// Git, and its head is the most recently observed non-empty one (the later
/// observation in the given order on a tie). Its base branch is the most
/// recently recorded one, by the same rule, from any of the sessions. A
/// request only updated (never opened) is one the ledger does not admit, and
/// a request with no known head has nothing to check; neither is returned.
/// Sorted by repository, forge and number.
pub fn open_pull_requests<'a>(
    sessions: impl IntoIterator<Item = &'a BadgeObservations>,
) -> Vec<BadgeOpenPullRequest> {
    #[derive(Default)]
    struct Fold {
        opened: bool,
        opened_at: Option<u64>,
        merged: bool,
        head: Option<(u64, String)>,
        base: Option<(u64, String)>,
    }
    let mut requests: std::collections::BTreeMap<(String, String, u64), Fold> =
        std::collections::BTreeMap::new();
    let sessions: Vec<&BadgeObservations> = sessions.into_iter().collect();
    for base in sessions.iter().flat_map(|session| &session.pull_request_bases) {
        let fold = requests
            .entry((
                base.repo_fingerprint.clone(),
                base.forge_kind.clone(),
                base.pr_number,
            ))
            .or_default();
        if fold.base.as_ref().is_none_or(|(at, _)| *at <= base.observed_at) {
            fold.base = Some((base.observed_at, base.base_branch.clone()));
        }
    }
    for observation in sessions.iter().flat_map(|session| &session.pull_requests) {
        let fold = requests
            .entry((
                observation.repo_fingerprint.clone(),
                observation.forge_kind.clone(),
                observation.pr_number,
            ))
            .or_default();
        match observation.action {
            BadgePullRequestAction::Opened => {
                fold.opened = true;
                fold.opened_at = Some(fold.opened_at.map_or(observation.observed_at, |at| {
                    at.min(observation.observed_at)
                }));
            }
            BadgePullRequestAction::Merged | BadgePullRequestAction::MergeObserved => {
                fold.merged = true;
            }
            BadgePullRequestAction::Updated => {}
        }
        // A merge observation names the head it checked, which is already
        // the latest head; it never moves the head (the ledger's rule).
        if observation.action == BadgePullRequestAction::MergeObserved {
            continue;
        }
        if let Some(head) = observation.head_sha.as_deref().filter(|head| !head.is_empty()) {
            if fold.head.as_ref().is_none_or(|(at, _)| *at <= observation.observed_at) {
                fold.head = Some((observation.observed_at, head.to_string()));
            }
        }
    }
    requests
        .into_iter()
        .filter(|(_, fold)| fold.opened && !fold.merged)
        .filter_map(|((repo_fingerprint, forge_kind, pr_number), fold)| {
            fold.head.map(|(_, head_sha)| BadgeOpenPullRequest {
                repo_fingerprint,
                forge_kind,
                pr_number,
                head_sha,
                base_branch: fold.base.map(|(_, base)| base),
                opened_at: fold.opened_at.unwrap_or_default(),
            })
        })
        .collect()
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

    fn merge_observed(
        session: &str,
        repo: &str,
        number: u64,
        head: &str,
        timestamp: u64,
    ) -> SessionEvent {
        SessionEvent::SessionPullRequestMergeObserved(SessionPullRequestMergeObservedEvent {
            session_id: session.as_bytes().to_vec(),
            repo_fingerprint: repo.as_bytes().to_vec(),
            forge_kind: ah_rest_api_contract::BadgeForgeKind::Gitlab,
            pr_number: number,
            head_sha: head.as_bytes().to_vec(),
            evidence: ah_rest_api_contract::BadgeMergeEvidence::PatchIds,
            timestamp,
        })
    }

    fn request_event(
        session: &str,
        number: u64,
        head: &str,
        state: BadgePullRequestState,
        timestamp: u64,
    ) -> SessionEvent {
        SessionEvent::SessionPullRequestAttributed(SessionPullRequestAttributedEvent {
            session_id: session.as_bytes().to_vec(),
            repo_fingerprint: "a".repeat(64).into_bytes(),
            forge_kind: ah_rest_api_contract::BadgeForgeKind::Github,
            pr_number: number,
            head_sha: head.as_bytes().to_vec(),
            state,
            observed_at: Vec::new(),
            timestamp,
        })
    }

    /// A `SessionPullRequestMergeObserved` event of the session becomes a
    /// `merge_observed` request observation carrying its head; one of another
    /// session, with a raw name where a fingerprint belongs, with number 0 or
    /// without a well-formed head is dropped. The session-tier counter does
    /// not count it.
    #[test]
    fn ledger_observations_reads_merge_observations() {
        let repo = "b".repeat(64);
        let head = "c".repeat(40);
        let events = vec![
            merge_observed("s", &repo, 7, &head, 100),
            merge_observed("other", &repo, 7, &head, 100),
            merge_observed("s", "gitlab.com/acme/private", 7, &head, 100),
            merge_observed("s", &repo, 0, &head, 100),
            merge_observed("s", &repo, 8, "", 100),
            merge_observed("s", &repo, 9, "not-a-sha", 100),
        ];
        let observations = ledger_observations("s", &events);
        assert!(observations.commits.is_empty());
        assert_eq!(
            observations.pull_requests,
            vec![BadgePullRequestObservation {
                session_id: "s".into(),
                repo_fingerprint: repo.clone(),
                forge_kind: "gitlab".into(),
                pr_number: 7,
                head_sha: Some(head),
                action: BadgePullRequestAction::MergeObserved,
                observed_at: 100,
            }]
        );

        let derivation = GitThroughputDerivation::new();
        let mut store = AnalyticsStore::new();
        let ctx = SessionContext::new("s");
        for event in &events {
            derivation.observe(&ctx, event, &mut store);
        }
        assert_eq!(
            store.counters().count(),
            0,
            "a merge observation is not a session-tier counter"
        );
    }

    /// The fold over an owner's sessions: a request is open once opened and
    /// until any session merged it or observed its merge; its head is the
    /// latest non-empty one; a request only updated, or with no head, is not
    /// returned.
    #[test]
    fn open_pull_requests_fold_the_owner_sessions() {
        use BadgePullRequestState::{Merged, Opened, Updated};
        let (h1, h2, h3) = ("1".repeat(40), "2".repeat(40), "3".repeat(40));
        let first = ledger_observations(
            "a",
            &[
                request_event("a", 1, &h1, Opened, 10),
                request_event("a", 2, &h1, Opened, 10),
                request_event("a", 3, &h1, Opened, 10),
                request_event("a", 4, &h1, Updated, 10),
                request_event("a", 5, "", Opened, 10),
            ],
        );
        let second = ledger_observations(
            "b",
            &[
                request_event("b", 1, &h2, Updated, 20),
                request_event("b", 1, &h3, Updated, 5),
                request_event("b", 2, "", Merged, 30),
                merge_observed("b", &"a".repeat(64), 3, &h1, 40),
            ],
        );
        // Request 3's merge observation is a GitLab one in the sample above;
        // as a GitHub request, 3 stays open.
        let open = open_pull_requests([&first, &second]);
        let keys: Vec<(u64, &str, &str)> = open
            .iter()
            .map(|r| (r.pr_number, r.forge_kind.as_str(), r.head_sha.as_str()))
            .collect();
        assert_eq!(
            keys,
            vec![(1, "github", h2.as_str()), (3, "github", h1.as_str())]
        );
        assert!(
            open.iter().all(|r| r.opened_at == 10),
            "the earliest opening time: {open:?}"
        );
        let github_three = ledger_observations(
            "c",
            &[SessionEvent::SessionPullRequestMergeObserved(
                SessionPullRequestMergeObservedEvent {
                    session_id: b"c".to_vec(),
                    repo_fingerprint: "a".repeat(64).into_bytes(),
                    forge_kind: ah_rest_api_contract::BadgeForgeKind::Github,
                    pr_number: 3,
                    head_sha: h1.clone().into_bytes(),
                    evidence: ah_rest_api_contract::BadgeMergeEvidence::Ancestor,
                    timestamp: 50,
                },
            )],
        );
        let open = open_pull_requests([&first, &second, &github_three]);
        assert_eq!(
            open.iter().map(|r| r.pr_number).collect::<Vec<_>>(),
            vec![1],
            "an observed merge closes the request"
        );
    }

    fn base_event(session: &str, number: u64, base: &[u8], timestamp: u64) -> SessionEvent {
        SessionEvent::SessionPullRequestBaseBranch(SessionPullRequestBaseBranchEvent {
            session_id: session.as_bytes().to_vec(),
            repo_fingerprint: "a".repeat(64).into_bytes(),
            forge_kind: ah_rest_api_contract::BadgeForgeKind::Github,
            pr_number: number,
            base_branch: base.to_vec(),
            timestamp,
        })
    }

    /// The base branch a session's command named is read from its
    /// `SessionPullRequestBaseBranch` events (one of another session, with
    /// number 0, a raw name where the fingerprint belongs, or a base that is
    /// not a plain ref name is dropped), it is never a ledger observation or
    /// a session-tier counter, and the open-request fold carries the latest
    /// one recorded by any of the owner's sessions; a request with no base
    /// event has none.
    #[test]
    fn open_pull_requests_carry_the_latest_base_branch() {
        use BadgePullRequestState::Opened;
        let head = "1".repeat(40);
        let mut raw_name = base_event("a", 1, b"evil", 99);
        if let SessionEvent::SessionPullRequestBaseBranch(e) = &mut raw_name {
            e.repo_fingerprint = b"github.com/acme/private".to_vec();
        }
        let events = [
            request_event("a", 1, &head, Opened, 10),
            base_event("a", 1, b"release", 10),
            base_event("a", 1, b"main", 30),
            request_event("a", 2, &head, Opened, 10),
            // Dropped: another session's, number 0, a raw name, unsafe bases.
            base_event("other", 1, b"other", 99),
            base_event("a", 0, b"zero", 99),
            raw_name,
            base_event("a", 1, b"-x", 99),
            base_event("a", 1, b"main^", 99),
            base_event("a", 1, b"a..b", 99),
            base_event("a", 1, b"\xff", 99),
            base_event("a", 1, b"", 99),
        ];
        let first = ledger_observations("a", &events);
        assert_eq!(
            first
                .pull_request_bases
                .iter()
                .map(|b| (b.pr_number, b.base_branch.as_str(), b.observed_at))
                .collect::<Vec<_>>(),
            vec![(1, "release", 10), (1, "main", 30)]
        );
        assert_eq!(first.pull_requests.len(), 2, "bases are not ledger rows");

        let derivation = GitThroughputDerivation::new();
        let mut store = AnalyticsStore::new();
        let ctx = SessionContext::new("a");
        for event in &events[1..3] {
            derivation.observe(&ctx, event, &mut store);
        }
        assert_eq!(store.counters().count(), 0, "a base is not counted");

        let bases = |sessions: &[&BadgeObservations]| -> Vec<(u64, Option<String>)> {
            open_pull_requests(sessions.iter().copied())
                .into_iter()
                .map(|r| (r.pr_number, r.base_branch))
                .collect()
        };
        assert_eq!(
            bases(&[&first]),
            vec![(1, Some("main".to_string())), (2, None)]
        );
        // A later session's base wins, whatever the order the sessions come
        // in; an earlier one does not.
        let later = ledger_observations("b", &[base_event("b", 1, b"release/2", 40)]);
        let earlier = ledger_observations("c", &[base_event("c", 2, b"old", 5)]);
        assert_eq!(
            bases(&[&later, &first, &earlier]),
            vec![
                (1, Some("release/2".to_string())),
                (2, Some("old".to_string()))
            ]
        );
    }
}
