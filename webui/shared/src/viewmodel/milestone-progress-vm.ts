/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Milestone Progress ViewModel
 *
 * Pure presentation ViewModel for milestone progress display. Encapsulates all
 * formatting logic: progress percentages, status icons, milestone labels,
 * deliverable counts, and verification summaries.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no SolidJS or
 * framework dependencies. All calculations are synchronous and derive state
 * from a MilestoneProgressResponse. Can be tested entirely without a browser
 * or DOM.
 */

import { format, t, tn } from '../l10n';
import type { MilestoneProgressResponse, MilestoneFileProgress, MilestoneDetail } from '../api.js';
import {
  milestoneRatioText,
  progressPercent,
  progressText as bothRatios,
  type PlanProgress,
} from './milestone-vm.js';

// =============================================================================
// Pure helper functions
// =============================================================================

/**
 * Returns a text-based status icon for a milestone status.
 *
 * @param status - Milestone status string
 * @returns A single-character text icon
 */
export const getStatusIcon = (status: string): string => {
  switch (status) {
    case 'completed':
      return '\u2713'; // ✓
    case 'in_progress':
      return '\u2192'; // →
    case 'planned':
      return '\u25CB'; // ○
    case 'blocked':
      return '\u2715'; // ✕
    default:
      return '\u25CB'; // ○
  }
};

/**
 * Returns the border colour class (a theme token) for a milestone status.
 *
 * @param status - Milestone status string
 * @returns Tailwind CSS border color class
 */
export const getStatusColor = (status: string): string => {
  switch (status) {
    case 'completed':
      return 'border-status-success';
    case 'in_progress':
      return 'border-brand-primary';
    case 'planned':
      return 'border-bdr-interactive';
    case 'blocked':
      return 'border-status-error';
    default:
      return 'border-bdr-interactive';
  }
};

/**
 * Formats deliverable counts into a compact display string.
 *
 * @param done - Number of completed deliverables
 * @param total - Total number of deliverables
 * @returns Formatted string like "3/7 deliverables"
 */
export const formatDeliverableCounts = (done: number, total: number): string => {
  // English uses the plural for every count here ("1/1 deliverables"); the
  // plural helper still lets a translation choose its own form.
  return format(
    tn(
      '{$done}/{$total} deliverables',
      '{$done}/{$total} deliverables',
      { total, done },
      {
        comment: 'Compact count. done: deliverables checked; total: deliverables listed',
      },
    ),
  );
};

/** The compact milestone count, "2/5 milestones" (plural for every count in English). */
const formatMilestoneCounts = (done: number, total: number): string =>
  format(
    tn(
      '{$done}/{$total} milestones',
      '{$done}/{$total} milestones',
      { total, done },
      {
        comment: 'Compact count. done: milestones completed; total: milestones in the plan',
      },
    ),
  );

/**
 * Formats verification counts into a compact display string.
 *
 * @param passing - Number of passing tests
 * @param failing - Number of failing tests
 * @param pending - Number of pending tests
 * @returns Formatted string like "2 passing, 1 failing, 3 pending"
 */
export const formatVerificationCounts = (
  passing: number,
  failing: number,
  pending: number,
): string => {
  // Each count is its own message; the parts form a comma-separated list.
  const parts: string[] = [];
  if (passing > 0)
    parts.push(
      format(
        tn(
          '{$passing} passing',
          '{$passing} passing',
          { passing },
          {
            comment: 'passing: number of passing verification tests',
          },
        ),
      ),
    );
  if (failing > 0)
    parts.push(
      format(
        tn(
          '{$failing} failing',
          '{$failing} failing',
          { failing },
          {
            comment: 'failing: number of failing verification tests',
          },
        ),
      ),
    );
  if (pending > 0)
    parts.push(
      format(
        tn(
          '{$pending} pending',
          '{$pending} pending',
          { pending },
          {
            comment: 'pending: number of verification tests not yet run',
          },
        ),
      ),
    );
  if (parts.length === 0) return format(t`no tests`);
  return parts.join(', ');
};

/**
 * A milestones file's progress (`GET /api/v1/tasks/{id}/milestones`): its
 * summary's milestone counts and its milestones' deliverable counts summed
 * (absent when no milestone lists a deliverable).
 */
export const fileProgress = (file: MilestoneFileProgress): PlanProgress => {
  const done = file.milestones.reduce((n, m) => n + m.deliverables.done, 0);
  const total = file.milestones.reduce((n, m) => n + m.deliverables.total, 0);
  return {
    milestones: { done: file.summary.completedMilestones, total: file.summary.totalMilestones },
    ...(total > 0 ? { deliverables: { done, total } } : {}),
  };
};

// =============================================================================
// Milestone Item Interface (output from VM)
// =============================================================================

/**
 * Formatted milestone data for rendering in the detail view.
 */
