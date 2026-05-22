/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Per-role visual identity for agent sessions.
 */

import type { SessionRole } from '../../viewmodel/session-breadcrumbs-vm.js';

/** Background tint and border colour for a role's avatar. */
export const ROLE_COLOR: Record<SessionRole, string> = {
  manager: '#c084fc',
  startup: '#60a5fa',
  implementation: '#22d3ee',
  coordinator: '#fb923c',
  reviewer: '#4ade80',
  supervisor: '#facc15',
  synthesizer: '#38bdf8',
  research: '#f472b6',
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

export interface ActiveAgent {
  id: string;
  role: SessionRole;
  /** Short label shown in tooltip and aria-label. */
  label: string;
  /** Drives the pulse indicator on the avatar. */
  status: 'running' | 'completed' | 'queued' | 'failed' | 'paused';
}
