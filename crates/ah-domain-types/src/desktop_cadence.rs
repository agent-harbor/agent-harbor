// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wire-shaped human-cadence options for the Tier 2 desktop input tools
//! (`desktop_type`, `desktop_click`, `desktop_mouse_move`, `desktop_drag`).
//! See [`crate::desktop_protocol`] for the surrounding request envelope
//! and the Computer-Use spec § Tier 2.5 Human-Cadence Options for the
//! design rationale.
//!
//! ## Wire shape
//!
//! [`TypingCadenceOpts`] and [`MouseMotionOpts`] are flat, serde-friendly
//! mirrors of the strongly-typed `ah_automation_pacing::typing::TypingCadence`
//! and `ah_automation_pacing::mouse::MouseMotion` samplers. Every field is
//! optional so a caller can:
//!
//! - Send an empty object `{}` to pick the default preset; or
//! - Send a single `preset` field to pick a named preset (`thoughtful`,
//!   `quick`, `texting`, `careful` for typing; `default`, `quick`,
//!   `careful` for mouse); or
//! - Send a preset plus per-field overrides; or
//! - Send only the overrides and inherit the default preset.
//!
//! The [`TypingCadenceOpts::resolve`] and [`MouseMotionOpts::resolve`]
//! methods perform that layering and hand back a concrete sampler ready
//! for the desktop runtime — when it lands — to feed straight into
//! `sample_inter_keystroke_ms` / `generate_path`.
//!
//! Why the duplication? The samplers live in `ah-automation-pacing` so
//! the AMPA UI-automation adapter SDK and the browser host (Electron)
//! can consume them without pulling in the rest of the domain types.
//! The wire types live in `ah-domain-types` because the desktop request
//! envelope ([`crate::desktop_requests::DesktopRequest`]) does. The two
//! crates already form a one-way dependency
//! (`ah-domain-types -> ah-automation-pacing`) so the conversion lives
//! here.
//!
//! ## Backend hint
//!
//! [`TypingCadenceOpts::backend`] is a best-effort knob for backends that
//! can't honor fine-grained inter-keystroke timing — most prominently
//! the Linux AT-SPI text-injection fallback path. Setting
//! `backend: "strict"` tells the runtime to reject the call if it can't
//! deliver the requested cadence; `backend: "best_effort"` (the default)
//! lets it fall back to a coarser injection mechanism without
//! surfacing an error.

use ah_automation_pacing::mouse::{
    Curve as PacingCurve, MouseMotion, Preset as MousePresetSampler,
};
use ah_automation_pacing::typing::{Preset as TypingPresetSampler, TypingCadence};
use serde::{Deserialize, Serialize};

/// Wire shape for typing cadence on `desktop_type`.
///
/// Every field is optional; missing fields inherit from
/// `preset.unwrap_or_default()` (which is [`TypingPreset::Thoughtful`]).
/// Use [`TypingCadenceOpts::resolve`] to obtain the layered
/// [`TypingCadence`] the desktop runtime feeds into the sampler.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TypingCadenceOpts {
    /// Named preset; defaults to [`TypingPreset::Thoughtful`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<TypingPreset>,

    /// Override the preset's target words-per-minute.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_wpm: Option<f64>,

    /// Override the preset's jitter (stddev-as-fraction-of-target).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jitter: Option<f64>,

    /// Override the preset's per-keystroke typo probability.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub typo_rate: Option<f64>,

    /// Override the `(min_ms, max_ms)` extra pause after a punctuation
    /// character.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub punctuation_pause_ms: Option<(u32, u32)>,

    /// Override the `(min_ms, max_ms)` extra pause between words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inter_word_pause_ms: Option<(u32, u32)>,

    /// Best-effort opt-out for backends that can't honor fine-grained
    /// timing (notably the Linux AT-SPI text-injection fallback). See
    /// the module docs for the strict-vs-best-effort semantics.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend: Option<TypingBackend>,
}

