// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Initiatives and their campaigns, for the home tree's second group
//! (`specs/WebUI-PRD.md` `WHOME-AREQ2` item 2: "one node per initiative,
//! each showing one progress indicator per milestones campaign in it").
//!
//! No spec says yet where an initiative is declared. Until one does
//! (ux-ledger Q5), a campaign is a `.milestones.org` plan, read at its
//! repository's unstable branch (or mainline), and an initiative is either
//! the plans whose `* Document` carries the same `:initiative:`, or one plan
//! alone. A campaign's state is computed from its milestones, since most
//! plans keep no document `:status:`. Computed from files, no model call
//! (`FM-AREQ11`).

use std::collections::BTreeMap;

use ah_rest_api_contract::areq_ledger::{
    AreqListResponse, Campaign, CampaignState, Initiative, InitiativeListResponse,
};
use chrono::{DateTime, Utc};

use crate::ledger::LedgerInput;
use crate::milestones::{COMPLETED_STATUS, Milestone, PlanDoc};

/// A plan's document `:status:` values that end it whatever its milestones say.
const DONE_PLAN_STATUSES: &[&str] = &["completed", "done", "retired"];
/// Milestone statuses that mean nothing has started.
const NOT_STARTED_STATUSES: &[&str] = &["planned", "unknown", "draft", "proposed"];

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

/// Every initiative of the workspace. `ledger` adds the sessions working on
/// a campaign's milestones and each initiative's undelivered AREQs.
pub fn initiatives(
    input: &LedgerInput,
    ledger: &AreqListResponse,
    now: DateTime<Utc>,
) -> InitiativeListResponse {
    let mut groups: BTreeMap<String, (String, Vec<Campaign>)> = BTreeMap::new();
    for repo in &input.repos {
        let Some(tree) = repo.unstable.as_ref().or(repo.mainline.as_ref()) else {
            continue;
        };
        for (path, doc) in &tree.tree.plans {
            let milestones: Vec<&Milestone> = tree
                .tree
                .milestones
                .iter()
                .filter(|(file, _)| file == path)
                .map(|(_, m)| m)
                .collect();
            let completed = milestones.iter().filter(|m| m.status == COMPLETED_STATUS).count();
            let current = doc
                .current_milestone
                .clone()
                .or_else(|| milestones.iter().find(|m| !m.is_completed()).map(|m| m.id.clone()));
            let mut sessions: Vec<String> = ledger
                .items
                .iter()
                .filter(|e| {
                    e.milestones.iter().any(|m| m.repo == repo.roles.name && m.file == *path)
                })
                .flat_map(|e| e.sessions.iter().cloned())
                .collect();
            sessions.sort();
            sessions.dedup();
            let id = format!("{}:{path}", repo.roles.name);
            let title = if doc.title.is_empty() {
                path.clone()
            } else {
                doc.title.clone()
            };
            let campaign = Campaign {
                id: id.clone(),
                title: title.clone(),
                repo: repo.roles.name.clone(),
                plan_path: path.clone(),
                branch: tree.branch.clone(),
                state: campaign_state(doc, &milestones),
                milestones_completed: completed as u64,
                milestones_total: milestones.len() as u64,
                current_milestone: current,
                manager: doc.manager.clone(),
                session_ids: sessions,
            };
            let (key, group_title) = match &doc.initiative {
                Some(name) => (format!("initiative:{name}"), name.clone()),
                None => (id, title),
            };
            groups.entry(key).or_insert_with(|| (group_title, Vec::new())).1.push(campaign);
        }
    }

    let mut items: Vec<Initiative> = groups
        .into_iter()
        .map(|(id, (title, campaigns))| {
            let state = if campaigns.iter().any(|c| c.state == CampaignState::Running) {
                CampaignState::Running
            } else if campaigns.iter().all(|c| c.state == CampaignState::Completed) {
                CampaignState::Completed
            } else {
                CampaignState::Planned
            };
            let name = id.strip_prefix("initiative:");
            let undelivered_areqs = ledger
                .items
                .iter()
                .filter(|e| e.stage.is_undelivered())
                .filter(|e| match (name, &e.initiative) {
                    (Some(name), Some(initiative)) => initiative == name,
                    _ => false,
                })
                .count() as u64;
            Initiative {
                id,
                title,
                state,
                campaigns,
                undelivered_areqs,
            }
        })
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
    InitiativeListResponse {
        computed_at: now,
        items,
    }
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
