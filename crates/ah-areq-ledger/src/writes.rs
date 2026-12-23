// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The AREQ writes (`specs/Manager-Agent.md` `FM-AREQ41`, `FM-AREQ50`,
//! § Approving, rewording and rejecting; `specs/CLI/manager.md`
//! § ah agent areq). There is no record store: each write is an edit of the
//! card in its governing spec file, prepared as one commit on a branch
//! `areq/<kind>-<id>` (`crate::spec_edit`) on top of the branch that holds
//! the card, or on top of the card's newest write not yet landed, so writes
//! made one after another land together. The ledger reads these branches,
//! so a write shows at once (`crate::ledger`), and `crate::landing` pushes
//! them the way the target branch takes spec edits.
//!
//! - [`decide`]: the operator's Approve, Reject and inline edit, and a
//!   Manager's Withdraw of its own proposal.
//! - [`propose`]: `ah agent areq propose` writes a new card.

use chrono::{DateTime, Utc};

use crate::card::{Card, Person, Provenance, StatusTag, split_areq_id};
use crate::card_edit::{
    CardStatus, EditError, NewCard, append_card_line, insert_card, retag_card, reword_card,
};
use crate::ledger::{LedgerInput, RefTree, RepoInput, next_number, writes_on};
use crate::ops::OpError;
use crate::spec_edit::{EditKind, branch_commit, branch_name, commit_on_new_branch, file_at};

/// A write prepared on its branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    pub kind: EditKind,
    pub repo: String,
    pub id: String,
    pub branch: String,
    pub commit: String,
    /// The branch the write lands on.
    pub target: String,
    /// What the write did, in one sentence (its commit message's body).
    pub what: String,
}

impl Prepared {
    /// The Manager Journal entry the write appends, so the Manager's next
    /// fork knows (`specs/Manager-Agent.md` § Approving, rewording and
    /// rejecting: "Each action appends a journal entry"; `CLI/manager.md`:
    /// `propose` "appends a journal entry naming the policy").
    pub fn journal_entry(&self) -> crate::journal::Entry {
        let key = format!("{}:{}", self.repo, self.id);
        crate::journal::Entry {
            title: format!("AREQ {}: {key}", self.kind.as_str()),
            scope: "repo".to_string(),
            campaign: None,
            repos: vec![self.repo.clone()],
            refs: vec![key, format!("branch:{}", self.branch)],
            body: vec![
                self.what.clone(),
                format!(
                    "Prepared on {} for {}; the ledger shows it now, and it lands when pushed (`ah agent areq land {}:{}`).",
                    self.branch, self.target, self.repo, self.id
                ),
            ],
        }
    }
}

/// What the operator (or, for [`Decision::Withdraw`], the proposing
/// Manager) decides about a card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Approve as worded or with `title`/`text` replaced; confirms an
    /// agent-added card the same way.
    Approve {
        by: Person,
        title: Option<String>,
        text: Option<String>,
    },
    /// `[status:rejected]`, with a dated reason line.
    Reject { reason: Option<String> },
    /// `[status:withdrawn]`, with a dated reason line.
    Withdraw { reason: Option<String> },
    /// Replace the card's title or text; its status stays.
    Edit {
        title: Option<String>,
        text: Option<String>,
    },
}

impl Decision {
    fn kind(&self) -> EditKind {
        match self {
            Decision::Approve { .. } => EditKind::Approve,
            Decision::Reject { .. } => EditKind::Reject,
            Decision::Withdraw { .. } => EditKind::Withdraw,
            Decision::Edit { .. } => EditKind::Edit,
        }
    }
}

/// A card located for a write: where it is and what its next commit builds
/// on.
struct Located<'a> {
    repo: &'a RepoInput,
    path: String,
    card: Card,
    /// The commit the write goes on top of: the card's newest write not yet
    /// landed, else the branch holding it.
    base: String,
    target: String,
}

