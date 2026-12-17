// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Infinite-Canvas Multi-Session Replay Rust indexer, binary `AHCF`/`AHCR`
//! container codec, deterministic curation/redaction engine, and 250-session
//! synthetic fleet bundle generator.
//!
//! Normative specification: `specs/Infinite-Canvas-Session-Replay.md` §2
//! (`ICSR-AREQ1..3`) and §4.

pub mod ahcf;
pub mod bundle;
pub mod choreography;
pub mod clock_skew;
pub mod curation;
pub mod ingest;
pub mod manifest;
pub mod synthetic;
pub mod vt_indexer;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ah_vault_crypto::wrap::RecipientKeypair;
use chrono::{DateTime, SecondsFormat, Utc};
use rayon::prelude::*;

pub use ahcf::{
    AhcfChunk, AhcfChunkBuilder, AhcfHeader, CellText, DeltaRecord, DirtyCellSpan, DirtyRow,
    KeyframeIndexEntry, KeyframeRecord, MedLodRaster, PackedCell, ScreenGrid, compress_bytes,
    decompress_bytes, pack_vt100_color, xterm256_to_rgba,
};
pub use bundle::{
    AHCR_CHUNK_ALIGN, AHCR_MAGIC, AHCR_VERSION, AhcrHeader, AhrcReader, AhrcToc, AhrcTocEntry,
    AssembledBundle, BundleError, BundleValidationReport, ByteRangeSource, FileRangeSource,
    SliceRangeSource, validate_bundle, write_ahrc_bundle, write_directory_bundle,
};
pub use choreography::{
    CHOREOGRAPHY_SCHEMA_VERSION, CameraKeyframe, CameraTarget, CaptionMarker,
    ChoreographyDiagnostic, ChoreographyDocument, ChoreographyError, DEFAULT_CHOREOGRAPHY_FPS,
    HudConfig, MAX_ANCHOR_SCALE_FACTOR, TimeAnchor, TimeWarpEasing, TimeWarpKeyframe,
    load_and_validate_choreography, parse_choreography_str, serialize_choreography_json,
    validate_choreography,
};
pub use clock_skew::{
    CausalConstraint, ClockSkewError, ClockSkewSolution, apply_skew_ms, solve_clock_skew,
    solve_difference_constraints,
};
pub use curation::{
    CurationConfig, CurationError, DeadAirConfig, LiteralRedactionRule, RedactionConfig,
    RedactionStyle, Redactor, RegexRedactionRule, detect_dead_air_spans, extract_bookmarks,
};
pub use ingest::{
    DiscoveredSessionSource, IngestError, IngestedSession, RawPtyEvent, RawSpawnLink,
    collect_spawn_links, discover_sessions, ingest_session, load_sidecar, read_ahr_records,
};
pub use manifest::{
    Bookmark, CommitEntry, CompressionKind, ContainerMeta, ContainerMode, DeadAirSpan,
    EventSeverity, ExitStatus, FleetSessionsSidecar, FrameChunkRef, HostEntry, HostSidecarMeta,
    MANIFEST_SCHEMA_VERSION, MilestoneEntry, MilestoneSidecarMeta, RedactionReport, ReplayManifest,
    SemanticEvent, SemanticEventKind, SessionEntry, SessionRole, SessionSidecarMeta, SourceAhrMeta,
    ThroughputSeries, ThroughputSeriesRef, TimeRange, default_milestone_color,
    serialize_manifest_json,
};
pub use synthetic::{
    SyntheticFleetConfig, assemble_synthetic_bundle, generate_synthetic_bundle,
    generate_synthetic_fleet_sessions, write_synthetic_ahr_corpus,
};
pub use vt_indexer::{
    EncodedFrameChunk, IndexedSessionData, VtIndexConfig, index_session, reference_vt100_replay_at,
};

