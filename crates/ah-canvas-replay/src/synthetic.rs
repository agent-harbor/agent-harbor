// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deterministic synthetic multi-session fleet generator (default: 250 sessions).
//!
//! Produces realistic multi-host, multi-milestone hierarchical agent runs with
//! streaming compiler/prover/test PTY output (24-bit TrueColor, 256-color,
//! `\r` progress overwrites, wide Unicode/box-drawing, alternate screen,
//! mid-session `RecResize`), spawn bursts, Inbox decisions, Anti-Halting
//! recoveries, Git commit attributions, and optional multi-host clock skew.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use ah_recorder::format::{
    RecAgentEvent, RecData, RecResize, RecSnapshot, Record, session_event_kind_tag,
};
use ah_recorder::writer::{AhrWriter, WriterConfig};
use ah_rest_api_contract::{
    SessionAntiHaltingResumeConfirmedEvent, SessionAwaitingInputEvent, SessionEndOutcome,
    SessionEndedEvent, SessionEvent, SessionFleetHostEvent, SessionGitCommitAttributedEvent,
    SessionLogEvent, SessionLogLevel, SessionProxyOverloadHoldEvent, SessionStartedEvent,
    SessionSubAgentEvent,
};
use sha2::{Digest, Sha256};

use crate::bundle::{AssembledBundle, write_ahrc_bundle, write_directory_bundle};
use crate::curation::CurationConfig;
use crate::ingest::{IngestedSession, RawPtyEvent, RawSpawnLink};
use crate::manifest::{
    CommitEntry, ContainerMode, EventSeverity, ExitStatus, FleetSessionsSidecar, HostSidecarMeta,
    MilestoneSidecarMeta, ReplayManifest, SemanticEvent, SemanticEventKind, SessionRole,
    SessionSidecarMeta,
};
use crate::vt_indexer::VtIndexConfig;
use crate::{BuildError, BuildOptions, assemble_from_ingested};

/// Configuration for generating a deterministic synthetic fleet replay corpus.
#[derive(Debug, Clone)]
pub struct SyntheticFleetConfig {
    /// Deterministic PRNG seed.
    pub seed: u64,
    /// Total number of sessions (default: 250).
    pub session_count: usize,
    /// Number of fleet hosts (default: 6).
    pub host_count: usize,
    /// Base Unix epoch timestamp in milliseconds.
    pub base_ts_ms: u64,
    /// Target campaign span in milliseconds (default: 180_000 ms = 3 min).
    pub campaign_duration_ms: u64,
    /// Number of PTY output bursts per session (default: 36).
    pub bursts_per_session: usize,
    /// Optional synthetic per-host clock drift injected into raw timestamps (ms).
    pub inject_host_skew_ms: Vec<i64>,
    /// Whether to include a deliberate fleet-wide quiet span for dead-air testing.
    pub include_dead_air_gap: bool,
}

impl Default for SyntheticFleetConfig {
    fn default() -> Self {
        Self {
            seed: 0xA4_1C52_2026,
            session_count: 250,
            host_count: 6,
            base_ts_ms: 1_797_300_000_000,
            campaign_duration_ms: 180_000,
            bursts_per_session: 36,
            inject_host_skew_ms: Vec::new(),
            include_dead_air_gap: false,
        }
    }
}

/// Simple deterministic SplitMix64 PRNG (zero external crates, 100% reproducible).
#[derive(Debug, Clone)]
struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    #[inline]
    fn range_u64(&mut self, lo: u64, hi_exclusive: u64) -> u64 {
        if hi_exclusive <= lo {
            return lo;
        }
        lo + (self.next_u64() % (hi_exclusive - lo))
    }

    #[inline]
    fn pick<'a, T>(&mut self, slice: &'a [T]) -> &'a T {
        &slice[(self.next_u64() as usize) % slice.len()]
    }
}

const MILESTONES: &[(&str, &str, &str)] = &[
    ("M0", "Core Runtime & F* Spec", "#3B82F6"),
    ("M1", "Pulse Concurrency Proofs", "#10B981"),
    ("M2", "Distributed Scheduler & Fleet Mesh", "#8B5CF6"),
    ("M3", "Zero-Copy Storage & Compaction", "#F59E0B"),
    ("M4", "End-to-End Verification & Chaos", "#EC4899"),
    ("M5", "Release Hardening & Benchmarks", "#06B6D4"),
];

