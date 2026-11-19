// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The writes to AREQ records: a Manager proposes, tracks and withdraws
//! (`ah agent areq`); the operator rewords, approves and rejects (the
//! changes sidebar, `specs/Manager-Agent.md` § Approving, rewording and
//! rejecting). Each is a record file written under `.ah/areqs`, and the
//! ledger shows it at its next computation, since it reads the records.
//!
//! Approval records the operator's decision and the number it assigns. It
//! does not touch any spec file: the spec edit lands separately
//! (`crate::landing`), through the landing queue or a pull request.

use std::collections::HashMap;
use std::path::Path;

use ah_rest_api_contract::areq_ledger::AreqStage;
use chrono::{DateTime, Utc};

use crate::card::split_areq_id;
use crate::ledger::{LedgerInput, next_number};
use crate::record::{
    AreqRecord, RecordKey, RecordLanding, RecordState, read_record, slugify, write_record,
};

/// Why a record operation was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OpError {
    #[error("no AREQ `{0}`")]
    NotFound(String),
    /// The AREQ is not in a stage that allows the operation.
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Io(String),
}

/// Parse a ledger key into a record key: `proposal:<slug>` or `<repo>:<ID>`.
pub fn record_key(ledger_key: &str) -> Result<RecordKey, OpError> {
    let (head, tail) = ledger_key.split_once(':').ok_or_else(|| {
        OpError::Invalid(format!(
            "`{ledger_key}` is not `<repo>:<ID>` or `proposal:<slug>`"
        ))
    })?;
    if head == "proposal" {
        if tail.is_empty() || !tail.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(OpError::Invalid(format!("bad proposal slug `{tail}`")));
        }
        return Ok(RecordKey::Proposal {
            slug: tail.to_string(),
        });
    }
    let valid_repo = !head.is_empty()
        && head.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !head.starts_with('.')
        && head != crate::record::PROPOSED_DIR;
    if !valid_repo || split_areq_id(tail).is_none() {
        return Err(OpError::Invalid(format!(
            "`{ledger_key}` is not `<repo>:<NS>-AREQ<n>`"
        )));
    }
    Ok(RecordKey::Tracking {
        repo: head.to_string(),
        id: tail.to_string(),
    })
}

/// What `ah agent areq propose` records.
#[derive(Debug, Clone, Default)]
pub struct Proposal {
    pub repo: String,
    pub spec: String,
    pub namespace: Option<String>,
    pub title: String,
    pub text: String,
    pub origin: Option<String>,
    pub conversation: Option<String>,
    pub proposed_by: Option<String>,
    pub initiative: Option<String>,
}

/// Write a new proposal record; its slug is the title's, made unique.
pub fn propose(root: &Path, proposal: Proposal, now: DateTime<Utc>) -> Result<AreqRecord, OpError> {
    let _lock = lock(root)?;
    if proposal.title.trim().is_empty() || proposal.text.trim().is_empty() {
        return Err(OpError::Invalid(
            "a proposal needs a title and a text".to_string(),
        ));
    }
    if proposal.repo.trim().is_empty() || proposal.spec.trim().is_empty() {
        return Err(OpError::Invalid(
            "a proposal names its repository and spec file".to_string(),
        ));
    }
    if let Some(ns) = proposal
        .namespace
        .as_ref()
        .filter(|ns| split_areq_id(&format!("{ns}-AREQ1")).is_none())
    {
        return Err(OpError::Invalid(format!("bad namespace `{ns}`")));
    }
    let base = slugify(&proposal.title);
    let mut slug = base.clone();
    let mut n = 2;
    while read_record(root, &RecordKey::Proposal { slug: slug.clone() })
        .map_err(OpError::Io)?
        .is_some()
    {
        slug = format!("{base}-{n}");
        n += 1;
    }
    let mut record = AreqRecord::new(
        RecordKey::Proposal { slug },
        RecordState::Proposed,
        proposal.repo,
    );
    record.spec = Some(proposal.spec);
    record.namespace = proposal.namespace;
    record.title = proposal.title.trim().to_string();
    record.text = proposal.text.trim().to_string();
    record.origin = proposal.origin;
    record.conversation = proposal.conversation;
    record.proposed_by = proposal.proposed_by;
    record.initiative = proposal.initiative;
    record.proposed_at = Some(now);
    save(root, &record)?;
    Ok(record)
}