/// Errors produced by the top-level replay bundle build pipeline.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    #[error("ingestion error: {0}")]
    Ingest(#[from] IngestError),
    #[error("clock-skew normalization error: {0}")]
    ClockSkew(#[from] ClockSkewError),
    #[error("curation error: {0}")]
    Curation(#[from] CurationError),
    #[error("bundle error: {0}")]
    Bundle(#[from] BundleError),
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("indexing I/O error: {0}")]
    IndexIo(#[from] std::io::Error),
    #[error("AHR writer error at {path}: {detail}")]
    AhrWrite { path: PathBuf, detail: String },
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("no sessions provided to build bundle")]
    EmptyFleet,
}

/// Top-level options controlling [`build_replay_bundle`].
pub struct BuildOptions {
    pub bundle_id: Option<String>,
    pub title: Option<String>,
    /// Optional explicit RFC3339 `created_at` string. When `None`, derived
    /// deterministically from `time_range.end_ms` so repeated builds are
    /// bit-identical.
    pub created_at_override: Option<String>,
    pub mode: ContainerMode,
    pub index: VtIndexConfig,
    pub curation: CurationConfig,
    /// Optional explicit per-host clock-skew overrides (`host -> ms`).
    pub explicit_clock_skew_ms: BTreeMap<String, i64>,
    /// Optional path to `fleet-sessions.json` sidecar metadata.
    pub sidecar_path: Option<PathBuf>,
    /// Optional recipient keypair for unsealing `AHRE` v1 recordings.
    pub recipient_key: Option<RecipientKeypair>,
}

impl std::fmt::Debug for BuildOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuildOptions")
            .field("bundle_id", &self.bundle_id)
            .field("title", &self.title)
            .field("created_at_override", &self.created_at_override)
            .field("mode", &self.mode)
            .field("index", &self.index)
            .field("curation", &self.curation)
            .field("explicit_clock_skew_ms", &self.explicit_clock_skew_ms)
            .field("sidecar_path", &self.sidecar_path)
            .field(
                "recipient_key",
                &self.recipient_key.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            bundle_id: None,
            title: None,
            created_at_override: None,
            mode: ContainerMode::Directory,
            index: VtIndexConfig::default(),
            curation: CurationConfig::default(),
            explicit_clock_skew_ms: BTreeMap::new(),
            sidecar_path: None,
            recipient_key: None,
        }
    }
}

/// End-to-end pipeline: discover `.ahr`/`.ahre` inputs, unseal & fuse records,
/// normalize cross-host clock skew, index every session in parallel through
/// headless `vt100`, run deterministic redaction/dead-air/bookmark curation,
/// and write either an unpacked static directory or a portable `.ahrc` bundle.
pub fn build_replay_bundle(
    inputs: &[PathBuf],
    out_path: &Path,
    options: &BuildOptions,
) -> Result<ReplayManifest, BuildError> {
    build_replay_bundle_with_jobs(inputs, out_path, options, None)
}

/// Variant of [`build_replay_bundle`] allowing an explicit Rayon worker thread
/// count (`jobs = Some(n)`).
pub fn build_replay_bundle_with_jobs(
    inputs: &[PathBuf],
    out_path: &Path,
    options: &BuildOptions,
    jobs: Option<usize>,
) -> Result<ReplayManifest, BuildError> {
    let assembled = if let Some(n) = jobs.filter(|&n| n > 0) {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(n)
            .build()
            .map_err(|e| BuildError::IndexIo(std::io::Error::other(e.to_string())))?;
        pool.install(|| assemble_replay_bundle(inputs, options))?
    } else {
        assemble_replay_bundle(inputs, options)?
    };
    let manifest = match options.mode {
        ContainerMode::Directory => write_directory_bundle(&assembled, out_path)?,
        ContainerMode::SingleFile => write_ahrc_bundle(&assembled, out_path)?,
    };
    Ok(manifest)
}

/// Run the full ingestion + clock-skew + VT indexing + curation pipeline and
/// return the in-memory [`AssembledBundle`].
pub fn assemble_replay_bundle(
    inputs: &[PathBuf],
    options: &BuildOptions,
) -> Result<AssembledBundle, BuildError> {
    let sidecar = match &options.sidecar_path {
        Some(path) => Some(load_sidecar(path)?),
        None => {
            // Auto-detect `fleet-sessions.json` inside a single input directory if present.
            if inputs.len() == 1 && inputs[0].is_dir() {
                let candidate = inputs[0].join("fleet-sessions.json");
                if candidate.is_file() {
                    Some(load_sidecar(&candidate)?)
                } else {
                    None
                }
            } else {
                None
            }
        }
    };

    let discovered = discover_sessions(inputs)?;

    // Ingest sessions in parallel while preserving deterministic ordering.
    let ingested_results: Vec<Result<IngestedSession, IngestError>> = discovered
        .par_iter()
        .map(|src| {
            let meta = sidecar.as_ref().and_then(|s| s.sessions.get(&src.session_id));
            ingest_session(src, meta, options.recipient_key.as_ref())
        })
        .collect();

    let mut sessions = Vec::with_capacity(ingested_results.len());
    for res in ingested_results {
        sessions.push(res?);
    }

    assemble_from_ingested(sessions, sidecar.as_ref(), options)
}

