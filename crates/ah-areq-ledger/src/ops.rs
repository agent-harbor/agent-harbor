// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The errors every AREQ write reports, and `ah agent areq track`
//! (`specs/Manager-Agent.md` `FM-AREQ43`), which appends a Manager Journal
//! entry (`crate::journal`). The card writes (propose, approve, reject,
//! withdraw, edit) are `crate::writes`. There is no AREQ record store
//! (`FM-AREQ41`).

use std::path::{Path, PathBuf};

use ah_rest_api_contract::areq_ledger::AreqStage;
use chrono::{DateTime, Utc};

use crate::journal::{self, Tracking};
use crate::writes::parse_key;

/// Why an AREQ write was refused.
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

/// What `ah agent areq track` changes.
#[derive(Debug, Clone, Default)]
pub struct TrackChanges {
    /// Milestone coordinates, `<milestones file> (<ID>)`.
    pub milestones: Vec<String>,
    pub sessions: Vec<String>,
    /// Remove the named milestones and sessions instead of adding them.
    pub remove: bool,
}

/// Record who works on the AREQ `key` (`<repo>:<ID>`): its latest tracking
/// with `changes` applied, appended to the journal under `root` as a new
/// entry. Returns the new tracking and its entry file.
pub fn track(
    root: &Path,
    key: &str,
    changes: &TrackChanges,
    now: DateTime<Utc>,
) -> Result<(Tracking, PathBuf), OpError> {
    let (repo, id, branch) = parse_key(key)?;
    let key = match branch {
        Some(branch) => format!("{repo}:{id}@{branch}"),
        None => format!("{repo}:{id}"),
    };
    let (latest, errors) = journal::read_tracking(root);
    if let Some(error) = errors.first() {
        return Err(OpError::Io(format!(
            "the Manager Journal could not be read, so the latest tracking of `{key}` is unknown: {}",
            error.message
        )));
    }
    let mut tracking = latest.get(&key).cloned().unwrap_or_else(|| Tracking {
        key: key.clone(),
        ..Tracking::default()
    });
    // A comma would split a `:REFS:` coordinate; such a value is not taken.
    let edit = |list: &mut Vec<String>, values: &[String]| {
        for value in values.iter().map(|v| v.trim()).filter(|v| !v.is_empty() && !v.contains(',')) {
            if changes.remove {
                list.retain(|v| v != value);
            } else if !list.iter().any(|v| v == value) {
                list.push(value.to_string());
            }
        }
    };
    edit(&mut tracking.milestones, &changes.milestones);
    edit(&mut tracking.sessions, &changes.sessions);
    let path =
        journal::append(root, &tracking, repo, now).map_err(|e| OpError::Io(e.to_string()))?;
    Ok((tracking, path))
}

/// Whether `stage` lets an operator decide (approve, edit, reject).
pub fn is_decidable(stage: AreqStage) -> bool {
    stage == AreqStage::Proposed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(second: u32) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(&format!("2026-11-24T09:00:{second:02}Z"))
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn track_adds_and_removes_against_the_latest_entry() {
        let dir = tempfile::tempdir().unwrap();
        let add = TrackChanges {
            milestones: vec!["milestones/P.milestones.org (M1)".into()],
            sessions: vec!["ux-ledger".into(), "fm-mgr".into()],
            remove: false,
        };
        track(dir.path(), "agent-harbor:FM-AREQ39", &add, at(1)).unwrap();
        let remove = TrackChanges {
            milestones: vec![],
            sessions: vec!["fm-mgr".into()],
            remove: true,
        };
        let (tracking, _) = track(dir.path(), "agent-harbor:FM-AREQ39", &remove, at(2)).unwrap();
        assert_eq!(tracking.sessions, vec!["ux-ledger"]);
        assert_eq!(
            tracking.milestones,
            vec!["milestones/P.milestones.org (M1)"]
        );
        let (latest, _) = journal::read_tracking(dir.path());
        assert_eq!(latest["agent-harbor:FM-AREQ39"].sessions, vec!["ux-ledger"]);
        assert!(track(dir.path(), "proposal:x", &add, at(3)).is_err());
    }
}