/// Split a ledger key `<repo>:<ID>` or `<repo>:<ID>@<branch>`.
pub fn parse_key(key: &str) -> Result<(&str, &str, Option<&str>), OpError> {
    let (repo, rest) = key
        .split_once(':')
        .ok_or_else(|| OpError::Invalid(format!("`{key}` is not `<repo>:<ID>`")))?;
    let (id, branch) = match rest.split_once('@') {
        Some((id, branch)) => (id, Some(branch)),
        None => (rest, None),
    };
    let valid_repo = !repo.is_empty()
        && repo.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !repo.starts_with('.');
    if !valid_repo || split_areq_id(id).is_none() || branch.is_some_and(str::is_empty) {
        return Err(OpError::Invalid(format!(
            "`{key}` is not `<repo>:<NS>-AREQ<n>[@<branch>]`"
        )));
    }
    Ok((repo, id, branch))
}

fn find_repo<'a>(input: &'a LedgerInput, name: &str) -> Result<&'a RepoInput, OpError> {
    input
        .repos
        .iter()
        .find(|r| r.roles.name == name)
        .ok_or_else(|| OpError::NotFound(format!("repository `{name}`")))
}

/// The tree a write to `branch` (or, without one, to the agentic mainline)
/// builds on.
fn target_tree<'a>(repo: &'a RepoInput, branch: Option<&str>) -> Result<&'a RefTree, OpError> {
    match branch {
        None => repo.working().ok_or_else(|| {
            OpError::Conflict(format!(
                "repository `{}` has no branch to write to",
                repo.roles.name
            ))
        }),
        Some(branch) => repo
            .working()
            .into_iter()
            .chain(repo.active.iter())
            .find(|t| t.branch == branch)
            .ok_or_else(|| {
                OpError::Invalid(format!(
                    "`{branch}` is neither {}'s agentic mainline nor one of its active branches",
                    repo.roles.name
                ))
            }),
    }
}

fn same_req_id(a: &str, b: &str) -> bool {
    a == b || (split_areq_id(a).is_some() && split_areq_id(a) == split_areq_id(b))
}

fn locate<'a>(input: &'a LedgerInput, key: &str) -> Result<Located<'a>, OpError> {
    let (repo_name, id, branch) = parse_key(key)?;
    let repo = find_repo(input, repo_name)?;
    // The newest write on the card that has not landed yet, if any.
    let pending = writes_on(&repo.edits, id).into_iter().next().and_then(|edit| {
        let (path, card) = edit.tree.cards.iter().find(|(_, c)| same_req_id(&c.id, id))?;
        Some((edit, path.clone(), card.clone()))
    });
    let tree = target_tree(repo, branch).ok();
    let on_tree = tree.and_then(|t| {
        t.tree
            .cards
            .iter()
            .find(|(_, c)| same_req_id(&c.id, id))
            .map(|(p, c)| (t, p.clone(), c.clone()))
    });
    match (pending, on_tree) {
        // A write not yet landed: the next one stacks on it.
        (Some((edit, path, card)), on_tree)
            if on_tree.as_ref().is_none_or(|(_, _, base)| *base != card) =>
        {
            Ok(Located {
                repo,
                path,
                card,
                base: edit.commit.clone(),
                target: edit
                    .target
                    .clone()
                    .or_else(|| tree.map(|t| t.branch.clone()))
                    .unwrap_or_default(),
            })
        }
        (_, Some((tree, path, card))) => Ok(Located {
            repo,
            path,
            card,
            base: tree.commit.clone(),
            target: tree.branch.clone(),
        }),
        _ => Err(OpError::NotFound(key.to_string())),
    }
}

fn edit_error(error: EditError) -> OpError {
    match error {
        EditError::NoCard(id) => OpError::NotFound(id),
        EditError::Exists(id) => OpError::Conflict(format!("`{id}` is already a card")),
        EditError::Invalid(message) => OpError::Invalid(message),
    }
}

