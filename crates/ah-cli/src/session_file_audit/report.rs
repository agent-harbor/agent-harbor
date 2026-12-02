// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The audit report: aggregates and structural signatures only.
//!
//! Nothing in a report names a file, a working directory or a session: rows
//! are keyed by agent and agent version, and failure classes by a kind and a
//! structural signature (`specs/Fleet-Session-Archive.md` §6).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::Serialize;

use super::discovery::{AuditedSession, Plan};
use super::session_audit::{RecordKind, SessionAudit, SessionOutcome};
use crate::session_file_cmd::SessionFileAgent;

/// The report format's identifier.
pub(crate) const REPORT_SCHEMA: &str = "ah.session-file-audit.v1";

/// Counts for one agent and version, or for everything.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Counts {
    pub(crate) sessions: u64,
    /// Sessions without a single record (not failures).
    pub(crate) empty_sessions: u64,
    pub(crate) files: u64,
    pub(crate) bytes: u64,
    /// Native records seen (lines; entries for stores without lines).
    pub(crate) records: u64,
    pub(crate) converted_records: u64,
    /// Sessions the read refused or failed on.
    pub(crate) parse_failures: u64,
    /// Records that failed to parse (`rejected`, `malformed`,
    /// `not-an-object`, `unterminated`).
    pub(crate) record_parse_failures: u64,
    pub(crate) panics: u64,
    pub(crate) conversion_failures: u64,
    pub(crate) timeouts: u64,
    /// Sessions whose AHR read back a different number of events than the
    /// timeline holds.
    pub(crate) ahr_count_mismatches: u64,
    pub(crate) unknown_records: u64,
    pub(crate) no_event_records: u64,
    /// Records the converter deliberately does not convert, each for a
    /// documented reason (`ignored`). Accounted for, not lost.
    pub(crate) ignored_records: u64,
    pub(crate) orphan_tool_results: u64,
    /// Tool results without their call whose source names the record that
    /// held the call, outside the file (`result-call-outside-file`). Kept
    /// in the AHR with that provenance; explained, so not orphans.
    pub(crate) results_with_call_outside_file: u64,
    /// Sessions with any `unknown` or `no-event` record: their AHR does not
    /// account for every native record. An `orphan-tool-result` reaches the
    /// AHR as a result without its call, and is counted apart.
    pub(crate) sessions_with_unaccounted_records: u64,
    pub(crate) events: u64,
    pub(crate) ahr_events: u64,
    /// AntiGravity conversations read from the lossy transcript.
    pub(crate) lossy_inputs: u64,
    /// Provenance phase (§3): sessions the import could not key (no native
    /// session id).
    pub(crate) provenance_failures: u64,
    /// Provenance coverage of the converted sessions (FSA3 fills the gaps).
    pub(crate) sessions_without_cwd: u64,
    pub(crate) sessions_without_timestamps: u64,
    pub(crate) sessions_with_git_branch: u64,
    pub(crate) sessions_with_git_repository: u64,
    /// Sub-agent transcripts whose parent session the path names.
    pub(crate) subagent_sessions: u64,
    /// Index-text phase (§4): sessions with text whose index came out empty.
    pub(crate) index_failures: u64,
    /// Converted sessions with no indexable text at all.
    pub(crate) sessions_without_index_text: u64,
    pub(crate) index_text_bytes: u64,
    /// Distinct words of each session's index text, summed over sessions.
    pub(crate) index_distinct_words: u64,
    pub(crate) index_urls: u64,
}

impl Counts {
    /// Every failure the audit counts. Zero for a clean corpus.
    pub(crate) fn failures(&self) -> u64 {
        self.parse_failures
            + self.record_parse_failures
            + self.panics
            + self.conversion_failures
            + self.timeouts
            + self.ahr_count_mismatches
            + self.provenance_failures
            + self.index_failures
    }

