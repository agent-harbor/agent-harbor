// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The contraction admission offers for a launch from a named starting point
//! (`specs/Named-Starting-Points.md` § "Eligibility at admission (NSP5)";
//! campaign milestone NSP5, serving NSP-AREQ6).
//!
//! When the launch's agent is not admissible on every repository of the
//! starting point's closure, admission offers the **largest remaining
//! selection** that satisfies every remaining repository's
//! `[repo.llm-policy]` and keeps the dependency closure closed, instead of
//! refusing. Admissibility is decided by the repository LLM policy resolver
//! of RAR3 ([`resolve_session_llm_policy`]), which this module calls and
//! never reimplements:
//!
//! - a selection `S` is admissible by policy when the resolver, with every
//!   closure repository outside `S` parked, binds an account of the agent;
//! - for each configured account `a` of the agent, `C(a)` is the set of
//!   closure repositories the resolver admits `a` on, one repository at a
//!   time. Any admissible `S` binds some account `b`, every repository of
//!   `S` permits `b`, so `S ⊆ C(b)`: the largest `C(a)` (that the resolver
//!   also admits as a whole) is a maximal admissible selection, and no
//!   admissible selection strictly contains it;
//! - the offer is that largest `C(a)` (ties: the account configured first).
//!   If a repository it keeps depends on one it removes, nothing is offered:
//!   the launch is refused naming each `repository → dependency` edge (no
//!   silent partial view, and no dependent is dropped to close it).
//!
//! History exposure is not decided here: the inherited
//! `HistoryExposedRepos(S)` of a fork or seeded continuation is governed
//! whatever the contraction removes, so admission resolves the policy of the
//! offered selection *with* the inherited history afterwards (RAR3's
//! `ExecutionContract::apply_repo_llm_policy`), which refuses a transcript
//! that has seen a repository the offer removes.

use std::collections::{BTreeMap, BTreeSet};

use crate::session_policy::{RepoLlmPolicyInputs, resolve_session_llm_policy};

/// One repository of a starting point's closure and the closure
/// repositories it depends on (the materializer's plan).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfferRepository {
    /// The repository id.
    pub id: String,
    /// The ids of the repositories it depends on.
    pub depends_on: Vec<String>,
}

/// What admission offers: the selection to keep and why each other
/// repository is removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContractionOffer {
    /// The repositories the session keeps, sorted.
    pub remaining: Vec<String>,
    /// Each removed repository and why it is removed.
    pub removed: BTreeMap<String, String>,
    /// The account the selection was offered for (`agent:label`), when the
    /// full closure was not admissible.
    pub account: Option<String>,
}

impl ContractionOffer {
    /// Whether the offer keeps the whole closure.
    pub fn is_full(&self) -> bool {
        self.removed.is_empty()
    }

    /// The removed repositories, sorted.
    pub fn removed_repositories(&self) -> Vec<String> {
        self.removed.keys().cloned().collect()
    }

    /// One line naming what is removed and why, for the contraction record's
    /// `reason`.
    pub fn summary(&self) -> String {
        let account = self.account.as_deref().unwrap_or("the agent's accounts");
        format!(
            "admission: the agent is not admissible on {} under the repository LLM policy; \
             the largest admissible selection keeps {} for account {account}",
            self.removed_repositories().join(", "),
            self.remaining.join(", ")
        )
    }
}

/// Why admission offers nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OfferRefusal {
    /// No repository of the closure admits any account of the agent; the
    /// resolver's refusal of the full closure.
    NoAdmissibleSelection {
        /// The resolver's refusal.
        reason: String,
    },
    /// The largest selection admissible by policy keeps a repository that
    /// depends on one it removes.
    CutsDependency {
        /// The selection that would have been offered.
        offer: ContractionOffer,
        /// Each cut edge, `repository → dependency`, sorted.
        edges: Vec<String>,
    },
}

/// The dependency edges from a repository of `kept` to a closure repository
/// outside it, as `repository → dependency`, sorted.
pub fn cut_edges(closure: &[OfferRepository], kept: &BTreeSet<String>) -> Vec<String> {
    let ids: BTreeSet<&String> = closure.iter().map(|repo| &repo.id).collect();
    let mut edges: Vec<String> = closure
        .iter()
        .filter(|repo| kept.contains(&repo.id))
        .flat_map(|repo| {
            repo.depends_on
                .iter()
                .filter(|dependency| ids.contains(dependency) && !kept.contains(*dependency))
                .map(move |dependency| format!("{} → {dependency}", repo.id))
        })
        .collect();
    edges.sort();
    edges.dedup();
    edges
}

