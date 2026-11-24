// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The ledger computation: a pure function from what the workspace holds
//! (spec cards and milestones at each repository's role branches and newest
//! release tag, and the AREQ records) to every AREQ and its stage
//! (`specs/Manager-Agent.md` `FM-AREQ40`..`FM-AREQ44`).
//!
//! It is level-triggered: nothing here remembers an event. The only state
//! carried between computations is [`StageClock`], which notes when an
//! AREQ was first seen in its current stage, for `stageSince` and the stuck
//! flag. Losing it loses ages, never AREQs or stages.
//!
//! How each stage is read (`FM-AREQ42`):
//!
//! - `proposed`, `approved`, `rejected`, `withdrawn`: a proposal record's
//!   state, or the heading's status tag. An untagged committed heading is
//!   [`LedgerPolicy::untagged_stage`].
//! - `superseded`: `[status:superseded by <ID>]`.
//! - `planned`: a milestone cites the id (`crate::milestones`), read at the
//!   citing repository's unstable branch (its mainline when it has none).
//! - `implemented`: every citing milestone is `completed` there.
//! - `merged_into_agents`, `landed_on_mainline`, `shipped`: every citing
//!   milestone is `completed` in the milestones file as read at the unstable
//!   branch, the mainline and the newest release tag. Reading the file at
//!   each ref is what "the completing commits reached it" means, without
//!   naming the commits. A repository with no unstable branch skips
//!   `merged_into_agents`; with no release tag, it ends at
//!   `landed_on_mainline`.
//! - `reviewed`: every citing milestone is completed and carries
//!   `:review: passed <date> by <who>` (operator, 2026-11-24), where its
//!   work has not yet reached a branch the later stages read.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use ah_rest_api_contract::areq_ledger::{
    AreqApproval, AreqApprover, AreqEntry, AreqLanding, AreqLandingState, AreqLandingVia,
    AreqLedgerError, AreqListResponse, AreqMilestoneRef, AreqOverride, AreqPerson, AreqProvenance,
    AreqRejection, AreqStage,
};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::active_branches::plans_of;
use crate::card::{Approver, Card, Override, Person, Provenance, StatusTag};
use crate::milestones::Milestone;
use crate::record::{AreqRecord, RecordKey, RecordLanding, RecordState};
use crate::source::{RepoRoles, TreeSnapshot};

/// Which repositories' proposed AREQs are global, shown from every session
/// (`FM-AREQ41`, the operator's open question Q7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobalProposals {
    /// Only repositories with a `latest` branch (Q7 (a), the literal reading).
    LatestOnly,
    /// Repositories with `latest`, and every repository's unstable branch and
    /// mainline (Q7 (b), recommended): in practice, every repository.
    AllRoleBranches,
}

/// The ledger's choices that the operator may still change. Each is one
/// field, so a decision is a one-line change.
#[derive(Debug, Clone)]
pub struct LedgerPolicy {
    /// The stage of a committed heading with no `[status:…]` tag. Recommended
    /// `approved`: it is in a spec file already (ux-ledger Q1).
    pub untagged_stage: AreqStage,
    pub global_proposals: GlobalProposals,
    /// `areq-ledger.stuck-after` (default 3 days).
    pub stuck_after: Duration,
}

/// The default stuck delay, `areq-ledger.stuck-after`.
pub const DEFAULT_STUCK_AFTER_SECS: i64 = 3 * 24 * 3600;

impl Default for LedgerPolicy {
    fn default() -> Self {
        Self {
            untagged_stage: AreqStage::Approved,
            global_proposals: GlobalProposals::AllRoleBranches,
            stuck_after: Duration::seconds(DEFAULT_STUCK_AFTER_SECS),
        }
    }
}

/// One repository's snapshot at one ref.
#[derive(Debug, Clone)]
pub struct RefTree {
    pub branch: String,
    pub commit: String,
    pub tree: TreeSnapshot,
}

/// One repository: its roles and its trees at the unstable branch, the
/// mainline and the newest release tag (each absent when it does not exist).
#[derive(Debug, Clone)]
pub struct RepoInput {
    pub roles: RepoRoles,
    pub unstable: Option<RefTree>,
    pub mainline: Option<RefTree>,
    pub release: Option<RefTree>,
    /// The active branches this repository has (`FM-AREQ41` item 2), in
    /// name order, the agentic mainline and mainline excluded.
    pub active: Vec<RefTree>,
}