    fn add_phases(&mut self, audit: &SessionAudit) {
        for failure in &audit.phase_failures {
            match failure.phase.as_str() {
                "provenance" => self.provenance_failures += 1,
                _ => self.index_failures += 1,
            }
        }
        if let Some(provenance) = &audit.provenance {
            self.sessions_without_cwd += u64::from(!provenance.cwd);
            self.sessions_without_timestamps += u64::from(!provenance.timestamps);
            self.sessions_with_git_branch += u64::from(provenance.git_branch);
            self.sessions_with_git_repository += u64::from(provenance.git_repository);
            self.subagent_sessions += u64::from(provenance.parent_session);
        }
        if let Some(index) = &audit.index {
            self.sessions_without_index_text += u64::from(index.turns == 0);
            self.index_text_bytes += index.text_bytes;
            self.index_distinct_words += index.distinct_words;
            self.index_urls += index.urls;
        }
    }

    fn add_session(&mut self, session: &AuditedSession) {
        let audit = &session.audit;
        self.sessions += 1;
        self.lossy_inputs += u64::from(session.lossy);
        let count = |kind| audit.record_counts.get(&kind).copied().unwrap_or(0);
        for (kind, records) in &audit.record_counts {
            self.records += records;
            if kind.is_parse_failure() {
                self.record_parse_failures += records;
            }
        }
        self.converted_records += count(RecordKind::Converted);
        self.unknown_records += count(RecordKind::Unknown);
        self.no_event_records += count(RecordKind::NoEvent);
        self.ignored_records += count(RecordKind::Ignored);
        self.orphan_tool_results += count(RecordKind::OrphanToolResult);
        self.results_with_call_outside_file += count(RecordKind::ResultCallOutsideFile);
        if audit
            .record_counts
            .iter()
            .any(|(kind, records)| kind.is_unaccounted() && *records > 0)
        {
            self.sessions_with_unaccounted_records += 1;
        }
        match &audit.outcome {
            SessionOutcome::Converted {
                events,
                ahr_expected,
                ahr_events,
            } => {
                self.events += events;
                self.ahr_events += ahr_events;
                self.ahr_count_mismatches += u64::from(ahr_expected != ahr_events);
            }
            SessionOutcome::Empty => self.empty_sessions += 1,
            SessionOutcome::ParseFailed { .. } => self.parse_failures += 1,
            SessionOutcome::ConversionFailed { .. } => self.conversion_failures += 1,
            SessionOutcome::TimedOut => self.timeouts += 1,
            SessionOutcome::Panicked { .. } => self.panics += 1,
        }
        self.add_phases(audit);
    }

    fn add(&mut self, other: &Counts) {
        self.sessions += other.sessions;
        self.empty_sessions += other.empty_sessions;
        self.files += other.files;
        self.bytes += other.bytes;
        self.records += other.records;
        self.converted_records += other.converted_records;
        self.parse_failures += other.parse_failures;
        self.record_parse_failures += other.record_parse_failures;
        self.panics += other.panics;
        self.conversion_failures += other.conversion_failures;
        self.timeouts += other.timeouts;
        self.ahr_count_mismatches += other.ahr_count_mismatches;
        self.unknown_records += other.unknown_records;
        self.no_event_records += other.no_event_records;
        self.ignored_records += other.ignored_records;
        self.orphan_tool_results += other.orphan_tool_results;
        self.results_with_call_outside_file += other.results_with_call_outside_file;
        self.sessions_with_unaccounted_records += other.sessions_with_unaccounted_records;
        self.events += other.events;
        self.ahr_events += other.ahr_events;
        self.lossy_inputs += other.lossy_inputs;
        self.provenance_failures += other.provenance_failures;
        self.sessions_without_cwd += other.sessions_without_cwd;
        self.sessions_without_timestamps += other.sessions_without_timestamps;
        self.sessions_with_git_branch += other.sessions_with_git_branch;
        self.sessions_with_git_repository += other.sessions_with_git_repository;
        self.subagent_sessions += other.subagent_sessions;
        self.index_failures += other.index_failures;
        self.sessions_without_index_text += other.sessions_without_index_text;
        self.index_text_bytes += other.index_text_bytes;
        self.index_distinct_words += other.index_distinct_words;
        self.index_urls += other.index_urls;
    }
}