/// `inputs` over `closure` with every repository outside `kept` parked, no
/// inherited history, and `account` (when given) requested.
fn selection_inputs(
    inputs: &RepoLlmPolicyInputs,
    closure: &[OfferRepository],
    kept: &BTreeSet<String>,
    account: Option<&str>,
) -> RepoLlmPolicyInputs {
    let mut selection = inputs.clone();
    selection.parked = closure
        .iter()
        .map(|repo| repo.id.clone())
        .filter(|id| !kept.contains(id))
        .collect();
    selection.history_exposed = Vec::new();
    selection.requested_account = account.map(str::to_string);
    selection
}

/// Whether the RAR3 resolver admits `kept` (with `account` requested, when
/// given); the refusal text when it does not.
fn admits(
    inputs: &RepoLlmPolicyInputs,
    closure: &[OfferRepository],
    kept: &BTreeSet<String>,
    account: Option<&str>,
    agent: Option<&str>,
) -> Result<(), String> {
    resolve_session_llm_policy(
        &selection_inputs(inputs, closure, kept, account),
        None,
        agent,
    )
    .map(|_| ())
    .map_err(|error| error.to_string())
}

/// The selection admission offers for `agent` over `closure`
/// (see the module documentation). `inputs` carries the closure
/// repositories' policy layers, the routing layers and the configured
/// accounts; its parked set, history and requested account are ignored.
pub fn offer_contraction(
    closure: &[OfferRepository],
    inputs: &RepoLlmPolicyInputs,
    agent: Option<&str>,
) -> Result<ContractionOffer, OfferRefusal> {
    let all: BTreeSet<String> = closure.iter().map(|repo| repo.id.clone()).collect();
    let full = admits(inputs, closure, &all, None, agent);
    if full.is_ok() {
        return Ok(ContractionOffer {
            remaining: all.into_iter().collect(),
            removed: BTreeMap::new(),
            account: None,
        });
    }
    let full_refusal = full.err().unwrap_or_default();

    // One candidate per configured account of the agent, in configured
    // (preference) order: the closure repositories that admit it alone.
    let mut best: Option<(BTreeSet<String>, BTreeMap<String, String>, String)> = None;
    for account in inputs
        .configured_accounts
        .iter()
        .filter(|account| agent.is_none_or(|agent| account.agent == agent))
    {
        let token = account.qualified();
        let mut kept = BTreeSet::new();
        let mut removed = BTreeMap::new();
        for repo in closure {
            let alone = BTreeSet::from([repo.id.clone()]);
            match admits(inputs, closure, &alone, Some(&token), agent) {
                Ok(()) => {
                    kept.insert(repo.id.clone());
                }
                Err(refusal) => {
                    removed.insert(
                        repo.id.clone(),
                        format!(
                            "its repository LLM policy does not admit account {token} of the \
                             agent ({refusal})"
                        ),
                    );
                }
            }
        }
        // Each repository admits the account alone; the resolver must also
        // admit them together (routing rules may combine).
        if kept.is_empty() || admits(inputs, closure, &kept, Some(&token), agent).is_err() {
            continue;
        }
        if best.as_ref().is_none_or(|(chosen, _, _)| kept.len() > chosen.len()) {
            best = Some((kept, removed, token));
        }
    }
    let Some((kept, removed, account)) = best else {
        return Err(OfferRefusal::NoAdmissibleSelection {
            reason: full_refusal,
        });
    };
    let edges = cut_edges(closure, &kept);
    let offer = ContractionOffer {
        remaining: kept.into_iter().collect(),
        removed,
        account: Some(account),
    };
    if !edges.is_empty() {
        return Err(OfferRefusal::CutsDependency { offer, edges });
    }
    Ok(offer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(id: &str, depends_on: &[&str]) -> OfferRepository {
        OfferRepository {
            id: id.to_string(),
            depends_on: depends_on.iter().map(|d| d.to_string()).collect(),
        }
    }

    /// Cut edges name only closure repositories outside the kept set, sorted.
    #[test]
    fn cut_edges_name_each_kept_repository_and_removed_dependency() {
        let closure = [
            repo("app", &["lib", "ext"]),
            repo("lib", &[]),
            repo("tool", &["lib"]),
        ];
        let kept = BTreeSet::from(["app".to_string(), "tool".to_string()]);
        assert_eq!(cut_edges(&closure, &kept), vec!["app → lib", "tool → lib"]);
        let closed = BTreeSet::from(["app".to_string(), "lib".to_string()]);
        assert!(cut_edges(&closure, &closed).is_empty());
    }
}
