// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Declarative camera & time-warp choreography DSL (`choreography.json` / `.yaml`,
//! schema v1) parser, validator, and manifest cross-checker.
//!
//! Normative specification: `specs/Infinite-Canvas-Session-Replay.md` §2
//! (`ICSR-AREQ8`, `ICSR-AREQ11`) and §6.2.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::manifest::ReplayManifest;

/// Supported choreography schema version.
pub const CHOREOGRAPHY_SCHEMA_VERSION: u32 = 1;

/// Default export frame rate when `fps` is omitted from choreography.
pub const DEFAULT_CHOREOGRAPHY_FPS: u32 = 60;

/// Maximum permitted anchor speed scaling factor (`MAX_ANCHOR_SCALE_FACTOR`).
pub const MAX_ANCHOR_SCALE_FACTOR: f64 = 5_000.0;

/// Valid layout mode names supported by the canvas layout engine.
pub const VALID_LAYOUT_MODES: &[&str] = &[
    "milestone_cluster",
    "host_grid",
    "hierarchy_tree",
    "timeline_spiral",
];

/// Valid ended-session rendering modes.
pub const VALID_ENDED_MODES: &[&str] = &["fade", "tombstone"];

/// Valid easing curves for time-warp speed and camera flight segments.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeWarpEasing {
    #[default]
    Linear,
    Smoothstep,
    EaseInOutCubic,
    EaseInOutExpo,
}

/// One speed keyframe in `time_warp[]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimeWarpKeyframe {
    pub at_s: f64,
    pub speed: f64,
    #[serde(default)]
    pub ease: TimeWarpEasing,
}

/// Optional exact timestamp lock in `time_anchors[]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimeAnchor {
    pub at_s: f64,
    pub replay_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Semantic or explicit camera keyframe target.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CameraTarget {
    FitAll {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        padding: Option<f64>,
    },
    FitActive {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        padding: Option<f64>,
    },
    FitMilestone {
        milestone: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        padding: Option<f64>,
    },
    FocusCluster {
        cluster: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        padding: Option<f64>,
    },
    FocusSession {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        zoom: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        padding: Option<f64>,
    },
    Pose {
        x: f64,
        y: f64,
        zoom: f64,
    },
}

fn default_camera_ease() -> TimeWarpEasing {
    TimeWarpEasing::EaseInOutCubic
}

fn default_spotlight_dim() -> f64 {
    1.0
}

/// One camera keyframe in `camera[]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraKeyframe {
    pub at_s: f64,
    pub target: CameraTarget,
    #[serde(default = "default_camera_ease")]
    pub ease: TimeWarpEasing,
    #[serde(default = "default_spotlight_dim")]
    pub spotlight_dim: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rho: Option<f64>,
}

/// Lower-third caption overlay marker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptionMarker {
    pub start_s: f64,
    pub end_s: f64,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestone: Option<String>,
}

fn default_true() -> bool {
    true
}

/// Export / interactive HUD visibility toggles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HudConfig {
    #[serde(default = "default_true")]
    pub show_clock: bool,
    #[serde(default = "default_true")]
    pub show_speed_badge: bool,
    #[serde(default = "default_true")]
    pub show_fleet_counters: bool,
    #[serde(default)]
    pub show_scrubber: bool,
}

impl Default for HudConfig {
    fn default() -> Self {
        Self {
            show_clock: true,
            show_speed_badge: true,
            show_fleet_counters: true,
            show_scrubber: false,
        }
    }
}

fn default_fps() -> u32 {
    DEFAULT_CHOREOGRAPHY_FPS
}

/// Declarative choreography document (schema version 1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChoreographyDocument {
    pub schema_version: u32,
    #[serde(default)]
    pub title: String,
    pub duration_s: f64,
    #[serde(default = "default_fps")]
    pub fps: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_layout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linger_presentation_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_replay_ms: Option<f64>,
    #[serde(default)]
    pub time_warp: Vec<TimeWarpKeyframe>,
    #[serde(default)]
    pub time_anchors: Vec<TimeAnchor>,
    #[serde(default)]
    pub camera: Vec<CameraKeyframe>,
    #[serde(default)]
    pub captions: Vec<CaptionMarker>,
    #[serde(default)]
    pub hud: HudConfig,
}