/// The counts of one agent version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct AgentVersionRow {
    pub(crate) agent: SessionFileAgent,
    pub(crate) version: String,
    #[serde(flatten)]
    pub(crate) counts: Counts,
}

/// One class of failure or unaccounted record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ClassRow {
    pub(crate) agent: SessionFileAgent,
    pub(crate) version: String,
    /// `parse-failure`, `conversion-failure`, `timeout`, `panic`,
    /// `ahr-count-mismatch`, or a record kind.
    pub(crate) kind: String,
    /// The structural signature: an error class, a source location, or a
    /// record signature.
    pub(crate) signature: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) fields: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) fields_truncated: bool,
    pub(crate) sessions: u64,
    pub(crate) records: u64,
    /// Counted as a failure (the others are records the AHR does not
    /// account for).
    pub(crate) failure: bool,
}

/// Sessions an import leaves out (§3), counted apart from every count above:
/// Agent Harbor's test sessions, by `TestPollution` reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ExclusionRow {
    pub(crate) agent: SessionFileAgent,
    pub(crate) reason: String,
    pub(crate) sessions: u64,
    pub(crate) bytes: u64,
    /// Of those, sessions with any failure.
    pub(crate) sessions_with_failures: u64,
}

/// Files left out before reading.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SkippedRow {
    pub(crate) agent: SessionFileAgent,
    pub(crate) reason: String,
    pub(crate) files: u64,
}

/// The whole report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct AuditReport {
    pub(crate) schema: &'static str,
    pub(crate) host: String,
    pub(crate) ah_version: &'static str,
    pub(crate) generated_at: DateTime<Utc>,
    pub(crate) agents: Vec<SessionFileAgent>,
    /// Store directories found, per agent.
    pub(crate) store_dirs_present: BTreeMap<SessionFileAgent, u64>,
    /// Every file in the store directories, by extension, per agent.
    pub(crate) store_files: BTreeMap<SessionFileAgent, BTreeMap<String, u64>>,
    pub(crate) totals: Counts,
    pub(crate) failures: u64,
    pub(crate) by_agent_version: Vec<AgentVersionRow>,
    pub(crate) classes: Vec<ClassRow>,
    pub(crate) excluded: Vec<ExclusionRow>,
    pub(crate) skipped: Vec<SkippedRow>,
}

/// Where and when the report was made.
pub(crate) struct ReportContext {
    pub(crate) host: String,
    pub(crate) generated_at: DateTime<Utc>,
    pub(crate) agents: Vec<SessionFileAgent>,
}

type ClassKey = (SessionFileAgent, String, String, String);