impl RepoInput {
    /// Where work integrates, its agentic mainline: the unstable branch, or
    /// the mainline.
    pub fn working(&self) -> Option<&RefTree> {
        self.unstable.as_ref().or(self.mainline.as_ref())
    }

    /// Every tree whose cards the ledger reads: the agentic mainline, the
    /// mainline, then the active branches.
    fn trees(&self) -> impl Iterator<Item = &RefTree> {
        [self.unstable.as_ref(), self.mainline.as_ref()]
            .into_iter()
            .flatten()
            .chain(self.active.iter())
    }

    /// Whether `branch` is one of this repository's role branches.
    fn is_role_branch(&self, branch: &str) -> bool {
        [self.unstable.as_ref(), self.mainline.as_ref()]
            .into_iter()
            .flatten()
            .any(|t| t.branch == branch)
    }
}

/// Everything the ledger is computed from.
#[derive(Debug, Clone, Default)]
pub struct LedgerInput {
    pub repos: Vec<RepoInput>,
    pub records: Vec<AreqRecord>,
    /// What failed to read; the ledger is then incomplete, and no approval
    /// is numbered from it.
    pub errors: Vec<AreqLedgerError>,
    /// Declared repositories not checked out here; the ledger is incomplete
    /// but approvals proceed (their AREQs are not in it).
    pub missing: Vec<AreqLedgerError>,
    /// Branches live sessions work on: active whatever the plans say.
    pub session_branches: Vec<String>,
}

/// When each AREQ was first seen in its current stage.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageClock {
    pub seen: BTreeMap<String, (AreqStage, DateTime<Utc>)>,
}

impl StageClock {
    /// The time `key` entered `stage`: kept when the stage is unchanged,
    /// else `known` (a time a record states) or `now`.
    fn observe(
        &mut self,
        key: &str,
        stage: AreqStage,
        known: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> DateTime<Utc> {
        match self.seen.get(key) {
            Some((seen_stage, since)) if *seen_stage == stage => *since,
            _ => {
                let since = known.unwrap_or(now);
                self.seen.insert(key.to_string(), (stage, since));
                since
            }
        }
    }
}

/// A milestone citing an AREQ, located in its repository.
struct Citation<'a> {
    repo: &'a RepoInput,
    file: &'a str,
    milestone: &'a Milestone,
    /// Its plan's landing branch.
    landing: String,
}