/// A stage name for a refusal's message.
fn stage_name(card: &Card) -> &'static str {
    match &card.tag {
        Some(StatusTag::Proposed) => "proposed",
        Some(StatusTag::Approved) | None => "approved",
        Some(StatusTag::Rejected) => "rejected",
        Some(StatusTag::Withdrawn) => "withdrawn",
        Some(StatusTag::Superseded(_)) => "superseded",
    }
}

fn is_proposed(card: &Card) -> bool {
    card.tag == Some(StatusTag::Proposed)
}

/// An agent-added card awaiting the operator's post-hoc review
/// (`FM-AREQ50`): the operator may confirm, edit or reject it.
fn is_agent_added(card: &Card) -> bool {
    card.tag == Some(StatusTag::Approved) && card.marks.provenance == Some(Provenance::Agent)
}

/// A free branch name for `kind` on `id` in `repo`: `areq/<kind>-<id>`,
/// else with `-2`, `-3`, … appended.
fn free_branch(repo: &RepoInput, kind: EditKind, id: &str) -> String {
    let base = branch_name(kind, id);
    let taken = |name: &str| {
        branch_commit(&repo.roles.path, name).is_some()
            || repo.edits.iter().any(|e| e.branch == name)
    };
    if !taken(&base) {
        return base;
    }
    (2..).map(|n| format!("{base}-{n}")).find(|name| !taken(name)).unwrap_or(base)
}

/// The commit message of a write: what it does, then the trailers the
/// ledger reads (`Areq-Target:`, `Areq-By:`).
fn message(kind: EditKind, id: &str, title: &str, why: &str, target: &str, by: &str) -> String {
    format!(
        "spec(areq): {} {id}: {title}\n\n{why}\n\nAreq-Target: {target}\nAreq-By: {by}\n",
        kind.as_str()
    )
}

/// The `YYYY-MM-DD` of `now`.
fn day(now: DateTime<Utc>) -> String {
    now.format("%Y-%m-%d").to_string()
}

