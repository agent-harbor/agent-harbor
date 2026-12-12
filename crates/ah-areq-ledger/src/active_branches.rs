// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Active branches and their campaigns (`specs/Manager-Agent.md` `FM-AREQ43`,
//! "Active branches"; `specs/REST-Service/API.md` § Active branches), for the
//! home tree and the dashboard.
//!
//! A campaign is one `.milestones.org` plan. It belongs to the branch its
//! `* Document` names with `:landing_branch:`, else to its repository's
//! agentic mainline, and is read on that branch where the repository has it
//! (else on the agentic mainline). The same branch name across repositories
//! is one active branch. A campaign's state is computed from its milestones,
//! since most plans keep no document `:status:`. Computed from files, no
//! model call (`FM-AREQ11`).

use std::collections::BTreeMap;

use ah_rest_api_contract::areq_ledger::{
    ActiveBranch, ActiveBranchListResponse, AreqListResponse, Campaign, CampaignState,
};
use chrono::{DateTime, Utc};

use crate::ledger::{LedgerInput, RefTree, RepoInput};
use crate::milestones::{COMPLETED_STATUS, Milestone, PlanDoc};

/// A plan's document `:status:` values that end it whatever its milestones say.
const DONE_PLAN_STATUSES: &[&str] = &["completed", "done", "retired"];
/// Milestone statuses that mean nothing has started.
const NOT_STARTED_STATUSES: &[&str] = &["planned", "unknown", "draft", "proposed"];

/// Which branches `GET /api/v1/active-branches` lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BranchStates {
    /// Branches with a running or planned campaign or a live session.
    #[default]
    Active,
    All,
}

fn campaign_state(doc: &PlanDoc, milestones: &[&Milestone]) -> CampaignState {
    let done_plan = doc.status.as_deref().is_some_and(|s| DONE_PLAN_STATUSES.contains(&s));
    if done_plan || (!milestones.is_empty() && milestones.iter().all(|m| m.is_completed())) {
        return CampaignState::Completed;
    }
    if milestones.iter().any(|m| !NOT_STARTED_STATUSES.contains(&m.status.as_str())) {
        CampaignState::Running
    } else {
        CampaignState::Planned
    }
}

/// One plan of a repository, read on the tree that represents it.
pub struct PlanAt<'a> {
    pub path: &'a str,
    pub doc: &'a PlanDoc,
    pub tree: &'a RefTree,
    /// The branch it lands on: `:landing_branch:`, else the agentic mainline.
    pub landing: String,
}

/// Every plan of `repo`, each once: on its landing branch where the
/// repository has that branch, else on the agentic mainline, else on the
/// active branch that holds it.
pub fn plans_of(repo: &RepoInput) -> Vec<PlanAt<'_>> {
    let working = repo.working();
    let mut found: BTreeMap<&str, PlanAt<'_>> = BTreeMap::new();
    for tree in working.into_iter().chain(repo.active.iter()) {
        for (path, doc) in &tree.tree.plans {
            let landing = doc
                .landing_branch
                .clone()
                .unwrap_or_else(|| working.map_or(tree.branch.clone(), |w| w.branch.clone()));
            let candidate = PlanAt {
                path,
                doc,
                tree,
                landing,
            };
            let better = match found.get(path.as_str()) {
                None => true,
                // The version on the branch it declares wins.
                Some(current) => {
                    current.tree.branch != current.landing && tree.branch == candidate.landing
                }
            };
            if better {
                found.insert(path, candidate);
            }
        }
    }
    found.into_values().collect()
}