impl ChoreographyDocument {
    /// Synthesize a simple 1x linear choreography spanning a manifest when no
    /// explicit choreography file is supplied.
    pub fn default_for_manifest(manifest: &ReplayManifest, duration_s: f64, fps: u32) -> Self {
        let clamped_dur = if duration_s.is_finite() && duration_s > 0.0 {
            duration_s
        } else {
            (manifest.time_range.duration_ms as f64 / 1000.0).max(1.0)
        };
        let speed = ((manifest.time_range.duration_ms as f64 / 1000.0) / clamped_dur).max(0.1);
        Self {
            schema_version: CHOREOGRAPHY_SCHEMA_VERSION,
            title: manifest.title.clone(),
            duration_s: clamped_dur,
            fps: fps.max(1),
            initial_layout: Some("milestone_cluster".to_owned()),
            ended_mode: Some("tombstone".to_owned()),
            linger_presentation_s: Some(2.0),
            start_replay_ms: Some(manifest.time_range.start_ms as f64),
            time_warp: vec![
                TimeWarpKeyframe {
                    at_s: 0.0,
                    speed,
                    ease: TimeWarpEasing::Linear,
                },
                TimeWarpKeyframe {
                    at_s: clamped_dur,
                    speed,
                    ease: TimeWarpEasing::Linear,
                },
            ],
            time_anchors: Vec::new(),
            camera: vec![CameraKeyframe {
                at_s: 0.0,
                target: CameraTarget::FitAll {
                    padding: Some(120.0),
                },
                ease: TimeWarpEasing::Linear,
                spotlight_dim: 1.0,
                rho: None,
            }],
            captions: Vec::new(),
            hud: HudConfig::default(),
        }
    }
}

/// One structured validation diagnostic pointing to the offending path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoreographyDiagnostic {
    pub path: String,
    pub message: String,
}