/// Assemble an [`AssembledBundle`] directly from already-ingested sessions.
pub fn assemble_from_ingested(
    mut sessions: Vec<IngestedSession>,
    sidecar: Option<&FleetSessionsSidecar>,
    options: &BuildOptions,
) -> Result<AssembledBundle, BuildError> {
    if sessions.is_empty() {
        return Err(BuildError::EmptyFleet);
    }

    // Canonical session order for 100% deterministic manifests & container offsets.
    sessions.sort_by(|a, b| a.session_id.cmp(&b.session_id));

    // Merge sidecar host skew overrides with explicit CLI/option skew overrides
    // (explicit options win over sidecar).
    let mut explicit_skews = BTreeMap::new();
    if let Some(sc) = sidecar {
        for (host, meta) in &sc.hosts {
            if let Some(skew) = meta.clock_skew_ms {
                explicit_skews.insert(host.clone(), skew);
            }
        }
    }
    for (host, &skew) in &options.explicit_clock_skew_ms {
        explicit_skews.insert(host.clone(), skew);
    }

    let spawn_links = collect_spawn_links(&sessions);
    let clock_solution = solve_clock_skew(&sessions, &spawn_links, &explicit_skews)?;

    let redactor = Redactor::new(options.curation.redaction.clone())?;

    // Parallel headless VT indexing across sessions via Rayon.
    let indexed_results: Vec<Result<IndexedSessionData, std::io::Error>> = sessions
        .par_iter()
        .map(|sess| {
            let skew = clock_solution.host_skews_ms.get(&sess.host).copied().unwrap_or(0);
            index_session(sess, skew, options.index, &redactor)
        })
        .collect();

    let mut indexed_data = Vec::with_capacity(indexed_results.len());
    for res in indexed_results {
        indexed_data.push(res?);
    }

    let mut assets: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut manifest_sessions: Vec<SessionEntry> = Vec::with_capacity(sessions.len());
    let mut all_throughput: Vec<ThroughputSeries> = Vec::with_capacity(sessions.len());
    let mut total_redaction_counts: BTreeMap<String, u64> = BTreeMap::new();

    let mut global_start_ms = u64::MAX;
    let mut global_end_ms = 0u64;

    for (sess, data) in sessions.into_iter().zip(indexed_data.into_iter()) {
        let skew = clock_solution.host_skews_ms.get(&sess.host).copied().unwrap_or(0);
        let started_at_ms = apply_skew_ms(sess.raw_started_at_ms, skew);
        let ended_at_ms = apply_skew_ms(sess.raw_ended_at_ms, skew).max(started_at_ms);

        global_start_ms = global_start_ms.min(started_at_ms);
        global_end_ms = global_end_ms.max(ended_at_ms);

        for (cat, count) in data.redaction_counts {
            *total_redaction_counts.entry(cat).or_insert(0) += count;
        }

        let tp_rel_path = format!("chunks/throughput/{}.bin", sess.session_id);
        let tp_bytes = data.throughput_series.encode();
        assets.insert(tp_rel_path.clone(), tp_bytes);
        let bucket_ms = data.throughput_series.bucket_ms;
        all_throughput.push(data.throughput_series);

        let mut frame_chunk_refs = Vec::with_capacity(data.frame_chunks.len());
        for chunk in data.frame_chunks {
            assets.insert(chunk.meta.path.clone(), chunk.compressed_bytes);
            frame_chunk_refs.push(chunk.meta);
        }

        let normalized_commits = sess
            .commits
            .into_iter()
            .map(|mut c| {
                c.ts_ms = apply_skew_ms(c.ts_ms, skew);
                c
            })
            .collect();

        let normalized_events = sess
            .semantic_events
            .into_iter()
            .map(|mut e| {
                e.ts_ms = apply_skew_ms(e.ts_ms, skew);
                e
            })
            .collect();

        let mut entry = SessionEntry {
            session_id: sess.session_id,
            parent_session_id: sess.parent_session_id,
            host: sess.host,
            agent: sess.agent,
            role: sess.role,
            milestone: sess.milestone,
            repo: sess.repo,
            started_at_ms,
            ended_at_ms,
            raw_started_at_ms: sess.raw_started_at_ms,
            raw_ended_at_ms: sess.raw_ended_at_ms,
            initial_cols: sess.initial_cols,
            initial_rows: sess.initial_rows,
            exit_status: sess.exit_status,
            source_ahr: SourceAhrMeta {
                filename: sess.source_filename,
                sha256: sess.source_ahr_sha256,
                download_url: sess.download_url,
            },
            commits: normalized_commits,
            events: normalized_events,
            throughput_series: ThroughputSeriesRef {
                bucket_ms,
                chunk_ref: tp_rel_path,
            },
            frame_chunks: frame_chunk_refs,
        };

        redactor.redact_session_metadata(&mut entry, &mut total_redaction_counts);
        manifest_sessions.push(entry);
    }

    if global_start_ms == u64::MAX {
        global_start_ms = 0;
    }

    // Build deterministic hosts[] list.
    let mut hosts_vec: Vec<HostEntry> = clock_solution
        .host_skews_ms
        .iter()
        .map(|(host_id, &skew)| {
            let raw_label = sidecar
                .and_then(|s| s.hosts.get(host_id))
                .and_then(|m| m.label.clone())
                .unwrap_or_else(|| host_id.clone());
            let label = redactor.redact_text(&raw_label, &mut total_redaction_counts);
            HostEntry {
                id: host_id.clone(),
                label,
                clock_skew_ms: skew,
            }
        })
        .collect();
    hosts_vec.sort_by(|a, b| a.id.cmp(&b.id));

    // Build deterministic milestones[] list aggregated from sessions.
    let mut milestone_bounds: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for s in &manifest_sessions {
        milestone_bounds
            .entry(s.milestone.clone())
            .and_modify(|(lo, hi)| {
                *lo = (*lo).min(s.started_at_ms);
                *hi = (*hi).max(s.ended_at_ms);
            })
            .or_insert((s.started_at_ms, s.ended_at_ms));
    }
    let milestones_vec: Vec<MilestoneEntry> = milestone_bounds
        .into_iter()
        .enumerate()
        .map(|(i, (id, (start_ms, end_ms)))| {
            let meta = sidecar.and_then(|s| s.milestones.get(&id));
            MilestoneEntry {
                title: meta.and_then(|m| m.title.clone()).unwrap_or_else(|| id.clone()),
                color: meta
                    .and_then(|m| m.color.clone())
                    .unwrap_or_else(|| default_milestone_color(i).to_owned()),
                id,
                start_ms,
                end_ms,
            }
        })
        .collect();

    // Dead-air spans & highlight bookmarks.
    let dead_air_spans = detect_dead_air_spans(
        &manifest_sessions,
        &all_throughput,
        global_start_ms,
        global_end_ms,
        options.curation.dead_air,
    );
    let bookmarks = extract_bookmarks(&manifest_sessions, &options.curation.bookmarks);

    let bundle_id = options
        .bundle_id
        .clone()
        .or_else(|| sidecar.and_then(|s| s.bundle_id.clone()))
        .unwrap_or_else(|| format!("replay-bundle-{}", manifest_sessions.len()));
    let title = options
        .title
        .clone()
        .or_else(|| sidecar.and_then(|s| s.title.clone()))
        .unwrap_or_else(|| {
            format!(
                "Multi-Session Replay ({} sessions)",
                manifest_sessions.len()
            )
        });
    let created_at = options.created_at_override.clone().unwrap_or_else(|| {
        DateTime::<Utc>::from_timestamp_millis(global_end_ms as i64)
            .unwrap_or_else(|| DateTime::<Utc>::from_timestamp(0, 0).unwrap())
            .to_rfc3339_opts(SecondsFormat::Secs, true)
    });

    let manifest = ReplayManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        bundle_id,
        title,
        created_at,
        time_range: TimeRange {
            start_ms: global_start_ms,
            end_ms: global_end_ms,
            duration_ms: global_end_ms.saturating_sub(global_start_ms),
        },
        container: ContainerMeta {
            mode: options.mode,
            compression: options.index.compression,
            chunk_duration_ms: options.index.chunk_duration_ms,
        },
        redaction: redactor.build_report(total_redaction_counts),
        hosts: hosts_vec,
        milestones: milestones_vec,
        dead_air_spans,
        bookmarks,
        sessions: manifest_sessions,
    };

    Ok(AssembledBundle { manifest, assets })
}