/// Aggregate the audited sessions.
pub(crate) fn build_report(
    context: ReportContext,
    plan: &Plan,
    sessions: &[AuditedSession],
) -> AuditReport {
    let mut rows: BTreeMap<(SessionFileAgent, String), (Counts, BTreeMap<PathBuf, u64>)> =
        BTreeMap::new();
    let mut excluded: BTreeMap<(SessionFileAgent, String), (ExclusionRow, BTreeSet<PathBuf>)> =
        BTreeMap::new();
    let mut classes: BTreeMap<ClassKey, ClassRow> = BTreeMap::new();
    for session in sessions {
        let audit = &session.audit;
        let exclusion = audit.pollution.map(|reason| reason.as_str());
        if let Some(reason) = exclusion {
            let key = (session.agent, reason.to_string());
            let (row, files) = excluded.entry(key).or_insert_with(|| {
                (
                    ExclusionRow {
                        agent: session.agent,
                        reason: reason.to_string(),
                        sessions: 0,
                        bytes: 0,
                        sessions_with_failures: 0,
                    },
                    BTreeSet::new(),
                )
            });
            row.sessions += 1;
            if files.insert(session.path.clone()) {
                row.bytes += session.bytes;
            }
            let mut counts = Counts::default();
            counts.add_session(session);
            row.sessions_with_failures += u64::from(counts.failures() > 0);
            continue;
        }
        let (counts, files) = rows.entry((session.agent, audit.version.clone())).or_default();
        counts.add_session(session);
        files.insert(session.path.clone(), session.bytes);
        add_classes(&mut classes, session);
    }

    let mut totals = Counts::default();
    let by_agent_version: Vec<AgentVersionRow> = rows
        .into_iter()
        .map(|((agent, version), (mut counts, files))| {
            counts.files = files.len() as u64;
            counts.bytes = files.values().sum();
            totals.add(&counts);
            AgentVersionRow {
                agent,
                version,
                counts,
            }
        })
        .collect();
    let mut classes: Vec<ClassRow> = classes.into_values().collect();
    // Failures first, then the largest classes.
    classes.sort_by(|a, b| {
        (b.failure, b.records, b.sessions)
            .cmp(&(a.failure, a.records, a.sessions))
            .then_with(|| {
                (a.agent, &a.version, &a.kind, &a.signature).cmp(&(
                    b.agent,
                    &b.version,
                    &b.kind,
                    &b.signature,
                ))
            })
    });
    AuditReport {
        schema: REPORT_SCHEMA,
        host: context.host,
        ah_version: env!("CARGO_PKG_VERSION"),
        generated_at: context.generated_at,
        agents: context.agents,
        store_dirs_present: plan.store_dirs_present.clone(),
        store_files: plan.store_files.clone(),
        failures: totals.failures(),
        totals,
        by_agent_version,
        classes,
        excluded: excluded.into_values().map(|(row, _)| row).collect(),
        skipped: plan
            .skipped
            .iter()
            .map(|((agent, reason), files)| SkippedRow {
                agent: *agent,
                reason: reason.clone(),
                files: *files,
            })
            .collect(),
    }
}

fn add_classes(classes: &mut BTreeMap<ClassKey, ClassRow>, session: &AuditedSession) {
    let audit = &session.audit;
    let mut add = |kind: &str,
                   signature: String,
                   records: u64,
                   failure: bool,
                   fields: &[String],
                   truncated: bool| {
        let row = classes
            .entry((
                session.agent,
                audit.version.clone(),
                kind.to_string(),
                signature.clone(),
            ))
            .or_insert_with(|| ClassRow {
                agent: session.agent,
                version: audit.version.clone(),
                kind: kind.to_string(),
                signature,
                fields: fields.to_vec(),
                fields_truncated: truncated,
                sessions: 0,
                records: 0,
                failure,
            });
        row.sessions += 1;
        row.records += records;
    };
    match &audit.outcome {
        SessionOutcome::Converted {
            ahr_expected,
            ahr_events,
            ..
        } if ahr_expected != ahr_events => {
            let direction = if ahr_events < ahr_expected {
                "missing"
            } else {
                "extra"
            };
            add(
                "ahr-count-mismatch",
                format!("ahr-events-{direction}"),
                ahr_expected.abs_diff(*ahr_events),
                true,
                &[],
                false,
            );
        }
        SessionOutcome::Converted { .. } | SessionOutcome::Empty => {}
        SessionOutcome::ParseFailed { class } => {
            add("parse-failure", class.clone(), 0, true, &[], false)
        }
        SessionOutcome::ConversionFailed { class } => {
            add("conversion-failure", class.clone(), 0, true, &[], false)
        }
        SessionOutcome::TimedOut => add("timeout", "timeout".to_string(), 0, true, &[], false),
        SessionOutcome::Panicked { locations } => {
            let signature = if locations.is_empty() {
                "<unknown>".to_string()
            } else {
                locations
                    .iter()
                    .cloned()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>()
                    .join(",")
            };
            add("panic", signature, 0, true, &[], false);
        }
    }
    for failure in &audit.phase_failures {
        add(
            &format!("{}-failure", failure.phase),
            failure.class.clone(),
            0,
            true,
            &[],
            false,
        );
    }
    for class in &audit.classes {
        add(
            class.kind.as_str(),
            class.signature.clone(),
            class.records,
            class.kind.is_parse_failure(),
            &class.fields,
            class.fields_truncated,
        );
    }
}