/// Wire-shape preset selector for [`TypingCadenceOpts`].
///
/// Maps 1:1 to `ah_automation_pacing::typing::Preset`. We re-declare
/// the enum here (rather than re-exporting the sampler's) because the
/// wire-shape derives `Serialize`/`Deserialize` with `serde(rename_all)`
/// and we want to keep the pacing crate Serde-free.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TypingPreset {
    /// Slow, deliberate, mid-typo-rate — drafting a thoughtful reply.
    #[default]
    Thoughtful,
    /// Fast and confident — power-user typing into a search box.
    Quick,
    /// Lower wpm, higher jitter, more punctuation pauses — phone-style.
    Texting,
    /// Slowest, very low jitter and typo rate — copy-editing pass.
    Careful,
}

/// Backend-strictness hint; see [`TypingCadenceOpts::backend`].
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TypingBackend {
    /// Strict timing required; the runtime must reject the call if the
    /// backend can't deliver per-keystroke timing.
    Strict,
    /// Best-effort timing — backend may fall back to a coarser
    /// injection path (e.g., AT-SPI text injection) without surfacing
    /// an error. This is the default.
    #[default]
    BestEffort,
}

impl TypingCadenceOpts {
    /// Resolve to a concrete [`TypingCadence`] by:
    ///
    /// 1. Starting from `preset.unwrap_or_default()`'s constants.
    /// 2. Overriding each field with the corresponding `Some(...)` override.
    ///
    /// The backend hint is consumed elsewhere (the runtime) — it does
    /// not affect the sampler shape itself.
    pub fn resolve(&self) -> TypingCadence {
        let base = TypingCadence::preset(self.preset.unwrap_or_default().into());
        TypingCadence {
            target_wpm: self.target_wpm.unwrap_or(base.target_wpm),
            jitter: self.jitter.unwrap_or(base.jitter),
            typo_rate: self.typo_rate.unwrap_or(base.typo_rate),
            punctuation_pause_ms: self.punctuation_pause_ms.unwrap_or(base.punctuation_pause_ms),
            inter_word_pause_ms: self.inter_word_pause_ms.unwrap_or(base.inter_word_pause_ms),
        }
    }
}

impl From<TypingPreset> for TypingPresetSampler {
    fn from(p: TypingPreset) -> Self {
        match p {
            TypingPreset::Thoughtful => TypingPresetSampler::Thoughtful,
            TypingPreset::Quick => TypingPresetSampler::Quick,
            TypingPreset::Texting => TypingPresetSampler::Texting,
            TypingPreset::Careful => TypingPresetSampler::Careful,
        }
    }
}

impl From<&TypingCadenceOpts> for TypingCadence {
    fn from(opts: &TypingCadenceOpts) -> Self {
        opts.resolve()
    }
}

/// Wire shape for mouse motion on `desktop_click`, `desktop_mouse_move`,
/// and `desktop_drag`.
///
/// Every field is optional; missing fields inherit from
/// `preset.unwrap_or_default()` (which is [`MousePreset::Default`]).
/// Use [`MouseMotionOpts::resolve`] to obtain the layered
/// [`MouseMotion`] the desktop runtime feeds into the sampler.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MouseMotionOpts {
    /// Named preset; defaults to [`MousePreset::Default`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<MousePreset>,

    /// Override the curve shape. Defaults to [`MouseCurve::Bezier`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub curve: Option<MouseCurve>,

    /// Override the `(min_ms, max_ms)` total transit time range.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<(u32, u32)>,

    /// Override the probability of an overshoot-and-correct tail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overshoot_rate: Option<f64>,

    /// Override the maximum overshoot distance past the target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overshoot_max_px: Option<u32>,

    /// Override the Gaussian sigma for endpoint jitter, in pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint_jitter_px: Option<u32>,
}

/// Wire-shape preset selector for [`MouseMotionOpts`].
///
/// Maps 1:1 to `ah_automation_pacing::mouse::Preset`.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MousePreset {
    /// Balanced cadence — the default for `ah.click` / `ah.hover`.
    #[default]
    Default,
    /// Snappier transits — power-user with mouse acceleration on.
    Quick,
    /// Slower, more deliberate — visible-recording mode.
    Careful,
}