fn load_proposal(root: &Path, key: &RecordKey) -> Result<AreqRecord, OpError> {
    let RecordKey::Proposal { .. } = key else {
        return Err(OpError::Conflict(format!(
            "`{}` is a committed AREQ; only proposals can be reworded, approved or rejected here",
            key.ledger_key()
        )));
    };
    read_record(root, key)
        .map_err(OpError::Io)?
        .ok_or_else(|| OpError::NotFound(key.ledger_key()))
}

fn require_proposed(record: &AreqRecord) -> Result<(), OpError> {
    if record.state != RecordState::Proposed {
        return Err(OpError::Conflict(format!(
            "`{}` is not proposed (it is {:?})",
            record.key.ledger_key(),
            record.state
        )));
    }
    Ok(())
}

fn lock(root: &Path) -> Result<crate::record::RecordsLock, OpError> {
    crate::record::lock_records(root)
        .map_err(|e| OpError::Io(format!("could not lock the AREQ records: {e}")))
}

fn save(root: &Path, record: &AreqRecord) -> Result<(), OpError> {
    write_record(root, record).map(|_| ()).map_err(|e| OpError::Io(e.to_string()))
}

fn apply_reword(
    record: &mut AreqRecord,
    title: Option<&str>,
    text: Option<&str>,
) -> Result<(), OpError> {
    if let Some(title) = title {
        if title.trim().is_empty() {
            return Err(OpError::Invalid("the title cannot be empty".to_string()));
        }
        record.title = title.trim().to_string();
    }
    if let Some(text) = text {
        if text.trim().is_empty() {
            return Err(OpError::Invalid("the text cannot be empty".to_string()));
        }
        record.text = text.trim().to_string();
    }
    Ok(())
}

/// Reword a proposed AREQ in place.
pub fn reword(
    root: &Path,
    key: &RecordKey,
    title: Option<&str>,
    text: Option<&str>,
) -> Result<AreqRecord, OpError> {
    let _lock = lock(root)?;
    if title.is_none() && text.is_none() {
        return Err(OpError::Invalid(
            "nothing to reword: give a title or a text".to_string(),
        ));
    }
    let mut record = load_proposal(root, key)?;
    require_proposed(&record)?;
    apply_reword(&mut record, title, text)?;
    save(root, &record)?;
    Ok(record)
}

/// The namespace a proposal is numbered in: its own, or the one most cards
/// of its spec file use.
fn namespace_for(record: &AreqRecord, input: &LedgerInput) -> Option<String> {
    if let Some(ns) = &record.namespace {
        return Some(ns.clone());
    }
    let spec = record.spec.as_deref()?;
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for repo in input.repos.iter().filter(|r| r.roles.name == record.repo) {
        for tree in [repo.unstable.as_ref(), repo.mainline.as_ref()].into_iter().flatten() {
            for (path, card) in &tree.tree.cards {
                if path == spec {
                    *counts.entry(card.namespace.as_str()).or_default() += 1;
                }
            }
        }
    }
    counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0)))
        .map(|(ns, _)| ns.to_string())
}

/// Approve a proposal, optionally as reworded: record the approval, assign
/// the next number of its namespace, and mark its spec edit `pending`.
pub fn approve(
    root: &Path,
    input: &LedgerInput,
    key: &RecordKey,
    title: Option<&str>,
    text: Option<&str>,
    now: DateTime<Utc>,
) -> Result<AreqRecord, OpError> {
    let _lock = lock(root)?;
    let mut record = load_proposal(root, key)?;
    require_proposed(&record)?;
    // The next number is computed from what could be read: a repository or a
    // record that failed to read may hold a higher one, and approving now
    // could hand out a number already in use.
    if !input.errors.is_empty() {
        let reasons: Vec<String> = input
            .errors
            .iter()
            .map(|e| format!("{}: {}", e.repo.as_deref().unwrap_or("records"), e.message))
            .collect();
        return Err(OpError::Conflict(format!(
            "the workspace could not be read completely, so no AREQ number can be assigned safely: {}",
            reasons.join("; ")
        )));
    }
    apply_reword(&mut record, title, text)?;
    let namespace = namespace_for(&record, input).ok_or_else(|| {
        OpError::Conflict(format!(
            "`{}` has no namespace and its spec file has no AREQ cards to take one from",
            key.ledger_key()
        ))
    })?;
    let id = format!("{namespace}-AREQ{}", next_number(input, &namespace));
    record.namespace = Some(namespace);
    record.state = RecordState::Approved;
    record.approved_at = Some(now);
    record.assigned_id = Some(id);
    record.landing = Some(RecordLanding {
        state: "pending".to_string(),
        ..Default::default()
    });
    save(root, &record)?;
    Ok(record)
}

