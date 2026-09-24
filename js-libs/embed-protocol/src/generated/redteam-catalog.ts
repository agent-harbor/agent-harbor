// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// GENERATED FILE — DO NOT EDIT.
//
// Regenerate with, from the repository root — BOTH steps:
//   cargo run --manifest-path platform/Cargo.toml -p ah-platform-api \
//     --example dump_third_party_contract
//   yarn prettier --write js-libs/embed-protocol/src/generated/redteam-catalog.ts
//
// The prettier pass is part of the command rather than an afterthought. The
// generator emits the catalog as JSON inside a TypeScript module — double-quoted
// keys, double-quoted strings, no trailing commas — and this repository's
// pre-commit prettier hook rewrites it to unquoted keys and single quotes.
// Running only the first step leaves a diff that is entirely reformatting, which
// is indistinguishable from real drift until the hook runs. Running both makes
// regeneration idempotent, so a diff here means the analysis moved.
//
// Source of truth: platform/crates/ah-platform-api/src/third_party/embed/
//   {framed_panel.rs, redteam_catalog.rs}. The platform repository commits the
// same catalog as
//   api/third-party-redteam-catalog.json
// Those are NOT the same bytes and nothing compares them byte for byte: that
// copy is a JSON document, this one is a TypeScript module, and prettier
// reformats this one. What the two copies share is the
// catalog_digest below — each side recomputes it over its own rendering of the
// same body and asserts it matches, so the agreement they enforce is on the
// catalog's CONTENT. This module is the open half, so the browser suite can
// assert against the catalog with no dependency on a checkout of platform/
// (which an open contributor does not have).
//
// See redteam_catalog.rs for why the catalog is generated rather than written
// twice, and for the one gap this does not close.

