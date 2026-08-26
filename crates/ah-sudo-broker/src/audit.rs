// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Audit logging for sudo-broker decisions (M2).
//!
//! Every allow / deny / escalate decision is appended as one JSON object per
//! line (JSONL) to a per-session audit file. M3 will wire `ah agent audit
//! --sudo` to read this sink; until then it is a well-defined, append-only file
//! a reviewer can `cat`.
//!
//! ## Sink location
//!
//! `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/sudo-audit/<session>.jsonl`,
//! matching the daemon's state-dir convention (`ah-daemon::paths`). Tests inject
//! an explicit path via [`AuditLog::to_file`].
//!
//! The entry records the *verified* requester identity, the front-end, the
//! canonical command, the decision, the persisted scope (if any), the reason,
//! and a timestamp — exactly the fields the spec's "Audit log" section requires.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::{Decision, ElevationKind, OutcomeReason, PeerIdentity, PolicyScope};

/// What the broker ultimately did with an invocation, for the audit record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditDecision {
    /// Ran (allowlist fast-path or approved).
    Allow,
    /// Refused.
    Deny,
    /// Raised an approval request (logged before the human decides).
    Escalate,
}

/// A single audit entry. Serialized as one JSON line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    /// RFC3339 UTC timestamp of the decision.
    pub timestamp: String,
    /// Broker session id.
    pub session_id: String,
    /// Verified requester identity.
    pub requester: PeerIdentity,
    /// Elevation front-end (Sudo / Runas / …).
    pub front_end: ElevationKind,
    /// Canonical target command string.
    pub command: String,
    /// What the broker did.
    pub decision: AuditDecision,
    /// Persisted scope, when the decision persisted one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<PolicyScope>,
    /// Human-readable reason / policy detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Actual process exit status, when the command ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_status: Option<i32>,
}

impl AuditEntry {
    /// Build an entry with the current UTC timestamp.
    pub fn now(
        session_id: impl Into<String>,
        requester: PeerIdentity,
        front_end: ElevationKind,
        command: impl Into<String>,
        decision: AuditDecision,
    ) -> Self {
        Self {
            timestamp: chrono::Utc::now().to_rfc3339(),
            session_id: session_id.into(),
            requester,
            front_end,
            command: command.into(),
            decision,
            scope: None,
            reason: None,
            exit_status: None,
        }
    }

    /// Attach the persisted scope implied by a [`Decision`], if any.
    pub fn with_decision_scope(mut self, decision: &Decision) -> Self {
        self.scope = match decision {
            Decision::AllowPersist { scope } | Decision::DenyPersist { scope } => Some(*scope),
            _ => None,
        };
        self
    }

    /// Attach a free-form reason.
    pub fn with_reason(mut self, reason: Option<String>) -> Self {
        self.reason = reason;
        self
    }

    /// Attach a reason derived from a policy [`OutcomeReason`].
    pub fn with_outcome_reason(mut self, reason: &OutcomeReason) -> Self {
        self.reason = Some(format!("{reason:?}"));
        self
    }

    /// Attach the command's exit status.
    pub fn with_exit_status(mut self, status: i32) -> Self {
        self.exit_status = Some(status);
        self
    }
}

/// An append-only JSONL audit sink, serialized by an internal mutex so
/// concurrent connection threads never interleave a line.
#[derive(Debug)]
pub struct AuditLog {
    path: PathBuf,
    lock: Mutex<()>,
}

impl AuditLog {
    /// Open the default per-session sink under the state dir.
    pub fn open_default(session_id: &str) -> std::io::Result<Self> {
        Ok(Self::to_file(default_audit_path(session_id)?))
    }

    /// Open an audit log writing to an explicit `path` (used by tests).
    pub fn to_file(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    /// The backing file path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append one entry as a JSON line. Best-effort: a write error is returned
    /// but the broker treats audit as non-fatal (it still fails closed on the
    /// *decision*, never on the *logging*).
    pub fn append(&self, entry: &AuditEntry) -> std::io::Result<()> {
        let mut line = serde_json::to_string(entry)
            .map_err(|e| std::io::Error::other(format!("serialize audit entry: {e}")))?;
        line.push('\n');

        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&self.path)?;
        file.write_all(line.as_bytes())
    }

    /// Read back all entries (used by `ah agent audit --sudo` in M3 and tests).
    pub fn read_all(&self) -> std::io::Result<Vec<AuditEntry>> {
        let content = match std::fs::read_to_string(&self.path) {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut out = Vec::new();
        for line in content.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let entry: AuditEntry = serde_json::from_str(line)
                .map_err(|e| std::io::Error::other(format!("parse audit line: {e}")))?;
            out.push(entry);
        }
        Ok(out)
    }
}

/// `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/sudo-audit/<session>.jsonl`.
pub fn default_audit_path(session_id: &str) -> std::io::Result<PathBuf> {
    let base = if let Some(xdg) = std::env::var_os("XDG_STATE_HOME") {
        let p = PathBuf::from(xdg);
        if p.is_absolute() {
            p
        } else {
            state_home_fallback()?
        }
    } else {
        state_home_fallback()?
    };
    let file = format!("{}.jsonl", sanitize_session(session_id));
    Ok(base.join("agent-harbor").join("sudo-audit").join(file))
}