/// Wire-shape selector for the path curve.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MouseCurve {
    /// Cubic-bezier with control-point jitter — the default and the
    /// only shape currently exercised by the browser host.
    #[default]
    Bezier,
    /// Straight-line interpolation. Useful for deterministic tests and
    /// for environments where the extra dispatch traffic isn't
    /// acceptable.
    Linear,
}

impl MouseMotionOpts {
    /// Resolve to a concrete [`MouseMotion`] by:
    ///
    /// 1. Starting from `preset.unwrap_or_default()`'s constants.
    /// 2. Overriding each field with the corresponding `Some(...)` override.
    pub fn resolve(&self) -> MouseMotion {
        let base = MouseMotion::preset(self.preset.unwrap_or_default().into());
        MouseMotion {
            curve: self.curve.map(Into::into).unwrap_or(base.curve),
            duration_ms: self.duration_ms.unwrap_or(base.duration_ms),
            overshoot_rate: self.overshoot_rate.unwrap_or(base.overshoot_rate),
            overshoot_max_px: self.overshoot_max_px.unwrap_or(base.overshoot_max_px),
            endpoint_jitter_px: self.endpoint_jitter_px.unwrap_or(base.endpoint_jitter_px),
        }
    }
}

impl From<MousePreset> for MousePresetSampler {
    fn from(p: MousePreset) -> Self {
        match p {
            MousePreset::Default => MousePresetSampler::Default,
            MousePreset::Quick => MousePresetSampler::Quick,
            MousePreset::Careful => MousePresetSampler::Careful,
        }
    }
}

impl From<MouseCurve> for PacingCurve {
    fn from(c: MouseCurve) -> Self {
        match c {
            MouseCurve::Bezier => PacingCurve::Bezier,
            MouseCurve::Linear => PacingCurve::Linear,
        }
    }
}