/// Prepare `decision` on the card `key`, made by `by` (the operator's
/// person, or the Manager's handle for a withdrawal).
pub fn decide(
    input: &LedgerInput,
    key: &str,
    decision: Decision,
    by: &str,
    now: DateTime<Utc>,
) -> Result<Prepared, OpError> {
    let located = locate(input, key)?;
    let card = &located.card;
    let id = card.id.clone();
    let repo_path = &located.repo.roles.path;
    let spec = file_at(repo_path, &located.base, &located.path)
        .ok_or_else(|| OpError::NotFound(format!("{} at {}", located.path, located.base)))?;
    let refuse = |what: &str| OpError::Conflict(format!("`{key}` is {}; {what}", stage_name(card)));
    let (edited, why) = match &decision {
        Decision::Approve {
            by: person,
            title,
            text,
        } => {
            if !is_proposed(card) && !is_agent_added(card) {
                return Err(refuse(
                    "only a proposed or agent-added AREQ can be approved",
                ));
            }
            let reworded = if title.is_some() || text.is_some() {
                reword_card(&spec, &id, title.as_deref(), text.as_deref()).map_err(edit_error)?
            } else {
                spec
            };
            let edited = retag_card(
                &reworded,
                &id,
                &CardStatus::ApprovedByOperator(person.clone()),
            )
            .map_err(edit_error)?;
            let why = if is_agent_added(card) {
                format!(
                    "The operator confirmed {id}, which an agent approved under the approval policy."
                )
            } else {
                format!("The operator approved {id} in the changes sidebar.")
            };
            (edited, why)
        }
        Decision::Reject { reason } | Decision::Withdraw { reason } => {
            let withdraw = matches!(decision, Decision::Withdraw { .. });
            if withdraw && !is_proposed(card) {
                return Err(refuse("only a proposed AREQ can be withdrawn"));
            }
            if !withdraw && !is_proposed(card) && !is_agent_added(card) {
                return Err(refuse(
                    "only a proposed or agent-added AREQ can be rejected",
                ));
            }
            let (status, prefix) = if withdraw {
                (CardStatus::Withdrawn, crate::card::WITHDRAWN_LINE)
            } else {
                (CardStatus::Rejected, crate::card::REJECTED_LINE)
            };
            let retagged = retag_card(&spec, &id, &status).map_err(edit_error)?;
            let reason = reason.as_deref().map(str::trim).filter(|r| !r.is_empty());
            let line = match reason {
                Some(reason) => format!("{prefix} {}: {}", day(now), reason.replace('\n', " ")),
                None => format!("{prefix} {}", day(now)),
            };
            let edited = append_card_line(&retagged, &id, &line).map_err(edit_error)?;
            let why = match (withdraw, reason) {
                (true, Some(r)) => format!("Its proposer withdrew {id}: {r}"),
                (true, None) => format!("Its proposer withdrew {id}."),
                (false, Some(r)) => format!("The operator rejected {id}: {r}"),
                (false, None) => format!("The operator rejected {id}."),
            };
            (edited, why)
        }
        Decision::Edit { title, text } => {
            if title.is_none() && text.is_none() {
                return Err(OpError::Invalid(
                    "nothing to edit: give a title or a text".into(),
                ));
            }
            if !is_proposed(card) && !is_agent_added(card) {
                return Err(refuse("only a proposed or agent-added AREQ can be edited"));
            }
            let edited =
                reword_card(&spec, &id, title.as_deref(), text.as_deref()).map_err(edit_error)?;
            (edited, format!("The operator edited {id} inline."))
        }
    };
    let kind = decision.kind();
    let branch = free_branch(located.repo, kind, &id);
    let title = crate::card::parse_cards(&edited)
        .into_iter()
        .find(|c| same_req_id(&c.id, &id))
        .map_or_else(|| card.title.clone(), |c| c.title);
    let commit = commit_on_new_branch(
        repo_path,
        &located.base,
        &located.path,
        &edited,
        &branch,
        &message(kind, &id, &title, &why, &located.target, by),
        now,
    )
    .map_err(OpError::Io)?;
    Ok(Prepared {
        kind,
        repo: located.repo.roles.name.clone(),
        id,
        branch,
        commit,
        target: located.target,
        what: why,
    })
}

/// What `ah agent areq propose` writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewProposal {
    pub repo: String,
    /// The governing spec file, from the repository root.
    pub spec: String,
    /// An active branch; `None` writes to the agentic mainline.
    pub branch: Option<String>,
    /// The namespace; `None` takes the one most cards of the spec file use.
    pub namespace: Option<String>,
    pub title: String,
    pub text: String,
    /// The operator's words it came from (`--origin`).
    pub words: String,
    /// The conversation it was proposed in.
    pub conversation: Option<String>,
    /// [`CardStatus::Proposed`] or [`CardStatus::ApprovedByPolicy`].
    pub status: CardStatus,
    /// The proposing Manager's handle.
    pub by: String,
    /// The approval policy in force (`[areq-ledger] approval`), named in the
    /// journal entry the proposal appends.
    pub policy: Option<String>,
}

/// The namespace most cards of `spec` use, ties to the alphabetically first.
fn namespace_of(spec: &str) -> Option<String> {
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for card in crate::card::parse_cards(spec) {
        *counts.entry(card.namespace).or_default() += 1;
    }
    counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)))
        .map(|(ns, _)| ns)
}