/// `~/.local/state`, resolved through the redirectable home.
///
/// The sudo-broker audit log is a file Agent Harbor writes, so it must land
/// inside whatever home the process was told to use. `dirs::home_dir()` cannot
/// deliver that on Windows — it is `SHGetKnownFolderPath(FOLDERID_Profile)` and
/// ignores `HOME`/`USERPROFILE` — so an isolated run appended its audit records
/// to a file in the developer's real profile. Neither the module nor its callers
/// are `cfg(unix)`-gated, so that path is reachable.
fn state_home_fallback() -> std::io::Result<PathBuf> {
    if let Some(home) = ah_core::resolve_effective_user_home() {
        return Ok(home.join(".local").join("state"));
    }
    ah_core::resolve_effective_local_data_dir()
        .ok_or_else(|| std::io::Error::other("could not resolve state dir"))
}

/// Keep the session id filesystem-safe (it is caller-controlled).
fn sanitize_session(session_id: &str) -> String {
    let cleaned: String = session_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "session".to_string()
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer() -> PeerIdentity {
        PeerIdentity {
            uid: Some(1000),
            gid: Some(1000),
            sid: None,
        }
    }

    #[test]
    fn append_and_read_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let log = AuditLog::to_file(dir.path().join("audit.jsonl"));

        let allow = AuditEntry::now(
            "sess-1",
            peer(),
            ElevationKind::Sudo,
            "apt-get update",
            AuditDecision::Allow,
        )
        .with_exit_status(0);
        let deny = AuditEntry::now(
            "sess-1",
            peer(),
            ElevationKind::Sudo,
            "rm -rf /",
            AuditDecision::Deny,
        )
        .with_reason(Some("not allowlisted".to_string()));

        log.append(&allow).unwrap();
        log.append(&deny).unwrap();

        let entries = log.read_all().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].command, "apt-get update");
        assert_eq!(entries[0].decision, AuditDecision::Allow);
        assert_eq!(entries[0].requester.uid, Some(1000));
        assert_eq!(entries[1].command, "rm -rf /");
        assert_eq!(entries[1].decision, AuditDecision::Deny);
    }

    #[test]
    fn read_all_missing_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let log = AuditLog::to_file(dir.path().join("nope.jsonl"));
        assert!(log.read_all().unwrap().is_empty());
    }

    #[test]
    fn with_decision_scope_extracts_scope() {
        let entry = AuditEntry::now("s", peer(), ElevationKind::Sudo, "x", AuditDecision::Allow)
            .with_decision_scope(&Decision::AllowPersist {
                scope: PolicyScope::User,
            });
        assert_eq!(entry.scope, Some(PolicyScope::User));
    }

    #[test]
    fn sanitize_session_strips_unsafe_chars() {
        assert_eq!(sanitize_session("a/b c"), "a_b_c");
        assert_eq!(sanitize_session(""), "session");
        assert_eq!(sanitize_session("ok-1.2_3"), "ok-1.2_3");
    }

    /// Regression: the sudo-broker audit log must stay inside the home this
    /// process was told to use.
    ///
    /// `state_home_fallback` resolved through `dirs::home_dir()`, which on
    /// Windows is `SHGetKnownFolderPath(FOLDERID_Profile)` and ignores `HOME`
    /// and `USERPROFILE` completely — so an isolated run appended its audit
    /// records to a file in the developer's real profile. Neither this module
    /// nor `default_audit_path` is `cfg(unix)`-gated, so that path is reachable.
    ///
    /// The `assert_ne!` proves the fixture bites on both platform families:
    /// `_AH_TEST_HOME` and the ambient variables name different directories, so
    /// the old resolver returns the decoy on unix and the real profile on
    /// Windows — never the isolated home.
    #[test]
    fn default_audit_path_stays_inside_an_isolated_home() {
        let isolated = tempfile::tempdir().unwrap();
        let decoy = tempfile::tempdir().unwrap();

        std::env::remove_var("XDG_STATE_HOME");
        std::env::set_var("HOME", decoy.path());
        std::env::set_var("USERPROFILE", decoy.path());
        std::env::set_var(ah_core::AH_TEST_HOME_ENV, isolated.path());

        let unredirected = dirs::home_dir();
        assert_ne!(
            unredirected.as_deref(),
            Some(isolated.path()),
            "fixture is meaningless: dirs::home_dir() already returns the \
             isolated home ({unredirected:?}), so this would pass on the old code"
        );

        let resolved = default_audit_path("sess-1").expect("an isolated home must resolve");
        assert!(
            resolved.starts_with(isolated.path()),
            "the sudo audit log resolved to {} — outside the isolated home {}",
            resolved.display(),
            isolated.path().display()
        );
        assert!(
            resolved.ends_with("sess-1.jsonl"),
            "the per-session file name must survive, got {}",
            resolved.display()
        );

        std::env::remove_var(ah_core::AH_TEST_HOME_ENV);
    }
}
