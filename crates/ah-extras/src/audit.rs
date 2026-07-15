// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Publish audit records + sinks.
//!
//! Every category-gated publish decision records the requesting person, their
//! role(s), the grant checked, and the outcome — the auditability property from
//! [`specs/Public/Organizational-Context.md`] §"Auditability". A denial is
//! recorded just as an approval is, so an unauthorized attempt leaves a trail.
//!
//! The sink is an injectable trait so callers choose persistence: the CLI/REST
//! append JSON lines to `$AH_HOME/extras/publish-audit.jsonl`
//! ([`JsonlAuditSink`]); tests collect records in memory
//! ([`CollectingAuditSink`]) to assert on them deterministically.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Whether a publish was allowed or denied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublishDecision {
    /// The publish was permitted (the grant was held, or the target was
    /// org-internal and requires no outward grant).
    Allowed,
    /// The publish was denied for lack of the required grant.
    Denied,
}

/// An audit record for a single publish decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishAuditRecord {
    /// RFC3339 timestamp the decision was made.
    pub timestamp: String,
    /// Whether the publish was allowed or denied.
    pub decision: PublishDecision,
    /// The requesting person id.
    pub requester: String,
    /// The requester's role ids at decision time.
    pub roles: Vec<String>,
    /// The grant that was checked (e.g. `publication.approve`), or `None` for an
    /// org-internal publish that requires no outward grant.
    pub grant: Option<String>,
    /// The publish target: `outward` or `org-internal`.
    pub target: String,
    /// The Extra reference (name, or full version identity for an allowed
    /// publish).
    pub extra: String,
}

/// A sink that persists (or collects) publish audit records.
pub trait PublishAuditSink {
    /// Record one audit decision.
    fn record(&self, record: &PublishAuditRecord);
}

/// A JSON-lines audit sink appending to a file (the CLI/REST default).
pub struct JsonlAuditSink {
    path: PathBuf,
}

impl JsonlAuditSink {
    /// A sink appending to `path` (its parent directory is created on write).
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    fn append(&self, record: &PublishAuditRecord) -> Result<()> {
        use std::io::Write;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create audit dir {}", parent.display()))?;
        }
        let line = serde_json::to_string(record).context("failed to serialize audit record")?;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .with_context(|| format!("failed to open audit log {}", self.path.display()))?;
        writeln!(file, "{line}")
            .with_context(|| format!("failed to append to audit log {}", self.path.display()))?;
        Ok(())
    }
}

impl PublishAuditSink for JsonlAuditSink {
    fn record(&self, record: &PublishAuditRecord) {
        // Auditing must never mask the underlying operation's own result; a
        // failure to persist is surfaced via tracing rather than propagated.
        if let Err(err) = self.append(record) {
            tracing::warn!("failed to write publish audit record: {err:#}");
        }
    }
}

/// An in-memory audit sink that collects records for inspection (tests).
#[derive(Clone, Default)]
pub struct CollectingAuditSink {
    records: Arc<Mutex<Vec<PublishAuditRecord>>>,
}

impl CollectingAuditSink {
    /// A fresh, empty collecting sink.
    pub fn new() -> Self {
        Self::default()
    }

    /// A snapshot of the records collected so far.
    pub fn records(&self) -> Vec<PublishAuditRecord> {
        self.records.lock().expect("audit sink mutex").clone()
    }
}

impl PublishAuditSink for CollectingAuditSink {
    fn record(&self, record: &PublishAuditRecord) {
        self.records.lock().expect("audit sink mutex").push(record.clone());
    }
}