/// Reject a proposal, with the reason the Manager will read.
pub fn reject(
    root: &Path,
    key: &RecordKey,
    reason: Option<&str>,
    now: DateTime<Utc>,
) -> Result<AreqRecord, OpError> {
    let _lock = lock(root)?;
    let mut record = load_proposal(root, key)?;
    require_proposed(&record)?;
    record.state = RecordState::Rejected;
    record.rejected_at = Some(now);
    record.reject_reason = reason.map(str::trim).filter(|r| !r.is_empty()).map(String::from);
    save(root, &record)?;
    Ok(record)
}

/// Retract a proposal before the operator decided on it.
pub fn withdraw(
    root: &Path,
    key: &RecordKey,
    reason: Option<&str>,
    now: DateTime<Utc>,
) -> Result<AreqRecord, OpError> {
    let _lock = lock(root)?;
    let mut record = load_proposal(root, key)?;
    require_proposed(&record)?;
    record.state = RecordState::Withdrawn;
    record.withdrawn_at = Some(now);
    record.withdraw_reason = reason.map(str::trim).filter(|r| !r.is_empty()).map(String::from);
    save(root, &record)?;
    Ok(record)
}

/// What `ah agent areq track` changes.
#[derive(Debug, Clone, Default)]
pub struct TrackChanges {
    pub initiative: Option<String>,
    pub milestones: Vec<String>,
    pub sessions: Vec<String>,
    /// Remove the named milestones, sessions and initiative instead of adding them.
    pub remove: bool,
}

/// Update the tracking properties of an AREQ: a proposal's own record, or
/// the tracking record of a committed AREQ (created on first use).
pub fn track(root: &Path, key: &RecordKey, changes: &TrackChanges) -> Result<AreqRecord, OpError> {
    let _lock = lock(root)?;
    let mut record = match key {
        RecordKey::Proposal { .. } => load_proposal(root, key)?,
        RecordKey::Tracking { repo, .. } => read_record(root, key)
            .map_err(OpError::Io)?
            .unwrap_or_else(|| AreqRecord::new(key.clone(), RecordState::Tracking, repo.clone())),
    };
    let edit = |list: &mut Vec<String>, values: &[String]| {
        for value in values.iter().map(|v| v.trim()).filter(|v| !v.is_empty()) {
            if changes.remove {
                list.retain(|v| v != value);
            } else if !list.iter().any(|v| v == value) {
                list.push(value.to_string());
            }
        }
    };
    edit(&mut record.milestones, &changes.milestones);
    edit(&mut record.sessions, &changes.sessions);
    if let Some(initiative) = &changes.initiative {
        if changes.remove {
            if record.initiative.as_deref() == Some(initiative.trim()) {
                record.initiative = None;
            }
        } else {
            record.initiative = Some(initiative.trim().to_string());
        }
    }
    save(root, &record)?;
    Ok(record)
}

/// Whether `stage` lets an operator decide (approve, reword, reject).
pub fn is_decidable(stage: AreqStage) -> bool {
    stage == AreqStage::Proposed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_keys_parse_and_reject_path_tricks() {
        assert_eq!(
            record_key("agent-harbor:FM-AREQ39").unwrap(),
            RecordKey::Tracking {
                repo: "agent-harbor".into(),
                id: "FM-AREQ39".into()
            }
        );
        assert_eq!(
            record_key("proposal:a-b").unwrap(),
            RecordKey::Proposal { slug: "a-b".into() }
        );
        for bad in [
            "proposal:../x",
            "../x:FM-AREQ1",
            "repo:FM-AREQ",
            "nocolon",
            "proposal:",
            ".git:A-AREQ1",
            "proposed:A-AREQ1",
        ] {
            assert!(record_key(bad).is_err(), "{bad}");
        }
    }
}
