/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Per-role visual identity for agent sessions.
 */

import type { SessionRole } from '../../viewmodel/session-breadcrumbs-vm.js';

/** Background tint and border colour for a role's avatar. */
export const ROLE_COLOR: Record<SessionRole, string> = {
  // The categorical identity hues (app.css --lane-*): light in dark, deep in
  // light, so the avatar's letter in --text-inverse is AA on the disc in both
  // themes.
  manager: 'var(--lane-7)',
  startup: 'var(--lane-5)',
  implementation: 'var(--lane-1)',
  coordinator: 'var(--lane-8)',
  reviewer: 'var(--lane-4)',
  supervisor: 'var(--lane-3)',
  synthesizer: 'var(--lane-11)',
  research: 'var(--lane-12)',
  planning: 'var(--lane-10)',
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