/// The report as text tables.
pub(crate) fn format_report(report: &AuditReport) -> String {
    let mut out = String::new();
    let totals = &report.totals;
    out.push_str(&format!(
        "Session-file audit: host {}, ah {}, {}\n",
        report.host,
        report.ah_version,
        report.generated_at.format("%Y-%m-%d %H:%M UTC")
    ));
    out.push_str(&format!(
        "Totals: {} sessions ({} empty) in {} files ({}); {} records\n",
        totals.sessions,
        totals.empty_sessions,
        totals.files,
        human_bytes(totals.bytes),
        totals.records
    ));
    out.push_str(&format!(
        "Failures: {} (parse {} + {} records, panics {}, conversion {}, timeouts {}, AHR count mismatches {}, provenance {}, index {})\n",
        report.failures,
        totals.parse_failures,
        totals.record_parse_failures,
        totals.panics,
        totals.conversion_failures,
        totals.timeouts,
        totals.ahr_count_mismatches,
        totals.provenance_failures,
        totals.index_failures
    ));
    out.push_str(&format!(
        "Records the AHR does not account for: unknown {}, no event {} ({} sessions); orphan tool results, kept without their call: {}; tool results whose call is outside their file: {}\n",
        totals.unknown_records,
        totals.no_event_records,
        totals.sessions_with_unaccounted_records,
        totals.orphan_tool_results,
        totals.results_with_call_outside_file
    ));
    out.push_str(&format!(
        "Records not converted by design (ignored, by reason below): {}\n",
        totals.ignored_records
    ));
    out.push_str(&format!(
        "Provenance: without cwd {}, without timestamps {}, with git branch {}, with git repository {}, sub-agent transcripts {}\n",
        totals.sessions_without_cwd,
        totals.sessions_without_timestamps,
        totals.sessions_with_git_branch,
        totals.sessions_with_git_repository,
        totals.subagent_sessions
    ));
    out.push_str(&format!(
        "Index text: {} with {} distinct words (per session, summed), {} URLs; {} sessions without text\n",
        human_bytes(totals.index_text_bytes),
        totals.index_distinct_words,
        totals.index_urls,
        totals.sessions_without_index_text
    ));

    out.push_str("\nPer agent and version:\n");
    let header = [
        "agent",
        "version",
        "sessions",
        "empty",
        "files",
        "bytes",
        "records",
        "parse-fail",
        "rec-fail",
        "panics",
        "conv-fail",
        "timeouts",
        "ahr-mismatch",
        "unknown",
        "no-event",
        "ignored",
        "orphan",
        "call-outside",
    ];
    let rows: Vec<Vec<String>> = report
        .by_agent_version
        .iter()
        .map(|row| {
            let c = &row.counts;
            vec![
                row.agent.as_str().to_string(),
                row.version.clone(),
                c.sessions.to_string(),
                c.empty_sessions.to_string(),
                c.files.to_string(),
                human_bytes(c.bytes),
                c.records.to_string(),
                c.parse_failures.to_string(),
                c.record_parse_failures.to_string(),
                c.panics.to_string(),
                c.conversion_failures.to_string(),
                c.timeouts.to_string(),
                c.ahr_count_mismatches.to_string(),
                c.unknown_records.to_string(),
                c.no_event_records.to_string(),
                c.ignored_records.to_string(),
                c.orphan_tool_results.to_string(),
                c.results_with_call_outside_file.to_string(),
            ]
        })
        .collect();
    out.push_str(&table(&header, &rows));

    let ignored = RecordKind::Ignored.as_str();
    for (title, failure, by_design) in [
        ("Failure classes", true, false),
        (
            "Record classes the AHR does not account for, and tool results kept without their call (unread: in refused sessions)",
            false,
            false,
        ),
        (
            "Records not converted by design (ignored), by reason",
            false,
            true,
        ),
    ] {
        let rows: Vec<Vec<String>> = report
            .classes
            .iter()
            .filter(|class| class.failure == failure && (class.kind == ignored) == by_design)
            .map(|class| {
                vec![
                    class.agent.as_str().to_string(),
                    class.version.clone(),
                    class.kind.clone(),
                    class.signature.clone(),
                    class.sessions.to_string(),
                    class.records.to_string(),
                ]
            })
            .collect();
        out.push_str(&format!("\n{title}:\n"));
        if rows.is_empty() {
            out.push_str("  none\n");
        } else {
            out.push_str(&table(
                &[
                    "agent",
                    "version",
                    "kind",
                    "signature",
                    "sessions",
                    "records",
                ],
                &rows,
            ));
        }
    }

    out.push_str("\nExcluded from the import (left out of every count above):\n");
    if report.excluded.is_empty() {
        out.push_str("  none\n");
    } else {
        let rows: Vec<Vec<String>> = report
            .excluded
            .iter()
            .map(|row| {
                vec![
                    row.agent.as_str().to_string(),
                    row.reason.clone(),
                    row.sessions.to_string(),
                    human_bytes(row.bytes),
                    row.sessions_with_failures.to_string(),
                ]
            })
            .collect();
        out.push_str(&table(
            &["agent", "reason", "sessions", "bytes", "with-failures"],
            &rows,
        ));
    }
    if !report.skipped.is_empty() {
        out.push_str("\nNot read:\n");
        let rows: Vec<Vec<String>> = report
            .skipped
            .iter()
            .map(|row| {
                vec![
                    row.agent.as_str().to_string(),
                    row.reason.clone(),
                    row.files.to_string(),
                ]
            })
            .collect();
        out.push_str(&table(&["agent", "reason", "files"], &rows));
    }
    if !report.store_files.is_empty() {
        // A store whose files are not sessions to the discovery (a layout
        // the converters do not read yet) shows up only here.
        out.push_str("\nStore files by extension:\n");
        let rows: Vec<Vec<String>> = report
            .store_files
            .iter()
            .map(|(agent, extensions)| {
                let sessions: u64 = report
                    .by_agent_version
                    .iter()
                    .filter(|row| row.agent == *agent)
                    .map(|row| row.counts.sessions)
                    .sum();
                let extensions = extensions
                    .iter()
                    .map(|(extension, files)| format!("{extension}:{files}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                vec![agent.as_str().to_string(), sessions.to_string(), extensions]
            })
            .collect();
        out.push_str(&table(&["agent", "audited", "files"], &rows));
    }
    out
}

fn table(header: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = header.iter().map(|cell| cell.len()).collect();
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let line = |cells: Vec<&str>| {
        let mut text = String::from(" ");
        for (cell, width) in cells.iter().zip(&widths) {
            text.push(' ');
            text.push_str(cell);
            text.push_str(&" ".repeat(width.saturating_sub(cell.chars().count())));
        }
        format!("{}\n", text.trim_end())
    };
    let mut out = line(header.to_vec());
    for row in rows {
        out.push_str(&line(row.iter().map(String::as_str).collect()));
    }
    out
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_file_audit::session_audit::{PhaseFailure, RecordClass, SessionAudit};
    use ah_agents::session_pollution::TestPollution;

    fn audited(
        path: &str,
        version: &str,
        outcome: SessionOutcome,
        pollution: Option<TestPollution>,
    ) -> AuditedSession {
        AuditedSession {
            agent: SessionFileAgent::Codex,
            path: PathBuf::from(path),
            bytes: 100,
            lossy: false,
            audit: SessionAudit {
                version: version.to_string(),
                pollution,
                outcome,
                record_counts: [
                    (RecordKind::Converted, 3),
                    (RecordKind::Malformed, 1),
                    (RecordKind::NoEvent, 2),
                ]
                .into_iter()
                .collect(),
                classes: vec![
                    RecordClass {
                        kind: RecordKind::Malformed,
                        signature: "malformed-json".into(),
                        fields: vec![],
                        fields_truncated: false,
                        records: 1,
                    },
                    RecordClass {
                        kind: RecordKind::NoEvent,
                        signature: "type=turn_context".into(),
                        fields: vec!["payload".into(), "type".into()],
                        fields_truncated: false,
                        records: 2,
                    },
                ],
                provenance: None,
                index: None,
                phase_failures: Vec::new(),
            },
        }
    }

    fn report(sessions: &[AuditedSession]) -> AuditReport {
        build_report(
            ReportContext {
                host: "h".into(),
                generated_at: DateTime::<Utc>::from_timestamp(0, 0).expect("epoch"),
                agents: vec![SessionFileAgent::Codex],
            },
            &Plan::default(),
            sessions,
        )
    }

    #[test]
    #[serial_test::parallel(env)]
    fn rows_aggregate_per_version_and_pollution_is_left_out() {
        let converted = SessionOutcome::Converted {
            events: 3,
            ahr_expected: 4,
            ahr_events: 4,
        };
        let sessions = vec![
            audited("/a", "0.1.0", converted.clone(), None),
            audited(
                "/b",
                "0.1.0",
                SessionOutcome::Panicked {
                    locations: vec!["x/y.rs:1".into()],
                },
                None,
            ),
            audited(
                "/c",
                "0.1.0",
                converted,
                Some(TestPollution::MockAgentOriginator),
            ),
        ];
        let report = report(&sessions);
        assert_eq!(report.by_agent_version.len(), 1);
        let counts = &report.by_agent_version[0].counts;
        assert_eq!((counts.sessions, counts.files, counts.bytes), (2, 2, 200));
        assert_eq!(counts.panics, 1);
        assert_eq!(counts.record_parse_failures, 2);
        assert_eq!(counts.no_event_records, 4);
        assert_eq!(counts.sessions_with_unaccounted_records, 2);
        assert_eq!(report.failures, 3);
        assert_eq!(report.excluded.len(), 1);
        assert_eq!(report.excluded[0].reason, "mock-agent-originator");
        assert_eq!(report.excluded[0].sessions_with_failures, 1);
        let panic = report.classes.iter().find(|class| class.kind == "panic").expect("panic class");
        assert_eq!(panic.signature, "x/y.rs:1");
        // Failure classes sort before the unaccounted ones.
        assert!(report.classes.first().is_some_and(|class| class.failure));
        assert!(report.classes.last().is_some_and(|class| !class.failure));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn phase_failures_are_counted_and_classed() {
        let converted = SessionOutcome::Converted {
            events: 3,
            ahr_expected: 4,
            ahr_events: 4,
        };
        let mut unkeyed = audited("/a", "0.1.0", converted, None);
        unkeyed.audit.phase_failures.push(PhaseFailure {
            phase: "provenance".into(),
            class: "no-native-session-id".into(),
        });
        let report = report(&[unkeyed]);
        assert_eq!(report.totals.provenance_failures, 1);
        assert_eq!(
            report.failures, 2,
            "the malformed record and the provenance failure"
        );
        assert!(
            report.classes.iter().any(|class| class.kind == "provenance-failure"
                && class.signature == "no-native-session-id"
                && class.failure)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn text_names_no_paths() {
        let sessions = vec![audited(
            "/home/u/SECRET-PROJECT/rollout.jsonl",
            "0.1.0",
            SessionOutcome::ParseFailed {
                class: "read:no-events".into(),
            },
            None,
        )];
        let report = report(&sessions);
        let text = format_report(&report);
        let json = serde_json::to_string(&report).expect("serialize");
        assert!(!text.contains("SECRET"));
        assert!(!json.contains("SECRET"));
        assert!(text.contains("read:no-events"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn bytes_are_humanized() {
        assert_eq!(human_bytes(12), "12 B");
        assert_eq!(human_bytes(1536), "1.5 KiB");
        assert_eq!(human_bytes(5 * 1024 * 1024 * 1024), "5.0 GiB");
    }
}