/// Compute the ledger. `clock` is updated; everything else is read only.
pub fn compute(
    input: &LedgerInput,
    policy: &LedgerPolicy,
    clock: &mut StageClock,
    now: DateTime<Utc>,
) -> AreqListResponse {
    // Every milestone of every plan, read on the plan's own branch
    // (`crate::active_branches::plans_of`), by cited id.
    let mut citations: HashMap<&str, Vec<Citation<'_>>> = HashMap::new();
    for repo in &input.repos {
        for plan in plans_of(repo) {
            for (file, milestone) in &plan.tree.tree.milestones {
                if file != plan.path {
                    continue;
                }
                for id in &milestone.cites {
                    citations.entry(id.as_str()).or_default().push(Citation {
                        repo,
                        file,
                        milestone,
                        landing: plan.landing.clone(),
                    });
                }
            }
        }
    }

    let tracking: HashMap<(String, String), &AreqRecord> = input
        .records
        .iter()
        .filter_map(|r| match &r.key {
            RecordKey::Tracking { repo, id } => Some(((repo.clone(), id.clone()), r)),
            RecordKey::Proposal { .. } => None,
        })
        .collect();
    // Approved proposals whose assigned id names a heading: they merge into it.
    let approved_proposals: HashMap<(String, String), &AreqRecord> = input
        .records
        .iter()
        .filter(|r| matches!(r.key, RecordKey::Proposal { .. }))
        .filter_map(|r| r.assigned_id.clone().map(|id| ((r.repo.clone(), id), r)))
        .collect();

    let mut items = Vec::new();
    let mut committed: BTreeSet<(String, String)> = BTreeSet::new();

    for repo in &input.repos {
        // The union of the cards on the unstable branch and the mainline,
        // the working ref's version first.
        let mut cards: Vec<(&str, &Card, Vec<String>)> = Vec::new();
        let mut index: HashMap<&str, usize> = HashMap::new();
        for tree in repo.trees() {
            for (path, card) in &tree.tree.cards {
                match index.get(card.id.as_str()) {
                    Some(&i) => {
                        if !cards[i].2.contains(&tree.branch) {
                            cards[i].2.push(tree.branch.clone());
                        }
                    }
                    None => {
                        index.insert(card.id.as_str(), cards.len());
                        cards.push((path.as_str(), card, vec![tree.branch.clone()]));
                    }
                }
            }
        }

        for (path, card, branches) in cards {
            let name = repo.roles.name.clone();
            committed.insert((name.clone(), card.id.clone()));
            let record = tracking.get(&(name.clone(), card.id.clone())).copied();
            let proposal = approved_proposals.get(&(name.clone(), card.id.clone())).copied();
            let cited = citations.get(card.id.as_str()).map(Vec::as_slice).unwrap_or(&[]);

            let (stage, superseded_by) = committed_stage(card, cited, policy);
            // On no role branch: an active branch's card, keyed by it.
            let only_on =
                branches.iter().all(|b| !repo.is_role_branch(b)).then(|| branches[0].clone());
            let key = match &only_on {
                Some(branch) => format!("{name}:{}@{branch}", card.id),
                None => format!("{name}:{}", card.id),
            };
            let active_branch = cited
                .iter()
                .map(|c| c.landing.as_str())
                .find(|landing| !repo.is_role_branch(landing))
                .map(str::to_string)
                .or(only_on);
            let known_since = match stage {
                AreqStage::Approved => proposal.and_then(|p| p.approved_at),
                _ => None,
            };
            let since = clock.observe(&key, stage, known_since, now);
            let meta = record.or(proposal);
            items.push(AreqEntry {
                key,
                id: Some(card.id.clone()),
                namespace: Some(card.namespace.clone()),
                repo: name,
                spec_path: Some(path.to_string()),
                title: card.title.clone(),
                text: card.body.clone(),
                stage,
                stage_since: Some(since),
                stuck: is_stuck(stage, since, policy, now),
                superseded_by,
                global: is_global(stage, &repo.roles, policy),
                branches,
                milestones: milestone_refs(cited),
                sessions: meta.map(|r| r.sessions.clone()).unwrap_or_default(),
                active_branch,
                conversation_id: card
                    .marks
                    .conversation
                    .clone()
                    .or_else(|| meta.and_then(|r| r.conversation.clone())),
                origin: card.marks.origin.clone().or_else(|| meta.and_then(|r| r.origin.clone())),
                provenance: card.marks.provenance.map(provenance_wire),
                approved_by: card.marks.approved_by.as_ref().map(approver_wire),
                overrides: card.marks.overrides.iter().map(override_wire).collect(),
                proposed_by: proposal.and_then(|p| p.proposed_by.clone()),
                proposed_at: proposal.and_then(|p| p.proposed_at),
                // The card is on a branch the ledger reads: the edit has landed.
                approval: proposal.and_then(approval_of).map(|mut approval| {
                    if let Some(landing) = approval.landing.as_mut() {
                        landing.state = AreqLandingState::Landed;
                    }
                    approval
                }),
                rejection: (stage == AreqStage::Rejected).then_some(AreqRejection {
                    at: None,
                    reason: None,
                }),
            });
        }
    }

    for record in &input.records {
        let RecordKey::Proposal { slug } = &record.key else {
            continue;
        };
        let landed = record
            .assigned_id
            .as_ref()
            .is_some_and(|id| committed.contains(&(record.repo.clone(), id.clone())));
        if landed {
            continue;
        }
        let stage = match record.state {
            RecordState::Proposed | RecordState::Tracking => AreqStage::Proposed,
            RecordState::Approved => AreqStage::Approved,
            RecordState::Rejected => AreqStage::Rejected,
            RecordState::Withdrawn => AreqStage::Withdrawn,
        };
        let key = format!("proposal:{slug}");
        let known = match stage {
            AreqStage::Proposed => record.proposed_at,
            AreqStage::Approved => record.approved_at,
            AreqStage::Rejected => record.rejected_at,
            _ => record.withdrawn_at,
        };
        let since = clock.observe(&key, stage, known, now);
        let roles = input.repos.iter().find(|r| r.roles.name == record.repo).map(|r| &r.roles);
        let cited = record
            .assigned_id
            .as_deref()
            .and_then(|id| citations.get(id))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        items.push(AreqEntry {
            key,
            id: record.assigned_id.clone(),
            namespace: record.namespace.clone(),
            repo: record.repo.clone(),
            spec_path: record.spec.clone(),
            title: record.title.clone(),
            text: record.text.clone(),
            stage,
            stage_since: Some(since),
            stuck: is_stuck(stage, since, policy, now),
            superseded_by: None,
            global: roles.is_none_or(|roles| is_global(stage, roles, policy)),
            branches: Vec::new(),
            milestones: milestone_refs(cited),
            sessions: record.sessions.clone(),
            active_branch: None,
            conversation_id: record.conversation.clone(),
            origin: record.origin.clone(),
            provenance: None,
            approved_by: None,
            overrides: Vec::new(),
            proposed_by: record.proposed_by.clone(),
            proposed_at: record.proposed_at,
            approval: approval_of(record),
            rejection: (stage == AreqStage::Rejected).then(|| AreqRejection {
                at: record.rejected_at,
                reason: record.reject_reason.clone(),
            }),
        });
    }

    sort_entries(&mut items);
    // Forget clock entries of AREQs that no longer exist.
    let live: BTreeSet<&str> = items.iter().map(|e| e.key.as_str()).collect();
    clock.seen.retain(|key, _| live.contains(key.as_str()));

    let mut counts: BTreeMap<String, u64> =
        AreqStage::ALL.iter().map(|s| (s.as_str().to_string(), 0)).collect();
    let mut undelivered = 0;
    let mut stuck = 0;
    for item in &items {
        *counts.entry(item.stage.as_str().to_string()).or_default() += 1;
        undelivered += u64::from(item.stage.is_undelivered());
        stuck += u64::from(item.stuck);
    }
    counts.insert("undelivered".to_string(), undelivered);
    counts.insert("stuck".to_string(), stuck);

    AreqListResponse {
        revision: revision_of(&items, &input.errors),
        computed_at: now,
        complete: input.errors.is_empty() && input.missing.is_empty(),
        errors: input.errors.iter().chain(&input.missing).cloned().collect(),
        counts,
        items,
    }
}

