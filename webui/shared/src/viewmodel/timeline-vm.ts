/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feature 8: Session Timeline / Time-Travel ViewModel
 *
 * Pure presentation ViewModel for session timeline scrubber functionality.
 * Handles duration formatting, moment positioning, icon mapping, phase grouping,
 * and relative time formatting for the time-travel feature.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All functions are pure and synchronous. Can be tested entirely without browser
 * or TestClock.
 *
 * **Design Principle**: ViewModels expose semantic state as enums/strings,
 * not visual presentation values (colors, CSS classes). The View layer maps
 * these to visual properties.
 *
 * **Spec Reference**: specs/Agent-Time-Travel.md
 *
 * **Usage**:
 * ```typescript
 * formatDuration(754);        // "12m 34s"
 * formatDuration(3900);       // "1h 5m"
 * getMomentPosition(moment, timeline); // 0-100 percentage
 * getMomentIcon(moment);      // icon name based on label
 * groupMomentsByPhase(moments); // groups by time proximity
 * formatMomentTime(timestamp, startTime); // relative to session start
 * ```
 */

import { format, t } from '../l10n';

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * A labeled point in the session recording timeline.
 */
export interface SessionMoment {
  /** Unique identifier for this moment */
  id: string;
  /** Session this moment belongs to */
  sessionId: string;
  /** Human-readable label describing what happened */
  label: string;
  /** ISO 8601 timestamp of this moment */
  timestamp: string;
  /** Associated filesystem snapshot ID, if any */
  snapshotId?: string;
  /** Whether this moment can serve as a branch point */
  isBranchPoint: boolean;
}

/**
 * The ordered set of moments across a session.
 */
export interface SessionTimeline {
  /** Ordered list of moments in the session */
  moments: SessionMoment[];
  /** ID of the currently active moment */
  currentMomentId: string;
  /** Total session duration in seconds */
  totalDuration: number;
}

/**
 * A group of moments that are temporally close together.
 */
export interface MomentGroup {
  /** Label for the group (derived from first moment) */
  label: string;
  /** Moments in this group */
  moments: SessionMoment[];
  /** Start timestamp of the group */
  startTime: string;
  /** End timestamp of the group */
  endTime: string;
}

// =============================================================================
// Constants
// =============================================================================

/** Threshold in milliseconds for grouping moments into phases */
const PHASE_GROUP_THRESHOLD_MS = 5 * 60 * 1000; // 5 minutes

// =============================================================================
// Pure Helper Functions
// =============================================================================

/**
 * Formats a duration in seconds to a human-readable string.
 *
 * Format rules:
 * - Less than 1 minute: "Xs"
 * - Less than 1 hour: "Xm Ys"
 * - 1 hour or more: "Xh Ym"
 *
 * @param seconds - Duration in seconds
 * @returns Formatted duration string
 */
export function formatDuration(seconds: number): string {
  if (seconds < 0) {
    return format(t({ comment: 'A duration of zero seconds, abbreviated' })`0s`);
  }

  const totalSeconds = Math.floor(seconds);
  const totalMinutes = Math.floor(totalSeconds / 60);
  const totalHours = Math.floor(totalMinutes / 60);

  const secs = totalSeconds % 60;
  const mins = totalMinutes % 60;

  if (totalMinutes === 0) {
    return format(
      t({
        comment: 'A short duration; totalSeconds: whole seconds (under 60), abbreviated "s"',
      })`${totalSeconds}s`,
    );
  }

  if (totalHours === 0) {
    return format(
      t({
        comment:
          'A duration; totalMinutes: minutes (under 60), secs: seconds, abbreviated "m" and "s"',
      })`${totalMinutes}m ${secs}s`,
    );
  }

  // Pre-formatted, so a very long session keeps its ungrouped digits.
  const hours = String(totalHours);
  return format(
    t({
      comment:
        'A long duration; hours: whole hours, mins: minutes (under 60), abbreviated "h" and "m"',
    })`${hours}h ${mins}m`,
  );
}

/**
 * Calculates the position of a moment on the timeline as a percentage (0-100).
 *
 * Position is based on the moment's timestamp relative to the first and last
 * moments in the timeline. Returns 0 for single-moment timelines.
 *
 * @param moment - The moment to position
 * @param timeline - The full session timeline
 * @returns Position as a percentage (0-100)
 */