export interface MilestoneItem {
  /** Milestone ID (e.g. "M1") */
  id: string;
  /** Milestone title */
  title: string;
  /** Raw status string */
  status: string;
  /** Text status icon */
  statusIcon: string;
  /** Tailwind border color class */
  statusColor: string;
  /** Formatted deliverable count string */
  deliverableText: string;
  /** Formatted verification count string */
  verificationText: string;
  /** Number of completed deliverables */
  deliverablesDone: number;
  /** Total number of deliverables */
  deliverablesTotal: number;
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for milestone progress display.
 *
 * Takes a MilestoneProgressResponse (or null) and exposes computed getters
 * for progress bars, labels, and formatted milestone items.
 *
 * This class is framework-agnostic and can be tested as a plain TypeScript
 * class without any DOM, SolidJS, or browser APIs.
 */
export class MilestoneProgressVM {
  private data: MilestoneProgressResponse | null;

  constructor(data: MilestoneProgressResponse | null) {
    this.data = data;
  }

  /** The primary milestone file (first in the list), or null. */
  private get primaryFile(): MilestoneFileProgress | null {
    return this.files[0] ?? null;
  }

  private get displayFiles(): MilestoneFileProgress[] {
    const files = (this.data?.files ?? []).filter(file => file.summary.totalMilestones > 0);
    const activeFiles = files.filter(
      file => file.summary.completedMilestones < file.summary.totalMilestones,
    );
    return activeFiles.length > 0 ? activeFiles : files;
  }

  /** The primary file's progress (milestones and deliverables), or null without one. */
  get planProgress(): PlanProgress | null {
    const file = this.primaryFile;
    return file ? fileProgress(file) : null;
  }

  /**
   * Overall progress percentage (0-100): the deliverables checked, or the
   * milestones completed when no deliverable is listed (`progressPercent`).
   */
  get progressPercent(): number {
    const progress = this.planProgress;
    return progress ? progressPercent(progress) : 0;
  }

  /** The bar's state: blocked when a milestone is, done at 100 %, else active. */
  get barState(): 'blocked' | 'done' | 'active' {
    const file = this.primaryFile;
    if (file?.status === 'blocked' || file?.milestones.some(m => m.status === 'blocked'))
      return 'blocked';
    return this.progressPercent >= 100 ? 'done' : 'active';
  }

  /**
   * The compact count beside a card's bar, of what the bar draws: "9/19
   * deliverables", or "2/5 milestones" when no deliverable is listed.
   */
  get progressText(): string {
    const progress = this.planProgress;
    if (!progress) return formatMilestoneCounts(0, 0);
    const d = progress.deliverables;
    if (d && d.total > 0) return formatDeliverableCounts(d.done, d.total);
    return formatMilestoneCounts(progress.milestones.done, progress.milestones.total);
  }

  /**
   * Both ratios, for tooltips and the detail view: "9 of 19 deliverables · 0
   * of 3 milestones" (milestone-vm's `progressText`).
   */
  get progressSummary(): string {
    const progress = this.planProgress;
    return progress ? bothRatios(progress) : milestoneRatioText({ done: 0, total: 0 });
  }

  /**
   * Current milestone label like "M1: Core Implementation (3/7 deliverables)".
   * Returns null if no current milestone is set.
   */
  get currentMilestoneLabel(): string | null {
    const file = this.primaryFile;
    if (!file || !file.currentMilestone) return null;

    const currentMs = file.milestones.find(m => m.id === file.currentMilestone);
    if (!currentMs) {
      // Fallback: just show the ID and summary title
      const id = file.currentMilestone;
      const title = file.summary.currentMilestoneTitle;
      return title
        ? format(
            t({
              comment: 'id: milestone ID such as M1; title: the milestone title',
            })`${id}: ${title}`,
          )
        : id;
    }

    const id = currentMs.id;
    const title = currentMs.title;
    const counts = formatDeliverableCounts(
      currentMs.deliverables.done,
      currentMs.deliverables.total,
    );
    return format(
      t({
        comment:
          'id: milestone ID such as M1; title: the milestone title; counts: a compact count such as "3/7 deliverables"',
      })`${id}: ${title} (${counts})`,
    );
  }

  /**
   * Array of formatted milestone items for the detail view.
   */
  get milestoneItems(): MilestoneItem[] {
    const file = this.primaryFile;
    if (!file) return [];

    return file.milestones.map((m: MilestoneDetail) => ({
      id: m.id,
      title: m.title,
      status: m.status,
      statusIcon: getStatusIcon(m.status),
      statusColor: getStatusColor(m.status),
      deliverableText: formatDeliverableCounts(m.deliverables.done, m.deliverables.total),
      verificationText: formatVerificationCounts(
        m.verifications.passing,
        m.verifications.failing,
        m.verifications.pending,
      ),
      deliverablesDone: m.deliverables.done,
      deliverablesTotal: m.deliverables.total,
    }));
  }

  /** Whether there is any data to display. */
  get hasData(): boolean {
    return this.primaryFile !== null;
  }

  /** All milestone files (for multi-file scenarios). */
  get files(): MilestoneFileProgress[] {
    return this.displayFiles;
  }
}