impl From<&MouseMotionOpts> for MouseMotion {
    fn from(opts: &MouseMotionOpts) -> Self {
        opts.resolve()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_cadence_opts_resolve_uses_preset_when_empty() {
        // An empty `TypingCadenceOpts` must resolve to the Thoughtful
        // preset — that's the default [`TypingPreset`] variant and the
        // documented behaviour in the module docs.
        let opts = TypingCadenceOpts::default();
        let resolved = opts.resolve();
        let expected = TypingCadence::preset(TypingPresetSampler::Thoughtful);
        assert_eq!(resolved, expected);
    }

    #[test]
    fn typing_cadence_opts_resolve_applies_overrides() {
        // Layer `target_wpm = 100.0` over the Texting preset; the
        // wpm must change to 100.0 but every other Texting field must
        // be preserved exactly.
        let opts = TypingCadenceOpts {
            preset: Some(TypingPreset::Texting),
            target_wpm: Some(100.0),
            ..Default::default()
        };
        let resolved = opts.resolve();
        let texting = TypingCadence::preset(TypingPresetSampler::Texting);
        assert!((resolved.target_wpm - 100.0).abs() < f64::EPSILON);
        assert!((resolved.jitter - texting.jitter).abs() < f64::EPSILON);
        assert!((resolved.typo_rate - texting.typo_rate).abs() < f64::EPSILON);
        assert_eq!(resolved.punctuation_pause_ms, texting.punctuation_pause_ms);
        assert_eq!(resolved.inter_word_pause_ms, texting.inter_word_pause_ms);
    }

    #[test]
    fn typing_cadence_opts_resolve_all_overrides() {
        // Every override field must beat the preset's value.
        let opts = TypingCadenceOpts {
            preset: Some(TypingPreset::Quick),
            target_wpm: Some(60.0),
            jitter: Some(0.25),
            typo_rate: Some(0.04),
            punctuation_pause_ms: Some((10, 20)),
            inter_word_pause_ms: Some((30, 40)),
            backend: Some(TypingBackend::Strict),
        };
        let resolved = opts.resolve();
        assert!((resolved.target_wpm - 60.0).abs() < f64::EPSILON);
        assert!((resolved.jitter - 0.25).abs() < f64::EPSILON);
        assert!((resolved.typo_rate - 0.04).abs() < f64::EPSILON);
        assert_eq!(resolved.punctuation_pause_ms, (10, 20));
        assert_eq!(resolved.inter_word_pause_ms, (30, 40));
    }

    #[test]
    fn typing_cadence_opts_serde_round_trip() {
        // JSON round-trip must preserve every field including the
        // backend hint. We test a fully-populated value to catch any
        // accidental skip-serializing-if drift.
        let opts = TypingCadenceOpts {
            preset: Some(TypingPreset::Careful),
            target_wpm: Some(45.0),
            jitter: Some(0.18),
            typo_rate: Some(0.002),
            punctuation_pause_ms: Some((200, 500)),
            inter_word_pause_ms: Some((150, 350)),
            backend: Some(TypingBackend::BestEffort),
        };
        let json = serde_json::to_string(&opts).unwrap();
        let parsed: TypingCadenceOpts = serde_json::from_str(&json).unwrap();
        assert_eq!(opts, parsed);
    }

    #[test]
    fn typing_cadence_opts_empty_serializes_to_empty_object() {
        // The default `TypingCadenceOpts` must serialize to `{}` — all
        // fields are skip-serializing-if and the caller can send a bare
        // empty object to mean "pick the default preset".
        let opts = TypingCadenceOpts::default();
        let json = serde_json::to_string(&opts).unwrap();
        assert_eq!(json, "{}");
    }

    #[test]
    fn typing_preset_snake_case_in_json() {
        // The `serde(rename_all = "snake_case")` on `TypingPreset` must
        // emit `"thoughtful"` etc., matching the spec's documented
        // preset names. A regression here would break every consumer.
        let opts = TypingCadenceOpts {
            preset: Some(TypingPreset::Thoughtful),
            ..Default::default()
        };
        let json = serde_json::to_string(&opts).unwrap();
        assert!(json.contains("\"thoughtful\""), "json: {}", json);
    }

    #[test]
    fn typing_cadence_opts_from_impl_matches_resolve() {
        // `From<&TypingCadenceOpts> for TypingCadence` must agree with
        // the explicit `resolve()` call; the trait impl is the
        // ergonomic form for `Into::into` at call sites.
        let opts = TypingCadenceOpts {
            preset: Some(TypingPreset::Quick),
            jitter: Some(0.5),
            ..Default::default()
        };
        let via_resolve = opts.resolve();
        let via_into: TypingCadence = (&opts).into();
        assert_eq!(via_resolve, via_into);
    }

    #[test]
    fn mouse_motion_opts_resolve_uses_preset_when_empty() {
        let opts = MouseMotionOpts::default();
        let resolved = opts.resolve();
        let expected = MouseMotion::preset(MousePresetSampler::Default);
        assert_eq!(resolved, expected);
    }

    #[test]
    fn mouse_motion_opts_resolve_applies_overrides() {
        // Layer `duration_ms = (50, 80)` over the Careful preset; the
        // duration must change but every other Careful field must be
        // preserved exactly.
        let opts = MouseMotionOpts {
            preset: Some(MousePreset::Careful),
            duration_ms: Some((50, 80)),
            ..Default::default()
        };
        let resolved = opts.resolve();
        let careful = MouseMotion::preset(MousePresetSampler::Careful);
        assert_eq!(resolved.duration_ms, (50, 80));
        assert_eq!(resolved.curve, careful.curve);
        assert!((resolved.overshoot_rate - careful.overshoot_rate).abs() < f64::EPSILON);
        assert_eq!(resolved.overshoot_max_px, careful.overshoot_max_px);
        assert_eq!(resolved.endpoint_jitter_px, careful.endpoint_jitter_px);
    }

    #[test]
    fn mouse_motion_opts_resolve_all_overrides() {
        // Every override field must beat the preset's value.
        let opts = MouseMotionOpts {
            preset: Some(MousePreset::Quick),
            curve: Some(MouseCurve::Linear),
            duration_ms: Some((100, 200)),
            overshoot_rate: Some(0.5),
            overshoot_max_px: Some(25),
            endpoint_jitter_px: Some(4),
        };
        let resolved = opts.resolve();
        assert_eq!(resolved.curve, PacingCurve::Linear);
        assert_eq!(resolved.duration_ms, (100, 200));
        assert!((resolved.overshoot_rate - 0.5).abs() < f64::EPSILON);
        assert_eq!(resolved.overshoot_max_px, 25);
        assert_eq!(resolved.endpoint_jitter_px, 4);
    }

    #[test]
    fn mouse_motion_opts_serde_round_trip() {
        let opts = MouseMotionOpts {
            preset: Some(MousePreset::Quick),
            curve: Some(MouseCurve::Bezier),
            duration_ms: Some((150, 350)),
            overshoot_rate: Some(0.02),
            overshoot_max_px: Some(10),
            endpoint_jitter_px: Some(1),
        };
        let json = serde_json::to_string(&opts).unwrap();
        let parsed: MouseMotionOpts = serde_json::from_str(&json).unwrap();
        assert_eq!(opts, parsed);
    }

    #[test]
    fn mouse_motion_opts_empty_serializes_to_empty_object() {
        let opts = MouseMotionOpts::default();
        let json = serde_json::to_string(&opts).unwrap();
        assert_eq!(json, "{}");
    }

    #[test]
    fn mouse_preset_snake_case_in_json() {
        let opts = MouseMotionOpts {
            preset: Some(MousePreset::Default),
            curve: Some(MouseCurve::Bezier),
            ..Default::default()
        };
        let json = serde_json::to_string(&opts).unwrap();
        assert!(json.contains("\"default\""), "json: {}", json);
        assert!(json.contains("\"bezier\""), "json: {}", json);
    }

    #[test]
    fn mouse_motion_opts_from_impl_matches_resolve() {
        let opts = MouseMotionOpts {
            preset: Some(MousePreset::Careful),
            overshoot_rate: Some(0.15),
            ..Default::default()
        };
        let via_resolve = opts.resolve();
        let via_into: MouseMotion = (&opts).into();
        assert_eq!(via_resolve, via_into);
    }

    #[test]
    fn typing_backend_default_is_best_effort() {
        // The Linux AT-SPI text-injection fallback is the load-bearing
        // motivator for the backend hint; `best_effort` is the safe
        // default because it lets the runtime accept the call even
        // when the strict-timing path is unavailable.
        let backend = TypingBackend::default();
        assert_eq!(backend, TypingBackend::BestEffort);
    }

    #[test]
    fn typing_backend_serde_snake_case() {
        let json = serde_json::to_string(&TypingBackend::Strict).unwrap();
        assert_eq!(json, "\"strict\"");
        let json = serde_json::to_string(&TypingBackend::BestEffort).unwrap();
        assert_eq!(json, "\"best_effort\"");
    }

    #[test]
    fn typing_cadence_opts_overrides_without_preset_use_default_preset() {
        // The spec lets callers omit `preset` entirely and just send
        // overrides; the resolver must fall back to the default preset
        // (Thoughtful) and layer the overrides on top.
        let opts = TypingCadenceOpts {
            target_wpm: Some(70.0),
            ..Default::default()
        };
        let resolved = opts.resolve();
        let thoughtful = TypingCadence::preset(TypingPresetSampler::Thoughtful);
        assert!((resolved.target_wpm - 70.0).abs() < f64::EPSILON);
        assert!((resolved.jitter - thoughtful.jitter).abs() < f64::EPSILON);
    }

    #[test]
    fn mouse_motion_opts_overrides_without_preset_use_default_preset() {
        let opts = MouseMotionOpts {
            overshoot_rate: Some(0.5),
            ..Default::default()
        };
        let resolved = opts.resolve();
        let default = MouseMotion::preset(MousePresetSampler::Default);
        assert!((resolved.overshoot_rate - 0.5).abs() < f64::EPSILON);
        assert_eq!(resolved.duration_ms, default.duration_ms);
    }
}
