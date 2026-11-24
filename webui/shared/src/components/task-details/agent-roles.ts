/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Per-role visual identity for agent sessions.
 */

import type { SessionRole } from '../../viewmodel/session-breadcrumbs-vm.js';

/** Background tint and border colour for a role's avatar. */
export const ROLE_COLOR: Record<SessionRole, string> = {
  // The palette's 400 tones: light in dark, and in light (app.css "Light
  // theme: the dark-first Tailwind palette") their 700 tone, so the avatar's
  // letter in --text-inverse is AA on the disc in both themes.
  manager: 'var(--color-purple-400)',
  startup: 'var(--color-blue-400)',
  implementation: 'var(--color-cyan-400)',
  coordinator: 'var(--color-orange-400)',
  reviewer: 'var(--color-green-400)',
  supervisor: 'var(--color-yellow-400)',
  synthesizer: 'var(--color-sky-400)',
  research: 'var(--color-pink-400)',
  planning: 'var(--color-indigo-400)',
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
