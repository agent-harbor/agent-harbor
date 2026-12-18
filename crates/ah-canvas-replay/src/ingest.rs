// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Multi-`.ahr` session ingestion, `AHRE` v1 unsealing, and event fusion.
//!
//! Normative specification: `specs/Infinite-Canvas-Session-Replay.md` §4.1.
//!
//! Supported input layouts:
//! 1. Standalone `.ahr` or `.ahre` files (all records in one stream).
//! 2. Split session directories (`{session_id}/recording.ahr` + optional
//!    `events.ahr`, or `{session_id}/recording.ahre` + `events.ahre`).
//! 3. Root fleet / recordings directories containing multiple standalone files
//!    and/or split session subdirectories (plus an optional `fleet-sessions.json`
//!    sidecar file).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};

use ah_recorder::format::{RecData, RecMark, RecResize, RecSnapshot, Record};
use ah_recorder::reader::AhrReader;
use ah_recorder::recording_seal::{is_sealed, unseal_recording};
use ah_rest_api_contract::{SessionEndOutcome, SessionEvent};
use ah_vault_crypto::wrap::RecipientKeypair;
use sha2::{Digest, Sha256};

use crate::manifest::{
    CommitEntry, EventSeverity, ExitStatus, FleetSessionsSidecar, SemanticEvent, SemanticEventKind,
    SessionRole, SessionSidecarMeta,
};

/// Default initial terminal dimensions when no `RecResize` precedes PTY output.
pub const DEFAULT_INITIAL_COLS: u16 = 120;
pub const DEFAULT_INITIAL_ROWS: u16 = 36;

/// Errors arising during `.ahr` discovery, `AHRE` unsealing, or event fusion.
#[derive(Debug, thiserror::Error)]
pub enum IngestError {
    #[error("I/O error reading {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "recording {path} is AHRE-sealed and requires a recipient key (--key-file / unlocked keychain): {detail}"
    )]
    SealedRequiresKey { path: PathBuf, detail: String },
    #[error("failed to unseal AHRE recording {path}: {detail}")]
    SealError { path: PathBuf, detail: String },
    #[error("failed to parse AHR stream {path}: {source}")]
    AhrParse {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse fleet-sessions sidecar {path}: {source}")]
    SidecarParse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("no .ahr recordings discovered in inputs")]
    NoRecordingsFound,
    #[error("duplicate session_id discovered: {0}")]
    DuplicateSessionId(String),
}

/// Discovered source files for a single session.
#[derive(Debug, Clone)]
pub struct DiscoveredSessionSource {
    pub session_id: String,
    /// Primary recording file (`recording.ahr` or standalone `{session_id}.ahr`).
    pub recording_path: PathBuf,
    /// Optional split `events.ahr` (or `events.ahre`) file.
    pub events_path: Option<PathBuf>,
    /// Optional host hint derived from directory structure (`host-a/{sess}/recording.ahr`).
    pub host_hint: Option<String>,
}

/// A single raw PTY stream operation in logical replay order.
#[derive(Debug, Clone)]
pub enum RawPtyEvent {
    Data {
        raw_ts_ns: u64,
        start_byte_off: u64,
        data: Vec<u8>,
    },
    Resize {
        raw_ts_ns: u64,
        cols: u16,
        rows: u16,
    },
}

impl RawPtyEvent {
    #[inline]
    pub fn raw_ts_ns(&self) -> u64 {
        match self {
            RawPtyEvent::Data { raw_ts_ns, .. } | RawPtyEvent::Resize { raw_ts_ns, .. } => {
                *raw_ts_ns
            }
        }
    }
}

/// Raw parent→child spawn relationship extracted from a parent session's events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSpawnLink {
    pub parent_session_id: String,
    pub child_session_id: String,
    /// Parent host's raw timestamp (ms) when the spawn/delegation occurred.
    pub spawn_raw_ts_ms: u64,
}