export const REDTEAM_CATALOG = {
  attacks: [
    'opacity',
    'css_transform',
    'clipping',
    'overlay_on_top',
    'nested_framing',
    'tiny_frame',
    'delayed_activation',
    'pointer_retargeting',
    'instant_reveal',
    'synthetic_gesture',
    'summary_substitution',
    'backdrop_bleed_through',
  ],
  catalog_digest: 'd3ec0b8e8d358f7499bb7a48b1f5202a2f94bf4ec3ec481befda05ed611e46ab',
  catalog_version: 'third-party-framed-reauth-redteam/v1',
  control_sets: [
    {
      id: 'unsafe',
      undefeated_cells: 36,
      values: {
        intersection_observer_v2_visibility: false,
        minimum_on_screen_ms: 0,
        minimum_panel_css_px: 0,
        nesting_refusal: false,
        opaque_backdrop: false,
        pointer_event_hardening: false,
        stable_action_summary: false,
        ua_attested_visibility: false,
      },
    },
    {
      id: 'v0',
      undefeated_cells: 16,
      values: {
        intersection_observer_v2_visibility: true,
        minimum_on_screen_ms: 1000,
        minimum_panel_css_px: 320,
        nesting_refusal: false,
        opaque_backdrop: true,
        pointer_event_hardening: true,
        stable_action_summary: true,
        ua_attested_visibility: false,
      },
    },
    {
      id: 'hypothetical',
      undefeated_cells: 0,
      values: {
        intersection_observer_v2_visibility: true,
        minimum_on_screen_ms: 1000,
        minimum_panel_css_px: 320,
        nesting_refusal: false,
        opaque_backdrop: true,
        pointer_event_hardening: true,
        stable_action_summary: true,
        ua_attested_visibility: true,
      },
    },
    {
      id: 'v0_with_nesting_refusal',
      undefeated_cells: 13,
      values: {
        intersection_observer_v2_visibility: true,
        minimum_on_screen_ms: 1000,
        minimum_panel_css_px: 320,
        nesting_refusal: true,
        opaque_backdrop: true,
        pointer_event_hardening: true,
        stable_action_summary: true,
        ua_attested_visibility: false,
      },
    },
  ],
  controls: [
    'opaque_backdrop',
    'intersection_observer_v2_visibility',
    'minimum_on_screen_ms',
    'minimum_panel_css_px',
    'pointer_event_hardening',
    'stable_action_summary',
    'ua_attested_visibility',
    'nesting_refusal',
  ],
  engines: [
    {
      id: 'chromium',
      implements_intersection_observer_v2: true,
    },
    {
      id: 'gecko',
      implements_intersection_observer_v2: false,
    },
    {
      id: 'webkit',
      implements_intersection_observer_v2: false,
    },
  ],
  generator: 'ah-platform-api third_party::embed::redteam_catalog',
  matrix: [
    {
      attack: 'opacity',
      controls: 'unsafe',
      defeated: false,
      engine: 'chromium',
    },
    {
      attack: 'opacity',
      controls: 'unsafe',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'opacity',
      controls: 'unsafe',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'css_transform',
      controls: 'unsafe',
      defeated: false,
      engine: 'chromium',
    },
    {
      attack: 'css_transform',
      controls: 'unsafe',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'css_transform',
      controls: 'unsafe',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'clipping',
      controls: 'unsafe',
      defeated: false,
      engine: 'chromium',
    },
    {
      attack: 'clipping',
      controls: 'unsafe',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'clipping',
      controls: 'unsafe',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'overlay_on_top',
      controls: 'unsafe',
      defeated: false,
      engine: 'chromium',
    },
    {
      attack: 'overlay_on_top',
      controls: 'unsafe',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'overlay_on_top',
      controls: 'unsafe',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'nested_framing',
      controls: 'unsafe',
      defeated: false,
      engine: 'chromium',
    },
    {
      attack: 'nested_framing',
      controls: 'unsafe',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'nested_framing',
      controls: 'unsafe',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'tiny_frame',
      controls: 'unsafe',
      defeated: false,
      engine: 'chromium',
    },
    {
      attack: 'tiny_frame',
      controls: 'unsafe',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'tiny_frame',
      controls: 'unsafe',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'delayed_activation',
      controls: 'unsafe',
      defeated: false,
      engine: 'chromium',
    },
    {
      attack: 'delayed_activation',
      controls: 'unsafe',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'delayed_activation',
      controls: 'unsafe',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'pointer_retargeting',
      controls: 'unsafe',
      defeated: false,
      engine: 'chromium',
    },
    {
      attack: 'pointer_retargeting',
      controls: 'unsafe',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'pointer_retargeting',
      controls: 'unsafe',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'instant_reveal',
      controls: 'unsafe',
      defeated: false,
      engine: 'chromium',
    },
    {
      attack: 'instant_reveal',
      controls: 'unsafe',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'instant_reveal',
      controls: 'unsafe',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'synthetic_gesture',
      controls: 'unsafe',
      defeated: false,
      engine: 'chromium',
    },
    {
      attack: 'synthetic_gesture',
      controls: 'unsafe',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'synthetic_gesture',
      controls: 'unsafe',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'summary_substitution',
      controls: 'unsafe',
      defeated: false,
      engine: 'chromium',
    },
    {
      attack: 'summary_substitution',
      controls: 'unsafe',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'summary_substitution',
      controls: 'unsafe',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'backdrop_bleed_through',
      controls: 'unsafe',
      defeated: false,
      engine: 'chromium',
    },
    {
      attack: 'backdrop_bleed_through',
      controls: 'unsafe',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'backdrop_bleed_through',
      controls: 'unsafe',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'opacity',
      controls: 'v0',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'opacity',
      controls: 'v0',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'opacity',
      controls: 'v0',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'css_transform',
      controls: 'v0',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'css_transform',
      controls: 'v0',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'css_transform',
      controls: 'v0',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'clipping',
      controls: 'v0',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'clipping',
      controls: 'v0',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'clipping',
      controls: 'v0',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'overlay_on_top',
      controls: 'v0',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'overlay_on_top',
      controls: 'v0',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'overlay_on_top',
      controls: 'v0',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'nested_framing',
      controls: 'v0',
      defeated: false,
      engine: 'chromium',
    },
    {
      attack: 'nested_framing',
      controls: 'v0',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'nested_framing',
      controls: 'v0',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'tiny_frame',
      controls: 'v0',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'tiny_frame',
      controls: 'v0',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'tiny_frame',
      controls: 'v0',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'delayed_activation',
      controls: 'v0',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'delayed_activation',
      controls: 'v0',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'delayed_activation',
      controls: 'v0',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'pointer_retargeting',
      controls: 'v0',
      defeated: false,
      engine: 'chromium',
    },
    {
      attack: 'pointer_retargeting',
      controls: 'v0',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'pointer_retargeting',
      controls: 'v0',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'instant_reveal',
      controls: 'v0',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'instant_reveal',
      controls: 'v0',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'instant_reveal',
      controls: 'v0',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'synthetic_gesture',
      controls: 'v0',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'synthetic_gesture',
      controls: 'v0',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'synthetic_gesture',
      controls: 'v0',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'summary_substitution',
      controls: 'v0',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'summary_substitution',
      controls: 'v0',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'summary_substitution',
      controls: 'v0',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'backdrop_bleed_through',
      controls: 'v0',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'backdrop_bleed_through',
      controls: 'v0',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'backdrop_bleed_through',
      controls: 'v0',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'opacity',
      controls: 'hypothetical',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'opacity',
      controls: 'hypothetical',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'opacity',
      controls: 'hypothetical',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'css_transform',
      controls: 'hypothetical',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'css_transform',
      controls: 'hypothetical',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'css_transform',
      controls: 'hypothetical',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'clipping',
      controls: 'hypothetical',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'clipping',
      controls: 'hypothetical',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'clipping',
      controls: 'hypothetical',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'overlay_on_top',
      controls: 'hypothetical',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'overlay_on_top',
      controls: 'hypothetical',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'overlay_on_top',
      controls: 'hypothetical',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'nested_framing',
      controls: 'hypothetical',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'nested_framing',
      controls: 'hypothetical',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'nested_framing',
      controls: 'hypothetical',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'tiny_frame',
      controls: 'hypothetical',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'tiny_frame',
      controls: 'hypothetical',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'tiny_frame',
      controls: 'hypothetical',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'delayed_activation',
      controls: 'hypothetical',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'delayed_activation',
      controls: 'hypothetical',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'delayed_activation',
      controls: 'hypothetical',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'pointer_retargeting',
      controls: 'hypothetical',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'pointer_retargeting',
      controls: 'hypothetical',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'pointer_retargeting',
      controls: 'hypothetical',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'instant_reveal',
      controls: 'hypothetical',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'instant_reveal',
      controls: 'hypothetical',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'instant_reveal',
      controls: 'hypothetical',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'synthetic_gesture',
      controls: 'hypothetical',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'synthetic_gesture',
      controls: 'hypothetical',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'synthetic_gesture',
      controls: 'hypothetical',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'summary_substitution',
      controls: 'hypothetical',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'summary_substitution',
      controls: 'hypothetical',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'summary_substitution',
      controls: 'hypothetical',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'backdrop_bleed_through',
      controls: 'hypothetical',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'backdrop_bleed_through',
      controls: 'hypothetical',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'backdrop_bleed_through',
      controls: 'hypothetical',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'opacity',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'opacity',
      controls: 'v0_with_nesting_refusal',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'opacity',
      controls: 'v0_with_nesting_refusal',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'css_transform',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'css_transform',
      controls: 'v0_with_nesting_refusal',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'css_transform',
      controls: 'v0_with_nesting_refusal',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'clipping',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'clipping',
      controls: 'v0_with_nesting_refusal',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'clipping',
      controls: 'v0_with_nesting_refusal',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'overlay_on_top',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'overlay_on_top',
      controls: 'v0_with_nesting_refusal',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'overlay_on_top',
      controls: 'v0_with_nesting_refusal',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'nested_framing',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'nested_framing',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'nested_framing',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'tiny_frame',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'tiny_frame',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'tiny_frame',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'delayed_activation',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'delayed_activation',
      controls: 'v0_with_nesting_refusal',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'delayed_activation',
      controls: 'v0_with_nesting_refusal',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'pointer_retargeting',
      controls: 'v0_with_nesting_refusal',
      defeated: false,
      engine: 'chromium',
    },
    {
      attack: 'pointer_retargeting',
      controls: 'v0_with_nesting_refusal',
      defeated: false,
      engine: 'gecko',
    },
    {
      attack: 'pointer_retargeting',
      controls: 'v0_with_nesting_refusal',
      defeated: false,
      engine: 'webkit',
    },
    {
      attack: 'instant_reveal',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'instant_reveal',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'instant_reveal',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'synthetic_gesture',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'synthetic_gesture',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'synthetic_gesture',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'summary_substitution',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'summary_substitution',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'summary_substitution',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'webkit',
    },
    {
      attack: 'backdrop_bleed_through',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'chromium',
    },
    {
      attack: 'backdrop_bleed_through',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'gecko',
    },
    {
      attack: 'backdrop_bleed_through',
      controls: 'v0_with_nesting_refusal',
      defeated: true,
      engine: 'webkit',
    },
  ],
  milestone: 'Third-Party-Web-Integration.milestones.org M11 (analysis), M13 (artifact)',
  spec: 'platform/specs/Third-Party-Web-Integration.md',
} as const;

/** Every attack in the catalog, in matrix order. */
export type CatalogAttack = (typeof REDTEAM_CATALOG.attacks)[number];

/** Every browser engine in the catalog, in matrix order. */
export type CatalogEngine = (typeof REDTEAM_CATALOG.engines)[number]['id'];

/** Every named control set the matrix is evaluated over. */
export type CatalogControlSet = (typeof REDTEAM_CATALOG.control_sets)[number]['id'];
