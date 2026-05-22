/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Per-role visual identity for agent sessions.
 *
 * Used by AgentAvatar, SessionBreadcrumbs (live-agents row), and the manager
 * follow-up popup. Colours mirror SessionGraph.tsx so the avatars and the
 * graph view share the same role palette.
 */

import type { SessionRole } from '~/viewmodel/session-breadcrumbs-vm';

/** Background tint and border colour for a role's avatar. */
export const ROLE_COLOR: Record<SessionRole, string> = {
  manager: '#c084fc', // purple
  startup: '#60a5fa',
  implementation: '#22d3ee', // cyan
  coordinator: '#fb923c', // orange
  reviewer: '#4ade80', // green
  supervisor: '#facc15', // yellow
  synthesizer: '#38bdf8',
  research: '#f472b6', // pink
  planning: '#93c5fd',
};

/** Short 2-3 character glyph rendered inside the avatar. */
export const ROLE_GLYPH: Record<SessionRole, string> = {
  manager: 'MG',
  startup: 'ST',
  implementation: '</>',
  coordinator: 'CO',
  reviewer: 'RV',
  supervisor: 'SV',
  synthesizer: 'SY',
  research: 'RS',
  planning: 'PL',
};

/** Long-form label for tooltips, status strips, and aria text. */
export const ROLE_LABEL: Record<SessionRole, string> = {
  manager: 'Manager',
  startup: 'Start-Up',
  implementation: 'Implementation',
  coordinator: 'Coordinator',
  reviewer: 'Reviewer',
  supervisor: 'Supervisor',
  synthesizer: 'Synthesizer',
  research: 'Research',
  planning: 'Planning',
};

/**
 * Lightweight projection used by the live-agents row and the manager popup
 * trigger. Distinct from `SessionInfo` (full DAG) and `TaskSessionInfo`
 * (REST response) — those carry more topology than the chip needs.
 */
export interface ActiveAgent {
  id: string;
  role: SessionRole;
  /** Short label shown in tooltip and aria-label (often the session name). */
  label: string;
  /** Drives the pulse indicator on the avatar. */
  status: 'running' | 'completed' | 'queued' | 'failed' | 'paused';
}