/// Fully ingested, fused, un-normalized session ready for clock-skew solving
/// and VT indexing.
#[derive(Debug, Clone)]
pub struct IngestedSession {
    pub session_id: String,
    pub parent_session_id: Option<String>,
    pub host: String,
    pub agent: String,
    pub role: SessionRole,
    pub milestone: String,
    pub repo: String,
    pub raw_started_at_ms: u64,
    pub raw_ended_at_ms: u64,
    pub initial_cols: u16,
    pub initial_rows: u16,
    pub exit_status: ExitStatus,
    pub source_filename: String,
    pub source_ahr_sha256: String,
    pub download_url: Option<String>,
    pub pty_events: Vec<RawPtyEvent>,
    pub commits: Vec<CommitEntry>,
    pub semantic_events: Vec<SemanticEvent>,
    /// Outgoing child spawn events emitted by this session (raw timestamps on this host).
    pub spawned_children: Vec<RawSpawnLink>,
}

/// Load an optional `fleet-sessions.json` sidecar file.
pub fn load_sidecar(path: &Path) -> Result<FleetSessionsSidecar, IngestError> {
    let bytes = std::fs::read(path).map_err(|source| IngestError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    serde_json::from_slice(&bytes).map_err(|source| IngestError::SidecarParse {
        path: path.to_path_buf(),
        source,
    })
}

/// Discover all session `.ahr` / `.ahre` sources from a list of input paths
/// (files, split session dirs, or fleet root directories).
///
/// Output is deterministically sorted by `session_id`.
pub fn discover_sessions(inputs: &[PathBuf]) -> Result<Vec<DiscoveredSessionSource>, IngestError> {
    let mut discovered = Vec::new();
    for input in inputs {
        discover_in_path(input, None, &mut discovered)?;
    }

    if discovered.is_empty() {
        return Err(IngestError::NoRecordingsFound);
    }

    discovered.sort_by(|a, b| a.session_id.cmp(&b.session_id));

    let mut seen = BTreeSet::new();
    for item in &discovered {
        if !seen.insert(item.session_id.clone()) {
            return Err(IngestError::DuplicateSessionId(item.session_id.clone()));
        }
    }

    Ok(discovered)
}

fn is_ahr_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("ahr" | "ahre")
    )
}

fn discover_in_path(
    path: &Path,
    host_hint: Option<String>,
    out: &mut Vec<DiscoveredSessionSource>,
) -> Result<(), IngestError> {
    if path.is_file() {
        if is_ahr_file(path) {
            let session_id =
                path.file_stem().and_then(|s| s.to_str()).unwrap_or("session").to_owned();
            out.push(DiscoveredSessionSource {
                session_id,
                recording_path: path.to_path_buf(),
                events_path: None,
                host_hint,
            });
        }
        return Ok(());
    }

    if !path.is_dir() {
        return Err(IngestError::Io {
            path: path.to_path_buf(),
            source: std::io::Error::new(std::io::ErrorKind::NotFound, "input path does not exist"),
        });
    }

    // Check if this directory itself is a split session directory (`recording.ahr` / `recording.ahre`).
    let rec_ahr = path.join("recording.ahr");
    let rec_ahre = path.join("recording.ahre");
    let primary = if rec_ahr.is_file() {
        Some(rec_ahr)
    } else if rec_ahre.is_file() {
        Some(rec_ahre)
    } else {
        None
    };

    if let Some(recording_path) = primary {
        let ev_ahr = path.join("events.ahr");
        let ev_ahre = path.join("events.ahre");
        let events_path = if ev_ahr.is_file() {
            Some(ev_ahr)
        } else if ev_ahre.is_file() {
            Some(ev_ahre)
        } else {
            None
        };
        let session_id = path.file_name().and_then(|s| s.to_str()).unwrap_or("session").to_owned();
        out.push(DiscoveredSessionSource {
            session_id,
            recording_path,
            events_path,
            host_hint,
        });
        return Ok(());
    }

    // Otherwise scan children deterministically (sorted by filename).
    let mut entries: Vec<PathBuf> = std::fs::read_dir(path)
        .map_err(|source| IngestError::Io {
            path: path.to_path_buf(),
            source,
        })?
        .filter_map(|res| res.ok().map(|e| e.path()))
        .collect();
    entries.sort();

    // If this directory contains subdirectories that themselves are session dirs
    // or host subdirs (e.g. `fleet-01/sess-01/recording.ahr`), propagate subdir
    // name as a host hint when recursing into a non-session subdirectory.
    for child in entries {
        if child.is_file() {
            if is_ahr_file(&child) {
                let name = child.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if name == "events.ahr" || name == "events.ahre" {
                    continue;
                }
                discover_in_path(&child, host_hint.clone(), out)?;
            }
        } else if child.is_dir() {
            let child_is_split =
                child.join("recording.ahr").is_file() || child.join("recording.ahre").is_file();
            let next_host_hint = if child_is_split {
                host_hint.clone()
            } else {
                child
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(ToOwned::to_owned)
                    .or_else(|| host_hint.clone())
            };
            discover_in_path(&child, next_host_hint, out)?;
        }
    }

    Ok(())
}

