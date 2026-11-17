/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Badge settings documents in the exact wire shape the server serves from
 * `GET`/`PUT /api/v1/user/telemetry-badge-config`
 * (`crates/ah-rest-api-contract/src/telemetry_badge.rs`,
 * `TelemetryBadgeConfigResponse`). Shared by the view-model unit tests and the
 * WebUI panel test so both read the same contract.
 */

import type { TelemetryBadgeConfigResponse } from '../../services/telemetry-badge-client.js';

/** The answer for a user who never saved: everything off, no handle. */
export function neverSavedBadgeFixture(): TelemetryBadgeConfigResponse {
  return {
    enabled: false,
    handle: null,
    default_window: '7d',
    default_theme: 'dark',
    require_forge_verified_commits: false,
    visibility: {
      expose_project_and_repo_counts: false,
      expose_token_counts: false,
      expose_token_breakdown: false,
      expose_agent_families: false,
      expose_autonomous_sessions: false,
      expose_prevented_halts: false,
      expose_deep_research: false,
      expose_git_throughput: false,
      expose_codebase_totals: false,
    },
    hidden_org_ids: [],
    revision: 0,
    organizations: [],
    public_origin: null,
  };
}

/**
 * An enabled badge saved three times, showing tokens and git throughput, with
 * three organizations: one included, one the user hid and one that opted out.
 */
export function enabledBadgeFixture(): TelemetryBadgeConfigResponse {
  return {
    enabled: true,
    handle: 'zah',
    default_window: '30d',
    default_theme: 'light',
    require_forge_verified_commits: true,
    visibility: {
      expose_project_and_repo_counts: false,
      expose_token_counts: true,
      expose_token_breakdown: false,
      expose_agent_families: false,
      expose_autonomous_sessions: false,
      expose_prevented_halts: false,
      expose_deep_research: false,
      expose_git_throughput: true,
      expose_codebase_totals: false,
    },
    hidden_org_ids: ['org-hidden'],
    revision: 3,
    organizations: [
      { org_id: 'org-hidden', included: false, hidden: true, opted_out: false },
      { org_id: 'org-included', included: true, hidden: false, opted_out: false },
      { org_id: 'org-opted-out', included: false, hidden: false, opted_out: true },
    ],
    public_origin: 'https://harbor.example.com',
  };
}