/// Every active branch of the workspace. `ledger` adds the sessions working
/// on a campaign's milestones and each branch's undelivered AREQs.
pub fn active_branches(
    input: &LedgerInput,
    ledger: &AreqListResponse,
    now: DateTime<Utc>,
    states: BranchStates,
) -> ActiveBranchListResponse {
    let mut groups: BTreeMap<String, Vec<Campaign>> = BTreeMap::new();
    for repo in &input.repos {
        for plan in plans_of(repo) {
            let milestones: Vec<&Milestone> = plan
                .tree
                .tree
                .milestones
                .iter()
                .filter(|(file, _)| file == plan.path)
                .map(|(_, m)| m)
                .collect();
            let completed = milestones.iter().filter(|m| m.status == COMPLETED_STATUS).count();
            let deliverables_total: u64 =
                milestones.iter().map(|m| u64::from(m.deliverables_total)).sum();
            let deliverables_done: u64 =
                milestones.iter().map(|m| u64::from(m.deliverables_done)).sum();
            let current =
                plan.doc.current_milestone.clone().or_else(|| {
                    milestones.iter().find(|m| !m.is_completed()).map(|m| m.id.clone())
                });
            let mut sessions: Vec<String> = ledger
                .items
                .iter()
                .filter(|e| {
                    e.milestones.iter().any(|m| m.repo == repo.roles.name && m.file == plan.path)
                })
                .flat_map(|e| e.sessions.iter().cloned())
                .collect();
            sessions.sort();
            sessions.dedup();
            let title = if plan.doc.title.is_empty() {
                plan.path.to_string()
            } else {
                plan.doc.title.clone()
            };
            groups.entry(plan.landing.clone()).or_default().push(Campaign {
                id: format!("{}:{}", repo.roles.name, plan.path),
                title,
                repo: repo.roles.name.clone(),
                plan_path: plan.path.to_string(),
                branch: plan.tree.branch.clone(),
                state: campaign_state(plan.doc, &milestones),
                milestones_completed: completed as u64,
                milestones_total: milestones.len() as u64,
                // Sent only for a plan with deliverables; without them the
                // WebUI counts milestones.
                deliverables_completed: (deliverables_total > 0).then_some(deliverables_done),
                deliverables_total: (deliverables_total > 0).then_some(deliverables_total),
                current_milestone: current,
                manager: plan.doc.manager.clone(),
                session_ids: sessions,
            });
        }
    }
    // A branch a live session works on is active with no plan of its own.
    for branch in &input.session_branches {
        groups.entry(branch.clone()).or_default();
    }

    let mut items: Vec<ActiveBranch> = groups
        .into_iter()
        .map(|(branch, campaigns)| {
            let live = input.session_branches.contains(&branch);
            let state = if live || campaigns.iter().any(|c| c.state == CampaignState::Running) {
                CampaignState::Running
            } else if campaigns.iter().all(|c| c.state == CampaignState::Completed) {
                CampaignState::Completed
            } else {
                CampaignState::Planned
            };
            let undelivered_areqs = ledger
                .items
                .iter()
                .filter(|e| e.stage.is_undelivered())
                .filter(|e| e.active_branch.as_deref() == Some(branch.as_str()))
                .count() as u64;
            ActiveBranch {
                id: format!("branch:{branch}"),
                title: branch,
                state,
                campaigns,
                undelivered_areqs,
            }
        })
        .filter(|b| states == BranchStates::All || b.state != CampaignState::Completed)
        .collect();
    // Running first, then planned, then completed; by title within each.
    items.sort_by(|a, b| {
        let rank = |s: CampaignState| match s {
            CampaignState::Running => 0,
            CampaignState::Planned => 1,
            CampaignState::Completed => 2,
        };
        rank(a.state).cmp(&rank(b.state)).then_with(|| a.title.cmp(&b.title))
    });
    ActiveBranchListResponse {
        computed_at: now,
        items,
    }
}

/// The branches the ledger reads besides the agentic mainlines, from the
/// plans on `trees`: every `:landing_branch:` whose plans are not all
/// completed. The workspace reader calls it until no new branch appears.
pub fn declared_branches<'a>(
    trees: impl IntoIterator<Item = &'a RefTree>,
) -> std::collections::BTreeSet<String> {
    let mut branches = std::collections::BTreeSet::new();
    for tree in trees {
        for (path, doc) in &tree.tree.plans {
            let Some(branch) = &doc.landing_branch else {
                continue;
            };
            let milestones: Vec<&Milestone> = tree
                .tree
                .milestones
                .iter()
                .filter(|(file, _)| file == path)
                .map(|(_, m)| m)
                .collect();
            if campaign_state(doc, &milestones) != CampaignState::Completed {
                branches.insert(branch.clone());
            }
        }
    }
    branches
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn milestone(status: &str) -> Milestone {
        Milestone {
            id: "M".into(),
            title: "t".into(),
            status: status.into(),
            cites: BTreeSet::new(),
            review_passed: false,
            deliverables_done: 0,
            deliverables_total: 0,
            depends_on: Vec::new(),
            requires: Vec::new(),
        }
    }

    #[test]
    fn campaign_state_follows_milestones_unless_the_plan_is_done() {
        let doc = PlanDoc::default();
        let (planned, running, done) = (
            milestone("planned"),
            milestone("in_progress"),
            milestone("completed"),
        );
        assert_eq!(
            campaign_state(&doc, &[&planned, &planned]),
            CampaignState::Planned
        );
        assert_eq!(
            campaign_state(&doc, &[&done, &planned]),
            CampaignState::Running
        );
        assert_eq!(campaign_state(&doc, &[&running]), CampaignState::Running);
        assert_eq!(
            campaign_state(&doc, &[&done, &done]),
            CampaignState::Completed
        );
        assert_eq!(campaign_state(&doc, &[]), CampaignState::Planned);
        let retired = PlanDoc {
            status: Some("retired".into()),
            ..PlanDoc::default()
        };
        assert_eq!(
            campaign_state(&retired, &[&planned]),
            CampaignState::Completed
        );
    }
}