/// Read an `.ahr` or `AHRE`-sealed file into raw records plus its source SHA-256 hex digest.
///
/// Fails closed if the file begins with `b"AHRE"` and `recipient` is `None`.
pub fn read_ahr_records(
    path: &Path,
    recipient: Option<&RecipientKeypair>,
) -> Result<(Vec<Record>, String), IngestError> {
    let raw_file_bytes = std::fs::read(path).map_err(|source| IngestError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let sha256_hex = hex::encode(Sha256::digest(&raw_file_bytes));

    let ahrc_bytes = if is_sealed(&raw_file_bytes) {
        if recipient.is_none() {
            return Err(IngestError::SealedRequiresKey {
                path: path.to_path_buf(),
                detail: "no recipient keypair supplied".to_string(),
            });
        }
        unseal_recording(&raw_file_bytes, recipient).map_err(|e| IngestError::SealError {
            path: path.to_path_buf(),
            detail: e.to_string(),
        })?
    } else {
        unseal_recording(&raw_file_bytes, recipient).map_err(|e| IngestError::SealError {
            path: path.to_path_buf(),
            detail: e.to_string(),
        })?
    };

    let mut reader = AhrReader::from_reader(Cursor::new(ahrc_bytes));
    let records = reader.read_all_records().map_err(|source| IngestError::AhrParse {
        path: path.to_path_buf(),
        source,
    })?;

    Ok((records, sha256_hex))
}

/// Ingest a single discovered session source (combining split `recording.ahr` +
/// `events.ahr` when present) and enrich with optional sidecar metadata.
pub fn ingest_session(
    source: &DiscoveredSessionSource,
    sidecar: Option<&SessionSidecarMeta>,
    recipient: Option<&RecipientKeypair>,
) -> Result<IngestedSession, IngestError> {
    let (primary_records, primary_sha256) = read_ahr_records(&source.recording_path, recipient)?;

    // Combine hash deterministically if a split events.ahr is also present.
    let (all_records, combined_sha256, source_filename) = match &source.events_path {
        Some(ev_path) => {
            let (ev_records, ev_sha256) = read_ahr_records(ev_path, recipient)?;
            let mut hasher = Sha256::new();
            hasher.update(primary_sha256.as_bytes());
            hasher.update(b":");
            hasher.update(ev_sha256.as_bytes());
            let mut merged = Vec::with_capacity(primary_records.len() + ev_records.len());
            merged.extend(primary_records);
            merged.extend(ev_records);
            (
                merged,
                hex::encode(hasher.finalize()),
                format!("{}/recording.ahr", source.session_id),
            )
        }
        None => {
            let fname = source
                .recording_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("recording.ahr")
                .to_owned();
            (primary_records, primary_sha256, fname)
        }
    };

    // Separate and fuse records deterministically.
    let mut pty_items: Vec<(u64, u64, usize, RawPtyEvent)> = Vec::new();
    let mut semantic_events: Vec<SemanticEvent> = Vec::new();
    let mut commits: Vec<CommitEntry> = Vec::new();
    let mut spawned_children: Vec<RawSpawnLink> = Vec::new();

    let mut min_ts_ns: Option<u64> = None;
    let mut max_ts_ns: Option<u64> = None;
    let mut initial_cols: Option<u16> = None;
    let mut initial_rows: Option<u16> = None;
    let mut seen_pty_data = false;

    let mut detected_host: Option<String> = None;
    let mut detected_agent: Option<String> = None;
    let mut detected_parent: Option<String> = None;
    let mut detected_exit_status: Option<ExitStatus> = None;
    let mut pty_byte_cursor: u64 = 0;

    let mut bump_ts = |ts_ns: u64| {
        if ts_ns == 0 {
            return;
        }
        min_ts_ns = Some(min_ts_ns.map_or(ts_ns, |m| m.min(ts_ns)));
        max_ts_ns = Some(max_ts_ns.map_or(ts_ns, |m| m.max(ts_ns)));
    };

    for (seq, record) in all_records.into_iter().enumerate() {
        match record {
            Record::Data(RecData {
                header,
                start_byte_off,
                bytes,
                ..
            }) => {
                bump_ts(header.ts_ns);
                seen_pty_data = true;
                pty_byte_cursor = start_byte_off.saturating_add(bytes.len() as u64);
                pty_items.push((
                    header.ts_ns,
                    start_byte_off,
                    seq,
                    RawPtyEvent::Data {
                        raw_ts_ns: header.ts_ns,
                        start_byte_off,
                        data: bytes,
                    },
                ));
            }
            Record::Resize(RecResize { header, cols, rows }) => {
                bump_ts(header.ts_ns);
                if cols > 0 && rows > 0 {
                    if !seen_pty_data && initial_cols.is_none() {
                        initial_cols = Some(cols);
                        initial_rows = Some(rows);
                    }
                    pty_items.push((
                        header.ts_ns,
                        pty_byte_cursor,
                        seq,
                        RawPtyEvent::Resize {
                            raw_ts_ns: header.ts_ns,
                            cols,
                            rows,
                        },
                    ));
                }
            }
            Record::Snapshot(RecSnapshot {
                header,
                snapshot_id,
                anchor_byte,
                label,
                ..
            }) => {
                bump_ts(header.ts_ns);
                let label_text = if label.is_empty() {
                    format!("Snapshot #{snapshot_id}")
                } else {
                    label
                };
                semantic_events.push(SemanticEvent {
                    ts_ms: header.ts_ns / 1_000_000,
                    kind: SemanticEventKind::Snapshot,
                    label: label_text,
                    severity: EventSeverity::Info,
                    anchor_byte: Some(anchor_byte),
                });
            }
            Record::Mark(RecMark { header, code, val }) => {
                bump_ts(header.ts_ns);
                semantic_events.push(SemanticEvent {
                    ts_ms: header.ts_ns / 1_000_000,
                    kind: SemanticEventKind::Snapshot,
                    label: format!("Mark(code={code}, val={val})"),
                    severity: EventSeverity::Info,
                    anchor_byte: None,
                });
            }
            Record::AgentEvent(agent_ev) => {
                bump_ts(agent_ev.header.ts_ns);
                let ts_ms = agent_ev.header.ts_ns / 1_000_000;
                extract_agent_event(
                    &source.session_id,
                    ts_ms,
                    &agent_ev.payload,
                    &mut semantic_events,
                    &mut commits,
                    &mut spawned_children,
                    &mut detected_host,
                    &mut detected_agent,
                    &mut detected_parent,
                    &mut detected_exit_status,
                );
            }
            Record::Input(_)
            | Record::SnapshotManifest(_)
            | Record::SnapshotBlob(_)
            | Record::SnapshotIndex(_) => {}
        }
    }

    // Sort PTY events deterministically by (ts_ns, byte_off, original_seq).
    pty_items.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let pty_events: Vec<RawPtyEvent> = pty_items.into_iter().map(|(_, _, _, ev)| ev).collect();

    // Merge sidecar commits (deduplicating by SHA).
    if let Some(meta) = sidecar {
        let mut known_shas: BTreeSet<String> = commits.iter().map(|c| c.sha.clone()).collect();
        for commit in &meta.commits {
            if known_shas.insert(commit.sha.clone()) {
                commits.push(commit.clone());
            }
        }
    }
    commits.sort_by(|a, b| a.ts_ms.cmp(&b.ts_ms).then(a.sha.cmp(&b.sha)));

    semantic_events.sort_by(|a, b| {
        a.ts_ms
            .cmp(&b.ts_ms)
            .then(a.label.cmp(&b.label))
            .then(a.anchor_byte.cmp(&b.anchor_byte))
    });

    let raw_started_at_ms = min_ts_ns.unwrap_or(0) / 1_000_000;
    let raw_ended_at_ms = max_ts_ns
        .map(|ns| ns / 1_000_000)
        .unwrap_or(raw_started_at_ms)
        .max(raw_started_at_ms);

    // Sidecar takes precedence for missing metadata (or explicit fleet enrichment).
    let parent_session_id = sidecar.and_then(|m| m.parent_session_id.clone()).or(detected_parent);
    let host = sidecar
        .and_then(|m| m.host.clone())
        .or(detected_host)
        .or_else(|| source.host_hint.clone())
        .unwrap_or_else(|| "local".to_owned());
    let agent = sidecar
        .and_then(|m| m.agent.clone())
        .or(detected_agent)
        .unwrap_or_else(|| "agent".to_owned());
    let role = sidecar.and_then(|m| m.role).unwrap_or(SessionRole::Impl);
    let milestone = sidecar.and_then(|m| m.milestone.clone()).unwrap_or_else(|| "M0".to_owned());
    let repo = sidecar.and_then(|m| m.repo.clone()).unwrap_or_else(|| "unknown".to_owned());
    let initial_cols = sidecar
        .and_then(|m| m.initial_cols)
        .or(initial_cols)
        .unwrap_or(DEFAULT_INITIAL_COLS)
        .max(1);
    let initial_rows = sidecar
        .and_then(|m| m.initial_rows)
        .or(initial_rows)
        .unwrap_or(DEFAULT_INITIAL_ROWS)
        .max(1);
    let exit_status = sidecar
        .and_then(|m| m.exit_status)
        .or(detected_exit_status)
        .unwrap_or(ExitStatus::Completed);
    let download_url = sidecar.and_then(|m| m.download_url.clone());

    // If sidecar records an explicit parent spawn timestamp for this child, attach
    // it to a synthetic spawn link handled during clock-skew assembly.
    if let (Some(parent_id), Some(spawn_ms)) = (
        parent_session_id.as_ref(),
        sidecar.and_then(|m| m.spawned_at_raw_ms),
    ) {
        spawned_children.push(RawSpawnLink {
            parent_session_id: parent_id.clone(),
            child_session_id: source.session_id.clone(),
            spawn_raw_ts_ms: spawn_ms,
        });
    }

    Ok(IngestedSession {
        session_id: source.session_id.clone(),
        parent_session_id,
        host,
        agent,
        role,
        milestone,
        repo,
        raw_started_at_ms,
        raw_ended_at_ms,
        initial_cols,
        initial_rows,
        exit_status,
        source_filename,
        source_ahr_sha256: combined_sha256,
        download_url,
        pty_events,
        commits,
        semantic_events,
        spawned_children,
    })
}

#[allow(clippy::too_many_arguments)]
fn extract_agent_event(
    session_id: &str,
    ts_ms: u64,
    payload: &[u8],
    semantic_events: &mut Vec<SemanticEvent>,
    commits: &mut Vec<CommitEntry>,
    spawned_children: &mut Vec<RawSpawnLink>,
    detected_host: &mut Option<String>,
    detected_agent: &mut Option<String>,
    detected_parent: &mut Option<String>,
    detected_exit_status: &mut Option<ExitStatus>,
) {
    if let Ok(event) = serde_json::from_slice::<SessionEvent>(payload) {
        match event {
            SessionEvent::SessionStarted(ev) => {
                if detected_agent.is_none() {
                    if let Some(provider) = ev.associated_provider {
                        let s = String::from_utf8_lossy(&provider).into_owned();
                        if !s.is_empty() {
                            *detected_agent = Some(s);
                        }
                    }
                }
            }
            SessionEvent::FleetHost(ev) => {
                let host = String::from_utf8_lossy(&ev.host).into_owned();
                if !host.is_empty() && detected_host.is_none() {
                    *detected_host = Some(host);
                }
            }
            SessionEvent::SubAgent(ev) => {
                let child = String::from_utf8_lossy(&ev.sub_agent_id).into_owned();
                let parent = String::from_utf8_lossy(&ev.parent_session_id).into_owned();
                if !child.is_empty() {
                    let effective_parent = if parent.is_empty() {
                        session_id.to_owned()
                    } else {
                        parent
                    };
                    if child == session_id && effective_parent != session_id {
                        *detected_parent = Some(effective_parent.clone());
                    } else {
                        spawned_children.push(RawSpawnLink {
                            parent_session_id: effective_parent,
                            child_session_id: child,
                            spawn_raw_ts_ms: ts_ms,
                        });
                    }
                }
            }
            SessionEvent::Delegation(ev) => {
                let kind = String::from_utf8_lossy(&ev.kind);
                let desc = ev
                    .description
                    .as_deref()
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .unwrap_or_else(|| format!("Delegation {kind}"));
                if kind == "completed" && desc.to_ascii_lowercase().contains("milestone") {
                    semantic_events.push(SemanticEvent {
                        ts_ms,
                        kind: SemanticEventKind::MilestoneDone,
                        label: desc,
                        severity: EventSeverity::Success,
                        anchor_byte: None,
                    });
                }
            }
            SessionEvent::SessionAwaitingInput(ev) => {
                let req = String::from_utf8_lossy(&ev.request);
                let label = if req.is_empty() {
                    "Awaiting inbox decision".to_owned()
                } else {
                    format!("Inbox decision requested: {req}")
                };
                semantic_events.push(SemanticEvent {
                    ts_ms,
                    kind: SemanticEventKind::InboxDecision,
                    label,
                    severity: EventSeverity::Warning,
                    anchor_byte: None,
                });
            }
            SessionEvent::AntiHaltingResumeConfirmed(ev) => {
                let stall = String::from_utf8_lossy(&ev.stall_type);
                let label = if stall.is_empty() {
                    "Anti-Halting recovery confirmed".to_owned()
                } else {
                    format!("Anti-Halting recovery ({stall}) -> resumed")
                };
                semantic_events.push(SemanticEvent {
                    ts_ms,
                    kind: SemanticEventKind::AntiHaltingRecovery,
                    label,
                    severity: EventSeverity::Warning,
                    anchor_byte: None,
                });
            }
            SessionEvent::ProxyOverloadHold(ev) => {
                let phase = String::from_utf8_lossy(&ev.phase);
                semantic_events.push(SemanticEvent {
                    ts_ms,
                    kind: SemanticEventKind::OverloadHold,
                    label: format!("Proxy overload hold ({phase})"),
                    severity: EventSeverity::Warning,
                    anchor_byte: None,
                });
            }
            SessionEvent::OverloadResume(ev) => {
                let state = String::from_utf8_lossy(&ev.state);
                semantic_events.push(SemanticEvent {
                    ts_ms,
                    kind: SemanticEventKind::OverloadHold,
                    label: format!("Overload resume ({state})"),
                    severity: EventSeverity::Info,
                    anchor_byte: None,
                });
            }
            SessionEvent::AntiHalting(ev) => {
                semantic_events.push(SemanticEvent {
                    ts_ms,
                    kind: SemanticEventKind::OverloadHold,
                    label: format!("Anti-halting: {}", ev.display_summary()),
                    severity: EventSeverity::Info,
                    anchor_byte: None,
                });
            }
            SessionEvent::SessionGitCommitAttributed(ev) => {
                let sha = String::from_utf8_lossy(&ev.commit_sha).into_owned();
                let short_sha: String = sha.chars().take(7).collect();
                let summary = format!(
                    "Commit {short_sha} (+{} -{} lines)",
                    ev.lines_added, ev.lines_removed
                );
                commits.push(CommitEntry {
                    sha: sha.clone(),
                    short_sha: short_sha.clone(),
                    branch: String::new(),
                    message_summary: summary.clone(),
                    ts_ms,
                });
                semantic_events.push(SemanticEvent {
                    ts_ms,
                    kind: SemanticEventKind::Commit,
                    label: summary,
                    severity: EventSeverity::Success,
                    anchor_byte: None,
                });
            }
            SessionEvent::Error(ev) => {
                let msg = String::from_utf8_lossy(&ev.message).into_owned();
                semantic_events.push(SemanticEvent {
                    ts_ms,
                    kind: SemanticEventKind::Error,
                    label: if msg.is_empty() {
                        "Session error".to_owned()
                    } else {
                        msg
                    },
                    severity: EventSeverity::Error,
                    anchor_byte: None,
                });
            }
            SessionEvent::SessionEnded(ev) => {
                *detected_exit_status = Some(match ev.outcome {
                    SessionEndOutcome::Completed => ExitStatus::Completed,
                    SessionEndOutcome::Failed => ExitStatus::Failed,
                    SessionEndOutcome::Cancelled => ExitStatus::Cancelled,
                });
            }
            SessionEvent::Log(ev) => {
                let msg = String::from_utf8_lossy(&ev.message);
                classify_log_message(ts_ms, &msg, semantic_events);
            }
            _ => {}
        }
        return;
    }

    // Fallback: inspect untyped JSON payloads (e.g. lightweight custom markers).
    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(payload) {
        if let Some(kind_str) = val.get("kind").and_then(|v| v.as_str()) {
            let label = val.get("label").and_then(|v| v.as_str()).unwrap_or(kind_str).to_owned();
            let parsed = match kind_str {
                "inbox_decision" => {
                    Some((SemanticEventKind::InboxDecision, EventSeverity::Warning))
                }
                "anti_halting_recovery" => Some((
                    SemanticEventKind::AntiHaltingRecovery,
                    EventSeverity::Warning,
                )),
                "overload_hold" => Some((SemanticEventKind::OverloadHold, EventSeverity::Warning)),
                "test_pass" => Some((SemanticEventKind::TestPass, EventSeverity::Success)),
                "test_fail" => Some((SemanticEventKind::TestFail, EventSeverity::Error)),
                "commit" => Some((SemanticEventKind::Commit, EventSeverity::Success)),
                "snapshot" => Some((SemanticEventKind::Snapshot, EventSeverity::Info)),
                "error" => Some((SemanticEventKind::Error, EventSeverity::Error)),
                "milestone_done" => {
                    Some((SemanticEventKind::MilestoneDone, EventSeverity::Success))
                }
                _ => None,
            };
            if let Some((kind, severity)) = parsed {
                semantic_events.push(SemanticEvent {
                    ts_ms,
                    kind,
                    label,
                    severity,
                    anchor_byte: val.get("anchor_byte").and_then(|v| v.as_u64()),
                });
            }
        }
    }
}

fn classify_log_message(ts_ms: u64, msg: &str, out: &mut Vec<SemanticEvent>) {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("test result: ok") || lower.contains("tests passed") {
        out.push(SemanticEvent {
            ts_ms,
            kind: SemanticEventKind::TestPass,
            label: msg.trim().to_owned(),
            severity: EventSeverity::Success,
            anchor_byte: None,
        });
    } else if lower.contains("test result: failed") || lower.contains("tests failed") {
        out.push(SemanticEvent {
            ts_ms,
            kind: SemanticEventKind::TestFail,
            label: msg.trim().to_owned(),
            severity: EventSeverity::Error,
            anchor_byte: None,
        });
    } else if lower.contains("milestone") && (lower.contains("complete") || lower.contains("done"))
    {
        out.push(SemanticEvent {
            ts_ms,
            kind: SemanticEventKind::MilestoneDone,
            label: msg.trim().to_owned(),
            severity: EventSeverity::Success,
            anchor_byte: None,
        });
    }
}

/// Collect all raw parent→child causal spawn links across an ingested fleet.
pub fn collect_spawn_links(sessions: &[IngestedSession]) -> Vec<RawSpawnLink> {
    let mut by_child: BTreeMap<String, RawSpawnLink> = BTreeMap::new();
    let by_id: BTreeMap<&str, &IngestedSession> =
        sessions.iter().map(|s| (s.session_id.as_str(), s)).collect();

    // 1. Explicit SubAgent / sidecar spawn timestamps take highest precision.
    for s in sessions {
        for link in &s.spawned_children {
            if by_id.contains_key(link.parent_session_id.as_str())
                && by_id.contains_key(link.child_session_id.as_str())
            {
                by_child
                    .entry(link.child_session_id.clone())
                    .and_modify(|existing| {
                        if link.spawn_raw_ts_ms < existing.spawn_raw_ts_ms {
                            *existing = link.clone();
                        }
                    })
                    .or_insert_with(|| link.clone());
            }
        }
    }

    // 2. Fallback: for any session with `parent_session_id` but no explicit
    //    `SubAgent` event timestamp, enforce child >= parent.raw_started_at_ms.
    for s in sessions {
        if let Some(parent_id) = &s.parent_session_id {
            if !by_child.contains_key(&s.session_id) {
                if let Some(parent) = by_id.get(parent_id.as_str()) {
                    by_child.insert(
                        s.session_id.clone(),
                        RawSpawnLink {
                            parent_session_id: parent_id.clone(),
                            child_session_id: s.session_id.clone(),
                            spawn_raw_ts_ms: parent.raw_started_at_ms,
                        },
                    );
                }
            }
        }
    }

    by_child.into_values().collect()
}