export function getMomentPosition(moment: SessionMoment, timeline: SessionTimeline): number {
  if (timeline.moments.length <= 1 || timeline.totalDuration <= 0) {
    return 0;
  }

  const firstTimestamp = new Date(timeline.moments[0]!.timestamp).getTime();
  const totalDurationMs = timeline.totalDuration * 1000;

  const momentTime = new Date(moment.timestamp).getTime();
  const elapsed = momentTime - firstTimestamp;

  const percentage = (elapsed / totalDurationMs) * 100;
  return Math.max(0, Math.min(100, percentage));
}

/**
 * Returns a semantic icon name based on the moment's label.
 *
 * The View layer maps these icon names to actual icon components.
 *
 * @param moment - The moment to get an icon for
 * @returns Semantic icon name
 */
export function getMomentIcon(moment: SessionMoment): string {
  const label = moment.label.toLowerCase();

  if (label.includes('started') || label.includes('begin')) {
    return 'play';
  }
  if (label.includes('completed') || label.includes('finished') || label.includes('done')) {
    return 'check';
  }
  if (label.includes('fix')) {
    return 'wrench';
  }
  if (label.includes('branch') || label.includes('fork')) {
    return 'git-branch';
  }
  if (label.includes('test') && (label.includes('pass') || label.includes('passing'))) {
    return 'check-circle';
  }
  if (label.includes('test') && label.includes('fail')) {
    return 'x-circle';
  }
  if (label.includes('test') || label.includes('ran')) {
    return 'terminal';
  }
  if (label.includes('created') || label.includes('added') || label.includes('wrote')) {
    return 'file-plus';
  }
  if (label.includes('edited') || label.includes('modified') || label.includes('updated')) {
    return 'edit';
  }
  if (label.includes('deleted') || label.includes('removed')) {
    return 'file-minus';
  }
  if (label.includes('analyz') || label.includes('review') || label.includes('read')) {
    return 'search';
  }
  if (label.includes('error') || label.includes('crash')) {
    return 'alert';
  }

  return 'circle';
}

/**
 * Groups moments by temporal proximity into phases.
 *
 * Moments within 5 minutes of each other are grouped together.
 * Each group is labeled after its first moment.
 *
 * @param moments - Ordered list of moments
 * @returns Array of moment groups
 */
export function groupMomentsByPhase(moments: SessionMoment[]): MomentGroup[] {
  if (moments.length === 0) {
    return [];
  }

  const groups: MomentGroup[] = [];
  const first = moments[0]!;
  let currentGroup: MomentGroup = {
    label: first.label,
    moments: [first],
    startTime: first.timestamp,
    endTime: first.timestamp,
  };

  for (let i = 1; i < moments.length; i++) {
    const prev = moments[i - 1]!;
    const curr = moments[i]!;
    const prevTime = new Date(prev.timestamp).getTime();
    const currTime = new Date(curr.timestamp).getTime();
    const gap = currTime - prevTime;

    if (gap > PHASE_GROUP_THRESHOLD_MS) {
      // Start a new group
      groups.push(currentGroup);
      currentGroup = {
        label: curr.label,
        moments: [curr],
        startTime: curr.timestamp,
        endTime: curr.timestamp,
      };
    } else {
      // Add to current group
      currentGroup.moments.push(curr);
      currentGroup.endTime = curr.timestamp;
    }
  }

  groups.push(currentGroup);
  return groups;
}

/**
 * Formats a moment's timestamp relative to the session start time.
 *
 * Format: "+Xm Ys" or "+Xh Ym" depending on elapsed time.
 * Returns "+0s" if the moment is at the start.
 *
 * @param timestamp - ISO 8601 timestamp of the moment
 * @param startTime - ISO 8601 timestamp of the session start
 * @returns Formatted relative time string
 */
export function formatMomentTime(timestamp: string, startTime: string): string {
  const momentMs = new Date(timestamp).getTime();
  const startMs = new Date(startTime).getTime();
  const elapsedSeconds = Math.max(0, Math.floor((momentMs - startMs) / 1000));

  const elapsed = formatDuration(elapsedSeconds);
  return format(
    t({
      comment: 'Time since the session started; elapsed: a short duration such as "12m 34s"',
    })`+${elapsed}`,
  );
}