const AGENTS: &[&str] = &["claude-code", "codex", "gemini-cli", "amp"];

const CRATES: &[&str] = &[
    "grip-core",
    "grip-pulse",
    "grip-verifier",
    "grip-scheduler",
    "grip-net",
    "grip-storage",
    "grip-consensus",
    "grip-cli",
];

const MODULES: &[&str] = &[
    "Pulse.StateInvariant",
    "Grip.LinearChannel",
    "Grip.LockFreeRing",
    "Grip.QuorumLease",
    "Grip.WalCompactor",
    "Grip.SnapSync",
];

/// Generate an in-memory synthetic fleet of `config.session_count` sessions
/// plus matching sidecar metadata.
pub fn generate_synthetic_fleet_sessions(
    config: &SyntheticFleetConfig,
) -> (Vec<IngestedSession>, FleetSessionsSidecar) {
    let mut rng = SplitMix64::new(config.seed);
    let session_count = config.session_count.max(1);
    let host_count = config.host_count.max(1);

    let hosts: Vec<String> = (1..=host_count).map(|i| format!("fleet-{i:02}")).collect();
    let host_drift =
        |h_idx: usize| -> i64 { config.inject_host_skew_ms.get(h_idx).copied().unwrap_or(0) };

    let mut sidecar = FleetSessionsSidecar {
        bundle_id: Some(format!("synthetic-fleet-{session_count}")),
        title: Some(format!(
            "GRIP Autonomous Fleet Build ({session_count} Sessions)"
        )),
        hosts: BTreeMap::new(),
        milestones: BTreeMap::new(),
        sessions: BTreeMap::new(),
    };

    for (i, h) in hosts.iter().enumerate() {
        sidecar.hosts.insert(
            h.clone(),
            HostSidecarMeta {
                label: Some(format!("builder-eu-{}", i + 1)),
                clock_skew_ms: None,
            },
        );
    }
    for &(id, title, color) in MILESTONES {
        sidecar.milestones.insert(
            id.to_owned(),
            MilestoneSidecarMeta {
                title: Some(title.to_owned()),
                color: Some(color.to_owned()),
            },
        );
    }

    let coord_count = MILESTONES.len().min(session_count.saturating_sub(1));
    let mut true_starts: Vec<u64> = Vec::with_capacity(session_count);
    let mut session_ids: Vec<String> = Vec::with_capacity(session_count);
    let mut host_indices: Vec<usize> = Vec::with_capacity(session_count);
    let mut parent_indices: Vec<Option<usize>> = Vec::with_capacity(session_count);
    let mut roles: Vec<SessionRole> = Vec::with_capacity(session_count);
    let mut milestone_indices: Vec<usize> = Vec::with_capacity(session_count);

    // Pre-assign hierarchy, hosts, milestones, and true synchronized start times.
    for idx in 0..session_count {
        if idx == 0 {
            session_ids.push("sess-mgr-000".to_owned());
            host_indices.push(0);
            parent_indices.push(None);
            roles.push(SessionRole::Manager);
            milestone_indices.push(0);
            true_starts.push(config.base_ts_ms);
        } else if idx <= coord_count {
            let m_idx = idx - 1;
            session_ids.push(format!("sess-coord-{idx:03}"));
            host_indices.push(idx % host_count);
            parent_indices.push(Some(0));
            roles.push(SessionRole::Coord);
            milestone_indices.push(m_idx);
            let wave_start =
                config.base_ts_ms + ((m_idx as u64) * config.campaign_duration_ms / 10) + 500;
            true_starts.push(wave_start);
        } else {
            let worker_num = idx - coord_count;
            let m_idx = (worker_num - 1) % MILESTONES.len();
            let role = match worker_num % 10 {
                0 => SessionRole::Supervisor,
                8 | 9 => SessionRole::Review,
                _ => SessionRole::Impl,
            };
            let prefix = match role {
                SessionRole::Impl => "impl",
                SessionRole::Review => "rev",
                SessionRole::Supervisor => "sup",
                _ => "wrk",
            };
            session_ids.push(format!("sess-{prefix}-{idx:03}"));
            host_indices.push(idx % host_count);
            let parent_idx = 1 + (m_idx % coord_count.max(1));
            parent_indices.push(Some(parent_idx));
            roles.push(role);
            milestone_indices.push(m_idx);

            // Spawn waves clustered into bursts after coordinator start.
            let parent_start = true_starts[parent_idx];
            let burst_wave = ((worker_num - 1) / 12) as u64;
            let jitter = rng.range_u64(80, 1_400);
            let start = parent_start + 400 + burst_wave * 2_200 + jitter;
            true_starts.push(
                start.min(config.base_ts_ms + config.campaign_duration_ms.saturating_sub(8_000)),
            );
        }
    }

    // Track child spawn events to emit on parent sessions.
    let mut parent_spawns: BTreeMap<usize, Vec<(String, u64)>> = BTreeMap::new();
    for idx in 1..session_count {
        if let Some(p_idx) = parent_indices[idx] {
            let spawn_true_ms = true_starts[idx].saturating_sub(rng.range_u64(50, 250));
            let spawn_true_ms = spawn_true_ms.max(true_starts[p_idx]);
            parent_spawns
                .entry(p_idx)
                .or_default()
                .push((session_ids[idx].clone(), spawn_true_ms));
        }
    }

    let mut sessions = Vec::with_capacity(session_count);
    for idx in 0..session_count {
        let session_id = session_ids[idx].clone();
        let h_idx = host_indices[idx];
        let host = hosts[h_idx].clone();
        let drift = host_drift(h_idx);
        let to_raw_ms = |true_ms: u64| -> u64 {
            if drift >= 0 {
                true_ms.saturating_add(drift as u64)
            } else {
                true_ms.saturating_sub(drift.unsigned_abs())
            }
        };

        let true_start = true_starts[idx];
        let true_dur = if idx == 0 {
            config.campaign_duration_ms
        } else if idx <= coord_count {
            (config.campaign_duration_ms / 2).max(20_000)
        } else {
            rng.range_u64(14_000, 48_000)
        };
        let true_end = (true_start + true_dur).min(config.base_ts_ms + config.campaign_duration_ms);

        let role = roles[idx];
        let agent = (*rng.pick(AGENTS)).to_owned();
        let milestone = MILESTONES[milestone_indices[idx]].0.to_owned();
        let crate_name = *rng.pick(CRATES);
        let module_name = *rng.pick(MODULES);

        let (initial_cols, initial_rows) = match idx % 4 {
            0 => (120u16, 36u16),
            1 => (100u16, 30u16),
            2 => (120u16, 32u16),
            _ => (110u16, 34u16),
        };

        let mut pty_events = Vec::new();
        let mut semantic_events = Vec::new();
        let mut commits = Vec::new();
        let mut byte_off: u64 = 0;

        // Initial banner with 24-bit TrueColor & Unicode box drawing.
        let banner = format!(
            "\x1b[1;38;2;59;130;246m┌─ Agent Harbor · {session_id} ({agent}) · {host} · {milestone} ─┐\x1b[0m\r\n\
             \x1b[2mWorkspace: github.com/agent-harbor/grip · crate={crate_name}\x1b[0m\r\n"
        );
        let b_bytes = banner.into_bytes();
        pty_events.push(RawPtyEvent::Data {
            raw_ts_ns: to_raw_ms(true_start) * 1_000_000,
            start_byte_off: byte_off,
            data: b_bytes.clone(),
        });
        byte_off += b_bytes.len() as u64;

        let bursts = config.bursts_per_session.max(4);
        let step_ms = (true_end.saturating_sub(true_start) / bursts as u64).max(120);

        for b in 1..bursts {
            let t_true = (true_start + (b as u64) * step_ms).min(true_end);
            // Optional fleet-wide quiet dead-air window in the middle of the run.
            if config.include_dead_air_gap {
                let gap_lo = config.base_ts_ms + config.campaign_duration_ms / 3;
                let gap_hi = gap_lo + 14_000;
                if t_true >= gap_lo && t_true < gap_hi {
                    continue;
                }
            }
            let raw_ms = to_raw_ms(t_true);

            // Occasional mid-session resize on 10% of sessions.
            if b == bursts / 2 && idx % 10 == 3 {
                pty_events.push(RawPtyEvent::Resize {
                    raw_ts_ns: raw_ms * 1_000_000,
                    cols: initial_cols + 10,
                    rows: initial_rows,
                });
            }

            let chunk_str = match b % 6 {
                0 => format!(
                    "\x1b[38;5;39m   Compiling\x1b[0m {crate_name} v0.6.19 (step {b}/{bursts})\r\n"
                ),
                1 => format!(
                    "\x1b[38;2;16;185;129m⚡ Verifying\x1b[0m {module_name} lemma_{b} ... \x1b[1;32m✓ OK\x1b[0m ({} ms)\r\n",
                    rng.range_u64(4, 85)
                ),
                2 => format!(
                    "\r\x1b[38;5;214m[progress {:3}%]\x1b[0m building objects ({b}/{bursts})   ",
                    (b * 100) / bursts
                ),
                3 => format!(
                    "\r\n\x1b[38;5;45mrunning {} tests\x1b[0m ... \x1b[1;32mok\x1b[0m\r\n",
                    rng.range_u64(12, 180)
                ),
                4 => format!(
                    "\x1b[3m// diff: crates/{crate_name}/src/lib.rs (+{} -{})\x1b[0m\r\n",
                    rng.range_u64(5, 90),
                    rng.range_u64(1, 30)
                ),
                _ => format!(
                    "  checked invariant #{b} on {host} — \x1b[4mzero regressions\x1b[0m\r\n"
                ),
            };
            let data = chunk_str.into_bytes();
            pty_events.push(RawPtyEvent::Data {
                raw_ts_ns: raw_ms * 1_000_000,
                start_byte_off: byte_off,
                data: data.clone(),
            });
            byte_off += data.len() as u64;

            // Inject realistic semantic events on selected sessions.
            if b == bursts / 3 && idx % 11 == 2 {
                semantic_events.push(SemanticEvent {
                    ts_ms: raw_ms,
                    kind: SemanticEventKind::InboxDecision,
                    label: format!("Inbox approval requested for {crate_name} migration"),
                    severity: EventSeverity::Warning,
                    anchor_byte: Some(byte_off),
                });
            }
            if b == bursts / 2 && idx % 13 == 4 {
                semantic_events.push(SemanticEvent {
                    ts_ms: raw_ms,
                    kind: SemanticEventKind::AntiHaltingRecovery,
                    label: "Deadlock detected -> Anti-Halting auto-resumed worker".to_owned(),
                    severity: EventSeverity::Warning,
                    anchor_byte: Some(byte_off),
                });
            }
            if b == (bursts * 2) / 3 && idx % 17 == 5 {
                semantic_events.push(SemanticEvent {
                    ts_ms: raw_ms,
                    kind: SemanticEventKind::OverloadHold,
                    label: "Proxy overload hold absorbed (429 backoff)".to_owned(),
                    severity: EventSeverity::Warning,
                    anchor_byte: Some(byte_off),
                });
            }
            if b == bursts - 2 {
                let passed = rng.range_u64(24, 210);
                semantic_events.push(SemanticEvent {
                    ts_ms: raw_ms,
                    kind: SemanticEventKind::TestPass,
                    label: format!("cargo test -p {crate_name} ({passed} passed)"),
                    severity: EventSeverity::Success,
                    anchor_byte: Some(byte_off),
                });
            }
        }

        // Land a commit on ~40% of implementer/coordinator sessions.
        if idx % 3 == 0 {
            let commit_raw_ms = to_raw_ms(true_end.saturating_sub(800).max(true_start));
            let sha_seed = format!("grip-commit-{}-{idx}", config.seed);
            let sha = hex::encode(Sha256::digest(sha_seed.as_bytes()));
            let short_sha: String = sha.chars().take(7).collect();
            let msg = format!("Verify {module_name} invariant in {crate_name}");
            commits.push(CommitEntry {
                sha,
                short_sha,
                branch: format!("agents/{}", milestone.to_ascii_lowercase()),
                message_summary: msg.clone(),
                ts_ms: commit_raw_ms,
            });
            semantic_events.push(SemanticEvent {
                ts_ms: commit_raw_ms,
                kind: SemanticEventKind::Commit,
                label: msg,
                severity: EventSeverity::Success,
                anchor_byte: Some(byte_off),
            });
        }

        if idx > 0 && idx <= coord_count {
            semantic_events.push(SemanticEvent {
                ts_ms: to_raw_ms(true_end),
                kind: SemanticEventKind::MilestoneDone,
                label: format!("Milestone {milestone} landed green"),
                severity: EventSeverity::Success,
                anchor_byte: Some(byte_off),
            });
        }

        let exit_status = if idx % 37 == 19 {
            semantic_events.push(SemanticEvent {
                ts_ms: to_raw_ms(true_end),
                kind: SemanticEventKind::Error,
                label: format!("Worker {session_id} exited with verification mismatch"),
                severity: EventSeverity::Error,
                anchor_byte: Some(byte_off),
            });
            ExitStatus::Failed
        } else {
            ExitStatus::Completed
        };

        let spawned_children = parent_spawns
            .get(&idx)
            .map(|links| {
                links
                    .iter()
                    .map(|(child_id, t_true)| RawSpawnLink {
                        parent_session_id: session_id.clone(),
                        child_session_id: child_id.clone(),
                        spawn_raw_ts_ms: to_raw_ms(*t_true),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let source_hash = hex::encode(Sha256::digest(
            format!("synthetic-ahr-{}-{session_id}", config.seed).as_bytes(),
        ));

        sidecar.sessions.insert(
            session_id.clone(),
            SessionSidecarMeta {
                parent_session_id: parent_indices[idx].map(|p| session_ids[p].clone()),
                host: Some(host.clone()),
                agent: Some(agent.clone()),
                role: Some(role),
                milestone: Some(milestone.clone()),
                repo: Some("github.com/agent-harbor/grip".to_owned()),
                initial_cols: Some(initial_cols),
                initial_rows: Some(initial_rows),
                exit_status: Some(exit_status),
                download_url: None,
                spawned_at_raw_ms: None,
                commits: commits.clone(),
            },
        );

        sessions.push(IngestedSession {
            session_id: session_id.clone(),
            parent_session_id: parent_indices[idx].map(|p| session_ids[p].clone()),
            host,
            agent,
            role,
            milestone,
            repo: "github.com/agent-harbor/grip".to_owned(),
            raw_started_at_ms: to_raw_ms(true_start),
            raw_ended_at_ms: to_raw_ms(true_end),
            initial_cols,
            initial_rows,
            exit_status,
            source_filename: format!("{session_id}.ahr"),
            source_ahr_sha256: source_hash,
            download_url: None,
            pty_events,
            commits,
            semantic_events,
            spawned_children,
        });
    }

    (sessions, sidecar)
}

/// Write a synthetic fleet corpus to real `.ahr` files on disk (mixing
/// standalone `.ahr` files and split `{session_id}/{recording,events}.ahr`
/// directories) plus `fleet-sessions.json`.
pub fn write_synthetic_ahr_corpus(
    config: &SyntheticFleetConfig,
    out_dir: &Path,
) -> Result<std::path::PathBuf, BuildError> {
    fs::create_dir_all(out_dir).map_err(|source| BuildError::Io {
        path: out_dir.to_path_buf(),
        source,
    })?;
    let (sessions, sidecar) = generate_synthetic_fleet_sessions(config);

    for (idx, sess) in sessions.iter().enumerate() {
        let split_mode = idx % 2 == 0;
        let (rec_path, ev_path) = if split_mode {
            let dir = out_dir.join(&sess.session_id);
            fs::create_dir_all(&dir).map_err(|source| BuildError::Io {
                path: dir.clone(),
                source,
            })?;
            (dir.join("recording.ahr"), Some(dir.join("events.ahr")))
        } else {
            (out_dir.join(format!("{}.ahr", sess.session_id)), None)
        };

        let map_ahr_err = |path: &Path| {
            let p = path.to_path_buf();
            move |e: anyhow::Error| BuildError::AhrWrite {
                path: p,
                detail: e.to_string(),
            }
        };

        let mut rec_writer = AhrWriter::create(&rec_path, WriterConfig::default())
            .map_err(map_ahr_err(&rec_path))?;

        // Initial resize record
        rec_writer
            .append_record(Record::Resize(RecResize::new(
                sess.raw_started_at_ms * 1_000_000,
                sess.initial_cols,
                sess.initial_rows,
            )))
            .map_err(map_ahr_err(&rec_path))?;

        for ev in &sess.pty_events {
            match ev {
                RawPtyEvent::Data {
                    raw_ts_ns,
                    start_byte_off,
                    data,
                } => {
                    rec_writer
                        .append_record(Record::Data(RecData::new(
                            *raw_ts_ns,
                            *start_byte_off,
                            data.clone(),
                        )))
                        .map_err(map_ahr_err(&rec_path))?;
                }
                RawPtyEvent::Resize {
                    raw_ts_ns,
                    cols,
                    rows,
                } => {
                    rec_writer
                        .append_record(Record::Resize(RecResize::new(*raw_ts_ns, *cols, *rows)))
                        .map_err(map_ahr_err(&rec_path))?;
                }
            }
        }

        // Build structured event records.
        let mut event_records: Vec<Record> = Vec::new();
        let mut ev_idx = 0u32;
        let push_session_ev =
            |records: &mut Vec<Record>, ev_idx: &mut u32, ts_ms: u64, ev: SessionEvent| {
                let tag = session_event_kind_tag(&ev);
                let payload = serde_json::to_vec(&ev).unwrap();
                records.push(Record::AgentEvent(RecAgentEvent::new(
                    ts_ms * 1_000_000,
                    *ev_idx,
                    tag,
                    payload,
                )));
                *ev_idx += 1;
            };

        push_session_ev(
            &mut event_records,
            &mut ev_idx,
            sess.raw_started_at_ms,
            SessionEvent::SessionStarted(SessionStartedEvent {
                associated_account: None,
                associated_provider: Some(sess.agent.as_bytes().to_vec()),
                llm_policy: None,
                timestamp: sess.raw_started_at_ms / 1000,
            }),
        );
        push_session_ev(
            &mut event_records,
            &mut ev_idx,
            sess.raw_started_at_ms,
            SessionEvent::FleetHost(SessionFleetHostEvent {
                kind: b"host_started".to_vec(),
                host: sess.host.as_bytes().to_vec(),
                os: b"linux".to_vec(),
                command: None,
                exit_code: None,
                output: None,
                stream: None,
                message: None,
                timestamp: sess.raw_started_at_ms / 1000,
            }),
        );

        for spawn in &sess.spawned_children {
            push_session_ev(
                &mut event_records,
                &mut ev_idx,
                spawn.spawn_raw_ts_ms,
                SessionEvent::SubAgent(SessionSubAgentEvent {
                    sub_agent_id: spawn.child_session_id.as_bytes().to_vec(),
                    parent_session_id: spawn.parent_session_id.as_bytes().to_vec(),
                    inner_event: b"{}".to_vec(),
                    timestamp: spawn.spawn_raw_ts_ms / 1000,
                }),
            );
        }

        for sev in &sess.semantic_events {
            match sev.kind {
                SemanticEventKind::InboxDecision => {
                    push_session_ev(
                        &mut event_records,
                        &mut ev_idx,
                        sev.ts_ms,
                        SessionEvent::SessionAwaitingInput(SessionAwaitingInputEvent {
                            request: sev.label.as_bytes().to_vec(),
                            timestamp: sev.ts_ms / 1000,
                        }),
                    );
                }
                SemanticEventKind::AntiHaltingRecovery => {
                    push_session_ev(
                        &mut event_records,
                        &mut ev_idx,
                        sev.ts_ms,
                        SessionEvent::AntiHaltingResumeConfirmed(
                            SessionAntiHaltingResumeConfirmedEvent {
                                intervention_id: format!("ah-int-{idx}").into_bytes(),
                                stall_type: b"deadlock".to_vec(),
                                timestamp: sev.ts_ms / 1000,
                            },
                        ),
                    );
                }
                SemanticEventKind::OverloadHold => {
                    push_session_ev(
                        &mut event_records,
                        &mut ev_idx,
                        sev.ts_ms,
                        SessionEvent::ProxyOverloadHold(SessionProxyOverloadHoldEvent {
                            sequence_id: format!("seq-{idx}").into_bytes(),
                            phase: b"handed_off".to_vec(),
                            outcome: Vec::new(),
                            transport: b"rewriting-http".to_vec(),
                            attempts: 2,
                            waited_ms: 500,
                            retry_after_secs: 2,
                            handoffs: 1,
                            held_ms: 1500,
                            timestamp: sev.ts_ms,
                        }),
                    );
                }
                SemanticEventKind::Snapshot => {
                    event_records.push(Record::Snapshot(RecSnapshot::new_without_events(
                        sev.ts_ms * 1_000_000,
                        idx as u64,
                        sev.anchor_byte.unwrap_or(0),
                        sev.label.clone(),
                    )));
                }
                SemanticEventKind::TestPass | SemanticEventKind::MilestoneDone => {
                    push_session_ev(
                        &mut event_records,
                        &mut ev_idx,
                        sev.ts_ms,
                        SessionEvent::Log(SessionLogEvent {
                            level: SessionLogLevel::Info,
                            message: sev.label.as_bytes().to_vec(),
                            tool_execution_id: None,
                            timestamp: sev.ts_ms / 1000,
                        }),
                    );
                }
                _ => {}
            }
        }

        for commit in &sess.commits {
            push_session_ev(
                &mut event_records,
                &mut ev_idx,
                commit.ts_ms,
                SessionEvent::SessionGitCommitAttributed(SessionGitCommitAttributedEvent {
                    session_id: sess.session_id.as_bytes().to_vec(),
                    repo_fingerprint: vec![b'0'; 64],
                    project_fingerprint: vec![b'1'; 64],
                    commit_sha: commit.sha.as_bytes().to_vec(),
                    parent_shas: Vec::new(),
                    authored_at: b"2026-12-15T23:00:00Z".to_vec(),
                    lines_added: 42,
                    lines_removed: 7,
                    doc_lines_delta: 0,
                    timestamp: commit.ts_ms / 1000,
                }),
            );
        }

        push_session_ev(
            &mut event_records,
            &mut ev_idx,
            sess.raw_ended_at_ms,
            SessionEvent::SessionEnded(SessionEndedEvent {
                outcome: match sess.exit_status {
                    ExitStatus::Completed | ExitStatus::Running => SessionEndOutcome::Completed,
                    ExitStatus::Failed => SessionEndOutcome::Failed,
                    ExitStatus::Cancelled => SessionEndOutcome::Cancelled,
                },
                timestamp: sess.raw_ended_at_ms / 1000,
            }),
        );

        if let Some(ev_p) = ev_path {
            let mut ev_writer =
                AhrWriter::create(&ev_p, WriterConfig::default()).map_err(map_ahr_err(&ev_p))?;
            for rec in event_records {
                ev_writer.append_record(rec).map_err(map_ahr_err(&ev_p))?;
            }
            ev_writer.finalize().map_err(map_ahr_err(&ev_p))?;
        } else {
            for rec in event_records {
                rec_writer.append_record(rec).map_err(map_ahr_err(&rec_path))?;
            }
        }

        rec_writer.finalize().map_err(map_ahr_err(&rec_path))?;
    }

    let sidecar_path = out_dir.join("fleet-sessions.json");
    let sidecar_bytes = serde_json::to_vec_pretty(&sidecar)?;
    fs::write(&sidecar_path, sidecar_bytes).map_err(|source| BuildError::Io {
        path: sidecar_path.clone(),
        source,
    })?;

    Ok(sidecar_path)
}

/// Assemble a synthetic fleet directly into an [`AssembledBundle`] in memory.
pub fn assemble_synthetic_bundle(
    config: &SyntheticFleetConfig,
    index_config: VtIndexConfig,
    curation: CurationConfig,
) -> Result<AssembledBundle, BuildError> {
    let (sessions, sidecar) = generate_synthetic_fleet_sessions(config);
    let options = BuildOptions {
        bundle_id: sidecar.bundle_id.clone(),
        title: sidecar.title.clone(),
        index: index_config,
        curation,
        ..BuildOptions::default()
    };
    assemble_from_ingested(sessions, Some(&sidecar), &options)
}

/// Generate and write a complete synthetic fleet bundle (default 250 sessions)
/// as either an unpacked static directory or a portable single-file `.ahrc`.
pub fn generate_synthetic_bundle(
    config: &SyntheticFleetConfig,
    out_path: &Path,
    mode: ContainerMode,
    index_config: VtIndexConfig,
    curation: CurationConfig,
) -> Result<ReplayManifest, BuildError> {
    let assembled = assemble_synthetic_bundle(config, index_config, curation)?;
    let manifest = match mode {
        ContainerMode::Directory => write_directory_bundle(&assembled, out_path)?,
        ContainerMode::SingleFile => write_ahrc_bundle(&assembled, out_path)?,
    };
    Ok(manifest)
}
