// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The errors of every AREQ write, and the tracking records `ah agent areq
//! track` still keeps under `.ah/areqs` until it writes journal entries
//! (`specs/Manager-Agent.md` `FM-AREQ43`). The card writes themselves
//! (propose, approve, reject, withdraw, edit) are `crate::writes`: there
//! are no proposal records (`FM-AREQ41`).

use std::path::Path;

use ah_rest_api_contract::areq_ledger::AreqStage;

use crate::card::split_areq_id;
use crate::record::{AreqRecord, RecordKey, RecordState, read_record, write_record};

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

fn lock(root: &Path) -> Result<crate::record::RecordsLock, OpError> {
    crate::record::lock_records(root)
        .map_err(|e| OpError::Io(format!("could not lock the AREQ records: {e}")))
}

fn save(root: &Path, record: &AreqRecord) -> Result<(), OpError> {
    write_record(root, record).map(|_| ()).map_err(|e| OpError::Io(e.to_string()))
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
        RecordKey::Proposal { .. } => {
            return Err(OpError::Invalid(format!(
                "`{}` is a proposal record; proposals are spec-file cards now (FM-AREQ41)",
                key.ledger_key()
            )));
        }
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