/// Errors parsing or validating a choreography file.
#[derive(Debug, thiserror::Error)]
pub enum ChoreographyError {
    #[error("I/O error reading choreography `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse choreography JSON: {0}")]
    JsonParse(#[from] serde_json::Error),
    #[error("failed to parse choreography YAML: {0}")]
    YamlParse(#[from] serde_yaml::Error),
    #[error("invalid choreography: {}", format_diagnostics(.0))]
    Validation(Vec<ChoreographyDiagnostic>),
}

fn format_diagnostics(diags: &[ChoreographyDiagnostic]) -> String {
    diags
        .iter()
        .map(|d| format!("{}: {}", d.path, d.message))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Parse a choreography JSON or YAML string (auto-detecting format if `format_hint`
/// is `None`).
pub fn parse_choreography_str(
    input: &str,
    format_hint: Option<&str>,
) -> Result<ChoreographyDocument, ChoreographyError> {
    let trimmed = input.trim_start();
    let is_json = match format_hint.map(str::to_ascii_lowercase).as_deref() {
        Some("json") => true,
        Some("yaml" | "yml") => false,
        _ => trimmed.starts_with('{'),
    };
    if is_json {
        Ok(serde_json::from_str(input)?)
    } else {
        Ok(serde_yaml::from_str(input)?)
    }
}

/// Read, parse, and validate a choreography file (`.json`, `.yaml`, or `.yml`),
/// optionally cross-validating referenced sessions/milestones/hosts against `manifest`.
pub fn load_and_validate_choreography(
    path: &Path,
    manifest: Option<&ReplayManifest>,
) -> Result<ChoreographyDocument, ChoreographyError> {
    let text = std::fs::read_to_string(path).map_err(|source| ChoreographyError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let ext = path.extension().and_then(|e| e.to_str());
    let doc = parse_choreography_str(&text, ext)?;
    validate_choreography(&doc, manifest)?;
    Ok(doc)
}

/// Validate a parsed [`ChoreographyDocument`] and optionally cross-check it
/// against a [`ReplayManifest`].
pub fn validate_choreography(
    doc: &ChoreographyDocument,
    manifest: Option<&ReplayManifest>,
) -> Result<(), ChoreographyError> {
    let mut diags = Vec::new();

    if doc.schema_version != CHOREOGRAPHY_SCHEMA_VERSION {
        diags.push(ChoreographyDiagnostic {
            path: "$.schema_version".to_owned(),
            message: format!(
                "unsupported schema_version {}; expected {CHOREOGRAPHY_SCHEMA_VERSION}",
                doc.schema_version
            ),
        });
    }

    if !doc.duration_s.is_finite() || doc.duration_s <= 0.0 {
        diags.push(ChoreographyDiagnostic {
            path: "$.duration_s".to_owned(),
            message: "must be finite and > 0".to_owned(),
        });
    }

    if doc.fps == 0 || doc.fps > 240 {
        diags.push(ChoreographyDiagnostic {
            path: "$.fps".to_owned(),
            message: format!("must be within 1..=240 (got {})", doc.fps),
        });
    }

    if let Some(layout) = &doc.initial_layout {
        if !VALID_LAYOUT_MODES.contains(&layout.as_str()) {
            diags.push(ChoreographyDiagnostic {
                path: "$.initial_layout".to_owned(),
                message: format!(
                    "invalid layout '{layout}'; expected one of {}",
                    VALID_LAYOUT_MODES.join(", ")
                ),
            });
        }
    }

    if let Some(ended) = &doc.ended_mode {
        if !VALID_ENDED_MODES.contains(&ended.as_str()) {
            diags.push(ChoreographyDiagnostic {
                path: "$.ended_mode".to_owned(),
                message: format!(
                    "invalid ended_mode '{ended}'; expected one of {}",
                    VALID_ENDED_MODES.join(", ")
                ),
            });
        }
    }

    if let Some(linger) = doc.linger_presentation_s {
        if !linger.is_finite() || linger < 0.0 {
            diags.push(ChoreographyDiagnostic {
                path: "$.linger_presentation_s".to_owned(),
                message: "must be finite and >= 0".to_owned(),
            });
        }
    }

    if let Some(start_ms) = doc.start_replay_ms {
        if !start_ms.is_finite() {
            diags.push(ChoreographyDiagnostic {
                path: "$.start_replay_ms".to_owned(),
                message: "must be finite".to_owned(),
            });
        }
    }

    // Validate time_warp[]
    if doc.time_warp.is_empty() {
        diags.push(ChoreographyDiagnostic {
            path: "$.time_warp".to_owned(),
            message: "expected non-empty array of speed keyframes".to_owned(),
        });
    } else {
        let mut prev_at_s = f64::NEG_INFINITY;
        for (i, kf) in doc.time_warp.iter().enumerate() {
            let p = format!("$.time_warp[{i}]");
            if !kf.at_s.is_finite() || kf.at_s < 0.0 {
                diags.push(ChoreographyDiagnostic {
                    path: format!("{p}.at_s"),
                    message: "must be finite and >= 0".to_owned(),
                });
            } else {
                if doc.duration_s.is_finite() && kf.at_s > doc.duration_s + 1e-9 {
                    diags.push(ChoreographyDiagnostic {
                        path: format!("{p}.at_s"),
                        message: format!(
                            "at_s ({}) exceeds duration_s ({})",
                            kf.at_s, doc.duration_s
                        ),
                    });
                }
                if kf.at_s <= prev_at_s {
                    diags.push(ChoreographyDiagnostic {
                        path: format!("{p}.at_s"),
                        message: format!(
                            "must be strictly increasing (got {} <= {prev_at_s})",
                            kf.at_s
                        ),
                    });
                }
                prev_at_s = kf.at_s;
            }
            if !kf.speed.is_finite() || kf.speed <= 0.0 {
                diags.push(ChoreographyDiagnostic {
                    path: format!("{p}.speed"),
                    message: "must be finite and strictly > 0".to_owned(),
                });
            }
        }
    }

    // Validate time_anchors[]
    let default_start_ms =
        doc.start_replay_ms.or_else(|| manifest.map(|m| m.time_range.start_ms as f64));
    let mut prev_anchor_s = f64::NEG_INFINITY;
    let mut prev_anchor_replay_ms = default_start_ms.unwrap_or(f64::NEG_INFINITY);
    for (i, anchor) in doc.time_anchors.iter().enumerate() {
        let p = format!("$.time_anchors[{i}]");
        if !anchor.at_s.is_finite() || anchor.at_s < 0.0 {
            diags.push(ChoreographyDiagnostic {
                path: format!("{p}.at_s"),
                message: "must be finite and >= 0".to_owned(),
            });
        } else {
            if doc.duration_s.is_finite() && anchor.at_s > doc.duration_s + 1e-9 {
                diags.push(ChoreographyDiagnostic {
                    path: format!("{p}.at_s"),
                    message: format!(
                        "at_s ({}) exceeds duration_s ({})",
                        anchor.at_s, doc.duration_s
                    ),
                });
            }
            if anchor.at_s <= prev_anchor_s {
                diags.push(ChoreographyDiagnostic {
                    path: format!("{p}.at_s"),
                    message: format!(
                        "time_anchors at_s must be strictly increasing (got {} <= {prev_anchor_s})",
                        anchor.at_s
                    ),
                });
            }
            prev_anchor_s = anchor.at_s;
        }

        if !anchor.replay_ms.is_finite() {
            diags.push(ChoreographyDiagnostic {
                path: format!("{p}.replay_ms"),
                message: "must be finite".to_owned(),
            });
        } else if anchor.at_s == 0.0 {
            if let Some(start_ms) = doc.start_replay_ms {
                if (anchor.replay_ms - start_ms).abs() > 1e-6 {
                    diags.push(ChoreographyDiagnostic {
                        path: format!("{p}.replay_ms"),
                        message: format!(
                            "anchor at at_s=0 ({}) conflicts with start_replay_ms ({start_ms})",
                            anchor.replay_ms
                        ),
                    });
                }
            }
            prev_anchor_replay_ms = anchor.replay_ms;
        } else {
            if anchor.replay_ms <= prev_anchor_replay_ms {
                diags.push(ChoreographyDiagnostic {
                    path: format!("{p}.replay_ms"),
                    message: format!(
                        "time_anchors replay_ms must be strictly increasing (got {} <= {prev_anchor_replay_ms})",
                        anchor.replay_ms
                    ),
                });
            }
            prev_anchor_replay_ms = anchor.replay_ms;
        }
    }

    // Validate camera[]
    let mut prev_cam_s = f64::NEG_INFINITY;
    for (i, kf) in doc.camera.iter().enumerate() {
        let p = format!("$.camera[{i}]");
        if !kf.at_s.is_finite() || kf.at_s < 0.0 {
            diags.push(ChoreographyDiagnostic {
                path: format!("{p}.at_s"),
                message: "must be finite and >= 0".to_owned(),
            });
        } else {
            if doc.duration_s.is_finite() && kf.at_s > doc.duration_s + 1e-9 {
                diags.push(ChoreographyDiagnostic {
                    path: format!("{p}.at_s"),
                    message: format!("at_s ({}) exceeds duration_s ({})", kf.at_s, doc.duration_s),
                });
            }
            if kf.at_s <= prev_cam_s {
                diags.push(ChoreographyDiagnostic {
                    path: format!("{p}.at_s"),
                    message: format!(
                        "camera keyframes at_s must be strictly increasing (got {} <= {prev_cam_s})",
                        kf.at_s
                    ),
                });
            }
            prev_cam_s = kf.at_s;
        }

        if !kf.spotlight_dim.is_finite() || !(0.0..=1.0).contains(&kf.spotlight_dim) {
            diags.push(ChoreographyDiagnostic {
                path: format!("{p}.spotlight_dim"),
                message: "must be within [0, 1]".to_owned(),
            });
        }

        if let Some(rho) = kf.rho {
            if !rho.is_finite() || rho <= 0.0 {
                diags.push(ChoreographyDiagnostic {
                    path: format!("{p}.rho"),
                    message: "must be finite and > 0".to_owned(),
                });
            }
        }

        match &kf.target {
            CameraTarget::Pose { x, y, zoom } => {
                if !x.is_finite() || !y.is_finite() || !zoom.is_finite() || *zoom <= 0.0 {
                    diags.push(ChoreographyDiagnostic {
                        path: format!("{p}.target"),
                        message: "pose x, y must be finite and zoom must be > 0".to_owned(),
                    });
                }
            }
            CameraTarget::FocusSession {
                session_id,
                zoom,
                padding,
            } => {
                if session_id.trim().is_empty() {
                    diags.push(ChoreographyDiagnostic {
                        path: format!("{p}.target.session_id"),
                        message: "must be non-empty".to_owned(),
                    });
                }
                if let Some(z) = zoom {
                    if !z.is_finite() || *z <= 0.0 {
                        diags.push(ChoreographyDiagnostic {
                            path: format!("{p}.target.zoom"),
                            message: "must be finite and > 0".to_owned(),
                        });
                    }
                }
                if let Some(pad) = padding {
                    if !pad.is_finite() || *pad < 0.0 {
                        diags.push(ChoreographyDiagnostic {
                            path: format!("{p}.target.padding"),
                            message: "must be finite and >= 0".to_owned(),
                        });
                    }
                }
            }
            CameraTarget::FitMilestone { milestone, padding } => {
                if milestone.trim().is_empty() {
                    diags.push(ChoreographyDiagnostic {
                        path: format!("{p}.target.milestone"),
                        message: "must be non-empty".to_owned(),
                    });
                }
                if let Some(pad) = padding {
                    if !pad.is_finite() || *pad < 0.0 {
                        diags.push(ChoreographyDiagnostic {
                            path: format!("{p}.target.padding"),
                            message: "must be finite and >= 0".to_owned(),
                        });
                    }
                }
            }
            CameraTarget::FocusCluster { cluster, padding } => {
                if cluster.trim().is_empty() {
                    diags.push(ChoreographyDiagnostic {
                        path: format!("{p}.target.cluster"),
                        message: "must be non-empty".to_owned(),
                    });
                }
                if let Some(pad) = padding {
                    if !pad.is_finite() || *pad < 0.0 {
                        diags.push(ChoreographyDiagnostic {
                            path: format!("{p}.target.padding"),
                            message: "must be finite and >= 0".to_owned(),
                        });
                    }
                }
            }
            CameraTarget::FitAll { padding } | CameraTarget::FitActive { padding } => {
                if let Some(pad) = padding {
                    if !pad.is_finite() || *pad < 0.0 {
                        diags.push(ChoreographyDiagnostic {
                            path: format!("{p}.target.padding"),
                            message: "must be finite and >= 0".to_owned(),
                        });
                    }
                }
            }
        }
    }

    // Validate captions[]
    for (i, cap) in doc.captions.iter().enumerate() {
        let p = format!("$.captions[{i}]");
        if !cap.start_s.is_finite() || cap.start_s < 0.0 {
            diags.push(ChoreographyDiagnostic {
                path: format!("{p}.start_s"),
                message: "must be finite and >= 0".to_owned(),
            });
        }
        if !cap.end_s.is_finite() || cap.end_s <= cap.start_s {
            diags.push(ChoreographyDiagnostic {
                path: format!("{p}.end_s"),
                message: "end_s must be finite and > start_s".to_owned(),
            });
        }
        if cap.title.trim().is_empty() {
            diags.push(ChoreographyDiagnostic {
                path: format!("{p}.title"),
                message: "expected non-empty title string".to_owned(),
            });
        }
    }

    // Cross-validate against ReplayManifest when provided
    if let Some(m) = manifest {
        let session_ids: BTreeSet<&str> =
            m.sessions.iter().map(|s| s.session_id.as_str()).collect();
        let mut milestone_ids: BTreeSet<&str> =
            m.milestones.iter().map(|ms| ms.id.as_str()).collect();
        let mut host_ids: BTreeSet<&str> = m.hosts.iter().map(|h| h.id.as_str()).collect();
        for s in &m.sessions {
            milestone_ids.insert(s.milestone.as_str());
            host_ids.insert(s.host.as_str());
        }

        for (i, kf) in doc.camera.iter().enumerate() {
            match &kf.target {
                CameraTarget::FocusSession { session_id, .. } => {
                    if !session_ids.contains(session_id.as_str()) {
                        diags.push(ChoreographyDiagnostic {
                            path: format!("$.camera[{i}].target.session_id"),
                            message: format!(
                                "unknown session_id '{session_id}' not found in manifest"
                            ),
                        });
                    }
                }
                CameraTarget::FitMilestone { milestone, .. } => {
                    if !milestone_ids.contains(milestone.as_str()) {
                        diags.push(ChoreographyDiagnostic {
                            path: format!("$.camera[{i}].target.milestone"),
                            message: format!(
                                "unknown milestone '{milestone}' not found in manifest"
                            ),
                        });
                    }
                }
                CameraTarget::FocusCluster { cluster, .. } => {
                    if !milestone_ids.contains(cluster.as_str())
                        && !host_ids.contains(cluster.as_str())
                    {
                        diags.push(ChoreographyDiagnostic {
                            path: format!("$.camera[{i}].target.cluster"),
                            message: format!(
                                "unknown cluster '{cluster}' (not found in manifest milestones or hosts)"
                            ),
                        });
                    }
                }
                CameraTarget::FitAll { .. }
                | CameraTarget::FitActive { .. }
                | CameraTarget::Pose { .. } => {}
            }
        }
    }

    // Validate anchor scale factors against MAX_ANCHOR_SCALE_FACTOR when time_warp is valid
    if diags.is_empty() && !doc.time_anchors.is_empty() {
        validate_anchor_scaling(doc, manifest, &mut diags);
    }

    if diags.is_empty() {
        Ok(())
    } else {
        Err(ChoreographyError::Validation(diags))
    }
}

fn integrate_easing(ease: TimeWarpEasing, u: f64) -> f64 {
    let c = u.clamp(0.0, 1.0);
    match ease {
        TimeWarpEasing::Linear => 0.5 * c * c,
        TimeWarpEasing::Smoothstep => c * c * c * (1.0 - 0.5 * c),
        TimeWarpEasing::EaseInOutCubic => {
            if c < 0.5 {
                c * c * c * c
            } else {
                let d = 1.0 - c;
                c - 0.5 + d * d * d * d
            }
        }
        TimeWarpEasing::EaseInOutExpo => {
            const POW2_NEG10: f64 = 1.0 / 1024.0;
            const EXPO_NORM: f64 = 1.0 / (1.0 - POW2_NEG10);
            let inv_20_ln2 = 1.0 / (20.0 * std::f64::consts::LN_2);
            let half_int = 0.5 * EXPO_NORM * ((1.0 - POW2_NEG10) * inv_20_ln2 - 0.5 * POW2_NEG10);
            if c <= 0.0 {
                0.0
            } else if c < 0.5 {
                0.5 * EXPO_NORM
                    * ((2.0_f64.powf(20.0 * c - 10.0) - POW2_NEG10) * inv_20_ln2 - c * POW2_NEG10)
            } else if c >= 1.0 {
                0.5
            } else {
                let term =
                    (1.0 - 2.0_f64.powf(10.0 - 20.0 * c)) * inv_20_ln2 - (c - 0.5) * POW2_NEG10;
                half_int + (c - 0.5) - 0.5 * EXPO_NORM * term
            }
        }
    }
}

fn integrate_raw_range_ms(doc: &ChoreographyDocument, t_a: f64, t_b: f64) -> f64 {
    if t_b <= t_a {
        return 0.0;
    }
    let kfs = &doc.time_warp;
    if kfs.is_empty() {
        return 0.0;
    }

    // Build piece list covering [0, duration_s] matching TS ChoreographyEngine.
    let mut spans: Vec<(f64, f64, f64, f64, TimeWarpEasing)> = Vec::new();
    if kfs[0].at_s > 0.0 {
        spans.push((
            0.0,
            kfs[0].at_s,
            kfs[0].speed,
            kfs[0].speed,
            TimeWarpEasing::Linear,
        ));
    }
    for w in kfs.windows(2) {
        spans.push((w[0].at_s, w[1].at_s, w[0].speed, w[1].speed, w[1].ease));
    }
    let last = kfs.last().unwrap();
    if last.at_s < doc.duration_s {
        spans.push((
            last.at_s,
            doc.duration_s,
            last.speed,
            last.speed,
            TimeWarpEasing::Linear,
        ));
    }

    let mut total_s = 0.0;
    for (s_start, s_end, s0, s1, ease) in spans {
        let lo = t_a.max(s_start);
        let hi = t_b.min(s_end);
        if hi <= lo {
            continue;
        }
        let dur = s_end - s_start;
        if dur <= 0.0 {
            continue;
        }
        let u_a = ((lo - s_start) / dur).clamp(0.0, 1.0);
        let u_b = ((hi - s_start) / dur).clamp(0.0, 1.0);
        let f_a = integrate_easing(ease, u_a);
        let f_b = integrate_easing(ease, u_b);
        total_s += dur * (s0 * (u_b - u_a) + (s1 - s0) * (f_b - f_a));
    }
    total_s * 1000.0
}

fn validate_anchor_scaling(
    doc: &ChoreographyDocument,
    manifest: Option<&ReplayManifest>,
    diags: &mut Vec<ChoreographyDiagnostic>,
) {
    let mut prev_t = 0.0;
    let mut prev_replay_ms = doc
        .start_replay_ms
        .or_else(|| manifest.map(|m| m.time_range.start_ms as f64))
        .unwrap_or(0.0);

    for (i, anchor) in doc.time_anchors.iter().enumerate() {
        if anchor.at_s <= prev_t {
            prev_t = anchor.at_s;
            prev_replay_ms = anchor.replay_ms;
            continue;
        }
        let raw_ms = integrate_raw_range_ms(doc, prev_t, anchor.at_s);
        let target_ms = anchor.replay_ms - prev_replay_ms;
        if raw_ms <= 0.0 || target_ms <= 0.0 {
            diags.push(ChoreographyDiagnostic {
                path: format!("$.time_anchors[{i}]"),
                message: format!(
                    "anchor span [{prev_t}, {}] requires non-positive replay delta ({target_ms} ms)",
                    anchor.at_s
                ),
            });
        } else {
            let alpha = target_ms / raw_ms;
            if !alpha.is_finite() || alpha <= 0.0 || alpha > MAX_ANCHOR_SCALE_FACTOR {
                diags.push(ChoreographyDiagnostic {
                    path: format!("$.time_anchors[{i}]"),
                    message: format!(
                        "anchor speed scale factor {alpha:.3} exceeds maximum {MAX_ANCHOR_SCALE_FACTOR}"
                    ),
                });
            }
        }
        prev_t = anchor.at_s;
        prev_replay_ms = anchor.replay_ms;
    }
}

/// Serialize a [`ChoreographyDocument`] to canonical pretty JSON.
pub fn serialize_choreography_json(doc: &ChoreographyDocument) -> serde_json::Result<String> {
    serde_json::to_string_pretty(doc)
}