/// The stage of a committed card, and its successor when superseded.
fn committed_stage(
    card: &Card,
    cited: &[Citation<'_>],
    policy: &LedgerPolicy,
) -> (AreqStage, Option<String>) {
    match &card.tag {
        Some(StatusTag::Proposed) => return (AreqStage::Proposed, None),
        Some(StatusTag::Rejected) => return (AreqStage::Rejected, None),
        Some(StatusTag::Withdrawn) => return (AreqStage::Withdrawn, None),
        Some(StatusTag::Superseded(by)) => return (AreqStage::Superseded, by.clone()),
        Some(StatusTag::Approved) => {}
        None if policy.untagged_stage != AreqStage::Approved => {
            return (policy.untagged_stage, None);
        }
        None => {}
    }
    (delivery_stage(cited), None)
}

/// An approved AREQ's stage on the delivery path, from its citing milestones.
fn delivery_stage(cited: &[Citation<'_>]) -> AreqStage {
    if cited.is_empty() {
        return AreqStage::Approved;
    }
    if !cited.iter().all(|c| c.milestone.is_completed()) {
        return AreqStage::Planned;
    }
    // Every citing milestone is completed at its working ref: the least
    // advanced citation decides how far the AREQ has travelled.
    cited.iter().map(reached).min().unwrap_or(AreqStage::Implemented)
}

/// Where a completed milestone stands before its work reaches a branch
/// the later stages read: `reviewed` once its review passed (the
/// `:review: passed` property), else `implemented`.
fn completed_floor(milestone: &Milestone) -> AreqStage {
    if milestone.review_passed {
        AreqStage::Reviewed
    } else {
        AreqStage::Implemented
    }
}

/// How far one completed citing milestone has travelled.
fn reached(citation: &Citation<'_>) -> AreqStage {
    let completed_at = |tree: Option<&RefTree>| {
        tree.is_some_and(|tree| {
            tree.tree.milestones.iter().any(|(file, m)| {
                file == citation.file && m.id == citation.milestone.id && m.is_completed()
            })
        })
    };
    let repo = citation.repo;
    if completed_at(repo.release.as_ref()) {
        AreqStage::Shipped
    } else if completed_at(repo.mainline.as_ref()) {
        AreqStage::LandedOnMainline
    } else if repo.unstable.is_some() && completed_at(repo.unstable.as_ref()) {
        AreqStage::MergedIntoAgents
    } else {
        completed_floor(citation.milestone)
    }
}

fn milestone_refs(cited: &[Citation<'_>]) -> Vec<AreqMilestoneRef> {
    cited
        .iter()
        .map(|c| AreqMilestoneRef {
            repo: c.repo.roles.name.clone(),
            file: c.file.to_string(),
            id: c.milestone.id.clone(),
            title: c.milestone.title.clone(),
            status: c.milestone.status.clone(),
        })
        .collect()
}

fn is_stuck(
    stage: AreqStage,
    since: DateTime<Utc>,
    policy: &LedgerPolicy,
    now: DateTime<Utc>,
) -> bool {
    stage.is_undelivered() && now - since >= policy.stuck_after
}

fn is_global(stage: AreqStage, roles: &RepoRoles, policy: &LedgerPolicy) -> bool {
    stage != AreqStage::Proposed
        || policy.global_proposals == GlobalProposals::AllRoleBranches
        || roles.has_latest
}

fn approval_of(record: &AreqRecord) -> Option<AreqApproval> {
    let at = record.approved_at?;
    Some(AreqApproval {
        at,
        assigned_id: record.assigned_id.clone(),
        landing: record.landing.as_ref().map(|l| landing_of(&record.repo, l)),
    })
}

fn landing_of(repo: &str, landing: &RecordLanding) -> AreqLanding {
    let state = match landing.state.as_str() {
        "queued" => AreqLandingState::Queued,
        "landed" => AreqLandingState::Landed,
        "pr_open" => AreqLandingState::PrOpen,
        "merged" => AreqLandingState::Merged,
        "failed" => AreqLandingState::Failed,
        _ => AreqLandingState::Pending,
    };
    let via = match landing.via.as_deref() {
        Some("pull_request") => AreqLandingVia::PullRequest,
        _ => AreqLandingVia::LandQueue,
    };
    AreqLanding {
        state,
        repo: repo.to_string(),
        branch: landing.branch.clone(),
        via,
        url: landing.url.clone(),
        message: landing.message.clone(),
    }
}

/// Proposed first, newest proposal first; then by repository, namespace and
/// number; proposals without an id by title.
fn sort_entries(items: &mut [AreqEntry]) {
    items.sort_by(|a, b| {
        let proposed = |e: &AreqEntry| e.stage != AreqStage::Proposed;
        proposed(a)
            .cmp(&proposed(b))
            .then_with(|| b.proposed_at.cmp(&a.proposed_at))
            .then_with(|| a.repo.cmp(&b.repo))
            .then_with(|| a.namespace.cmp(&b.namespace))
            .then_with(|| number_of(a).cmp(&number_of(b)))
            .then_with(|| a.key.cmp(&b.key))
    });
}

fn number_of(entry: &AreqEntry) -> u64 {
    entry
        .id
        .as_deref()
        .and_then(crate::card::split_areq_id)
        .map_or(u64::MAX, |(_, n)| n)
}

fn provenance_wire(provenance: Provenance) -> AreqProvenance {
    match provenance {
        Provenance::Developer => AreqProvenance::Developer,
        Provenance::Agent => AreqProvenance::Agent,
    }
}

fn person_wire(person: &Person) -> AreqPerson {
    AreqPerson {
        person: person.person.clone(),
        role: person.role.clone(),
    }
}

fn approver_wire(approver: &Approver) -> AreqApprover {
    match approver {
        Approver::Person { person, role } => AreqApprover::Person(AreqPerson {
            person: person.clone(),
            role: role.clone(),
        }),
        Approver::Policy(policy) => AreqApprover::Policy {
            policy: policy.clone(),
        },
    }
}

fn override_wire(o: &Override) -> AreqOverride {
    AreqOverride {
        by: o.by.as_ref().map(person_wire),
        over: o.over.as_ref().map(person_wire),
        at: o.at.clone(),
        message: o.message.clone(),
    }
}

/// A digest of everything a client shows, so an unchanged ledger keeps its
/// revision across recomputations. The computation time and `stageSince`
/// are left out: a rebuild from scratch loses ages (the [`StageClock`]) but
/// must give the same ledger (`FM-AREQ40`). The stuck flag, which ages
/// decide, is kept, so a client sees it flip.
fn revision_of(items: &[AreqEntry], errors: &[AreqLedgerError]) -> String {
    let ageless: Vec<AreqEntry> = items
        .iter()
        .cloned()
        .map(|item| AreqEntry {
            stage_since: None,
            ..item
        })
        .collect();
    let mut hasher = Sha256::new();
    hasher.update(serde_json::to_vec(&ageless).unwrap_or_default());
    hasher.update(serde_json::to_vec(errors).unwrap_or_default());
    hasher.finalize().iter().take(12).map(|b| format!("{b:02x}")).collect()
}

/// The next free number in `namespace`: one above every number used by any
/// card on any ref of any repository, or assigned to any proposal.
pub fn next_number(input: &LedgerInput, namespace: &str) -> u64 {
    let from_cards = input
        .repos
        .iter()
        .flat_map(|r| {
            [r.unstable.as_ref(), r.mainline.as_ref(), r.release.as_ref()]
                .into_iter()
                .flatten()
                .chain(r.active.iter())
        })
        .flat_map(|t| t.tree.cards.iter())
        .filter(|(_, c)| c.namespace == namespace)
        .map(|(_, c)| c.number);
    let from_records = input
        .records
        .iter()
        .filter_map(|r| r.assigned_id.as_deref())
        .filter_map(crate::card::split_areq_id)
        .filter(|(ns, _)| *ns == namespace)
        .map(|(_, n)| n);
    from_cards.chain(from_records).max().unwrap_or(0) + 1
}

/// The `GET /api/v1/areqs` filters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AreqFilter {
    pub stages: Vec<AreqStage>,
    pub repo: Option<String>,
    pub conversation: Option<String>,
    pub undelivered: bool,
    /// Agent-added AREQs awaiting the operator's post-hoc review
    /// (`FM-AREQ50`, "Review stays possible").
    pub approved_by_policy: bool,
    /// AREQs whose card is on this branch.
    pub branch: Option<String>,
    pub stuck: bool,
    pub global: bool,
    pub query: Option<String>,
}

/// An agent-added AREQ the operator has not yet confirmed, edited into an
/// operator-stated one, or rejected: confirming rewrites it
/// `[origin:developer]`.
fn awaits_post_hoc_review(entry: &AreqEntry) -> bool {
    entry.provenance == Some(AreqProvenance::Agent)
        && !matches!(
            entry.stage,
            AreqStage::Rejected | AreqStage::Withdrawn | AreqStage::Superseded
        )
}

impl AreqFilter {
    pub fn matches(&self, entry: &AreqEntry) -> bool {
        (self.stages.is_empty() || self.stages.contains(&entry.stage))
            && self.repo.as_ref().is_none_or(|r| *r == entry.repo)
            && self
                .conversation
                .as_ref()
                .is_none_or(|c| entry.conversation_id.as_ref() == Some(c))
            && (!self.undelivered || entry.stage.is_undelivered())
            && (!self.approved_by_policy || awaits_post_hoc_review(entry))
            && self.branch.as_ref().is_none_or(|b| entry.branches.contains(b))
            && (!self.stuck || entry.stuck)
            && (!self.global || entry.global)
            && self.query.as_ref().is_none_or(|q| {
                let q = q.to_lowercase();
                [entry.id.as_deref().unwrap_or(""), &entry.title, &entry.text]
                    .iter()
                    .any(|field| field.to_lowercase().contains(&q))
            })
    }

    /// `ledger` with only the matching items; counts and revision unchanged.
    pub fn apply(&self, ledger: &AreqListResponse) -> AreqListResponse {
        AreqListResponse {
            items: ledger.items.iter().filter(|e| self.matches(e)).cloned().collect(),
            ..ledger.clone()
        }
    }
}