/// Prepare a new card: the next free number of its namespace, written into
/// its spec file on the target branch (`FM-AREQ41`).
pub fn propose(
    input: &LedgerInput,
    proposal: NewProposal,
    now: DateTime<Utc>,
) -> Result<Prepared, OpError> {
    if proposal.title.trim().is_empty() || proposal.text.trim().is_empty() {
        return Err(OpError::Invalid(
            "a proposal needs a title and a text".into(),
        ));
    }
    if proposal.words.trim().is_empty() {
        return Err(OpError::Invalid(
            "a proposal names the operator's words it came from (--origin)".into(),
        ));
    }
    if !matches!(
        proposal.status,
        CardStatus::Proposed | CardStatus::ApprovedByPolicy(_)
    ) {
        return Err(OpError::Invalid(
            "a proposal is written proposed or approved by policy".into(),
        ));
    }
    // The number is the next over everything read: a repository that failed
    // to read may hold a higher one.
    if !input.errors.is_empty() {
        let reasons: Vec<String> = input
            .errors
            .iter()
            .map(|e| {
                format!(
                    "{}: {}",
                    e.repo.as_deref().unwrap_or("workspace"),
                    e.message
                )
            })
            .collect();
        return Err(OpError::Conflict(format!(
            "the workspace could not be read completely, so no AREQ number can be assigned safely: {}",
            reasons.join("; ")
        )));
    }
    let repo = find_repo(input, &proposal.repo)?;
    let tree = target_tree(repo, proposal.branch.as_deref())?;
    let spec = file_at(&repo.roles.path, &tree.commit, &proposal.spec)
        .ok_or_else(|| OpError::NotFound(format!("{} on {}", proposal.spec, tree.branch)))?;
    let namespace = match &proposal.namespace {
        Some(ns) if split_areq_id(&format!("{ns}-REQ1")).is_some() => ns.clone(),
        Some(ns) => return Err(OpError::Invalid(format!("bad namespace `{ns}`"))),
        None => namespace_of(&spec).ok_or_else(|| {
            OpError::Invalid(format!(
                "{} has no AREQ cards to take a namespace from; give --namespace",
                proposal.spec
            ))
        })?,
    };
    let id = format!("{namespace}-REQ{}", next_number(input, &namespace));
    let origin = match &proposal.conversation {
        Some(conversation) => format!("operator, {}, conversation {conversation}", day(now)),
        None => format!("operator, {}", day(now)),
    };
    let card = NewCard {
        id: id.clone(),
        title: proposal.title.trim().to_string(),
        status: proposal.status.clone(),
        origin,
        words: Some(proposal.words.trim().to_string()),
        text: proposal.text.trim().to_string(),
    };
    let edited = insert_card(&spec, &card).map_err(edit_error)?;
    let branch = free_branch(repo, EditKind::Propose, &id);
    let why = match &proposal.status {
        CardStatus::ApprovedByPolicy(policy) => {
            format!("A Manager added {id}, approved under the approval policy `{policy}`.")
        }
        _ => match &proposal.policy {
            Some(policy) => format!(
                "A Manager proposed {id} under the approval policy `{policy}`; it waits for the operator."
            ),
            None => format!("A Manager proposed {id}; it waits for the operator."),
        },
    };
    let commit = commit_on_new_branch(
        &repo.roles.path,
        &tree.commit,
        &proposal.spec,
        &edited,
        &branch,
        &message(
            EditKind::Propose,
            &id,
            &card.title,
            &why,
            &tree.branch,
            &proposal.by,
        ),
        now,
    )
    .map_err(OpError::Io)?;
    Ok(Prepared {
        kind: EditKind::Propose,
        repo: repo.roles.name.clone(),
        id,
        branch,
        commit,
        target: tree.branch.clone(),
        what: why,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_parse_with_an_optional_branch_and_refuse_path_tricks() {
        assert_eq!(
            parse_key("agent-harbor:FM-AREQ39").unwrap(),
            ("agent-harbor", "FM-AREQ39", None)
        );
        assert_eq!(
            parse_key("agent-harbor:FM-AREQ51@manager-ux").unwrap(),
            ("agent-harbor", "FM-AREQ51", Some("manager-ux"))
        );
        for bad in [
            "proposal:x",
            "../x:FM-AREQ1",
            "repo:FM-AREQ",
            "nocolon",
            ".git:A-AREQ1",
            "r:A-AREQ1@",
        ] {
            assert!(parse_key(bad).is_err(), "{bad}");
        }
    }
}
