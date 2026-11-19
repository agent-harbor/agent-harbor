/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Task-Details health chips ViewModel (Session-Analytics M4).
 *
 * Derives the two session-health chips shown on the Task Details header
 * (`specs/WebUI-PRD.md` §Task Details Header) from session data:
 *
 * - **N halts prevented** — the running count of prevented halts for the
 *   session (`specs/Prevented-Halts-Metric.md`). Clicking it deep-links
 *   into the Session Analytics session view (the destination screen lands in
 *   SA M5 — this module only produces the navigation intent / route seam).
 * - **N changes recorded · S MB** — the session's recorded-change count
 *   (filesystem snapshots, one per top-level tool execution) and the disk they
 *   consume (`specs/Session-Analytics.md`). Clicking it opens the
 *   recorded-changes management surface (the AgentHarborFS Snapshot Browser).
 *
 * This is the WebUI mirror of the TUI `SessionIndicatorsViewModel`
 * (`crates/ah-tui/src/view_model/session_indicators.rs`) and its
 * `SessionViewerNavIntent::OpenAnalyticsForSession` deep-link seam.
 *
 * **Key Principle**: this ViewModel exposes semantic state (counts, labels,
 * navigation intents) with no framework/presentation dependencies. Icon glyphs
 * and styling belong in the View layer.
 */

import { formatSnapshotSize } from './snapshot-vm.js';

// =============================================================================
// Prevented-halts derivation from the session event stream
// =============================================================================

/**
 * The `type` discriminators (snake_case, matching the Rust `SessionEvent`
 * `#[serde(tag = "type", rename_all = "snake_case")]`) of the events the
 * Prevented-Halts metric counts. Mirrors
 * `crates/ah-analytics/src/prevented_halts.rs`.
 */
export const PREVENTED_HALT_EVENT_TYPES = [
  'proxy_credential_rotated',
  'proxy_rate_limit_absorbed',
  'dispatcher_restarted',
  'anti_halting_resume_confirmed',
  'session_resumed',
] as const;

/**
 * A loosely-typed session event. The prevented-halt source events are not yet
 * part of the generated rest-client `SessionEvent` union, so the helper reads
 * the fields it needs defensively from a record shape. This keeps the WebUI
 * derivation faithful to the metric while the typed events land.
 */
export interface PreventedHaltSourceEvent {
  type?: string;
  timestamp?: number;
  deliverer?: string;
  upstreamRequestId?: string;
  accountRotatedTo?: string;
  campaignId?: string;
  restartSeq?: number;
  interventionId?: string;
  [key: string]: unknown;
}

const UNIT_SEP = '\u001f';

/**
 * Computes the per-episode dedup identity for a prevented-halt source event,
 * mirroring the dedup keys the Rust metric uses. Returns `null` for events that
 * are not prevented-halt sources (or a `session_resumed` whose deliverer is not
 * the Manager — a human/system resume is not a prevented halt).
 */
function preventedHaltEpisodeKey(event: PreventedHaltSourceEvent): string | null {
  switch (event.type) {
    case 'proxy_credential_rotated':
      // Dedup (upstream_request_id, account_rotated_to).
      return `proxy_credential_rotated${UNIT_SEP}${event.upstreamRequestId ?? ''}${UNIT_SEP}${
        event.accountRotatedTo ?? ''
      }`;
    case 'proxy_rate_limit_absorbed':
      // Dedup (upstream_request_id).
      return `proxy_rate_limit_absorbed${UNIT_SEP}${event.upstreamRequestId ?? ''}`;
    case 'dispatcher_restarted':
      // Dedup (campaign_id, restart_seq).
      return `dispatcher_restarted${UNIT_SEP}${event.campaignId ?? ''}${UNIT_SEP}${
        event.restartSeq ?? ''
      }`;
    case 'anti_halting_resume_confirmed':
      // Dedup (intervention_id).
      return `anti_halting_resume_confirmed${UNIT_SEP}${event.interventionId ?? ''}`;
    case 'session_resumed':
      // Only Manager-delivered resumes are prevented halts; dedup (resume_seq =
      // the resume event's timestamp).
      if (event.deliverer !== 'manager') return null;
      return `session_resumed${UNIT_SEP}${event.timestamp ?? ''}`;
    default:
      return null;
  }
}

/**
 * Counts the prevented halts represented by a session's event stream, applying
 * the same per-episode dedup the analytics metric applies so redundant
 * re-records of one episode fold into a single count.
 *
 * @param events - The session events (as delivered by the event stream / SSR
 *   `recent_events`). Non-source events are ignored.
 * @returns The number of distinct prevented-halt episodes.
 */
export function countPreventedHaltEvents(
  events: ReadonlyArray<PreventedHaltSourceEvent> | null | undefined,
): number {
  if (!events || events.length === 0) return 0;
  const episodes = new Set<string>();
  for (const event of events) {
    const key = preventedHaltEpisodeKey(event);
    if (key !== null) {
      episodes.add(key);
    }
  }
  return episodes.size;
}

// =============================================================================
// Deep-link navigation intents
// =============================================================================

/** Which surface a health chip deep-links to when activated. */
export type HealthChipTarget = 'analytics-session' | 'snapshot-browser';

/**
 * A navigation intent produced by activating a health chip. Mirrors the TUI
 * `SessionViewerNavIntent` seam: the WebUI router / Task Details page consumes
 * `target` (and `route`) to navigate. The `analytics-session` destination
 * screen itself lands in SA M5 — this intent is the stable seam.
 */
export interface HealthChipNavIntent {
  /** The surface the chip opens. */
  target: HealthChipTarget;
  /** The session the intent is scoped to. */
  sessionId: string;
  /** The router path/anchor the app navigates to for this intent. */
  route: string;
}

/**
 * Builds the deep-link intent for the "N halts prevented" chip: the Session
 * Analytics session view (SA M5 destination; route is the M4 seam).
 */
export function haltsPreventedNavIntent(sessionId: string): HealthChipNavIntent {
  return {
    target: 'analytics-session',
    sessionId,
    route: `/analytics/sessions/${encodeURIComponent(sessionId)}`,
  };
}

/**
 * Builds the deep-link intent for the "N changes recorded · S MB" chip: the
 * AgentHarborFS Snapshot Browser recorded-changes management surface, opened as a
 * panel on the Task Details page for the session.
 */
export function changesRecordedNavIntent(sessionId: string): HealthChipNavIntent {
  return {
    target: 'snapshot-browser',
    sessionId,
    route: `/tasks/${encodeURIComponent(sessionId)}?panel=snapshot-browser`,
  };
}

// =============================================================================
// Chip ViewModels
// =============================================================================

/** Semantic icon identifier for a health chip (View maps to a glyph). */
export type HealthChipIcon = 'halts-prevented' | 'changes-recorded';

/** A derived, render-ready health chip. */
export interface HealthChipVM {
  /** Semantic icon id (the View draws no glyph for either, the operator 2026-11-19). */
  icon: HealthChipIcon;
  /** The primary numeric value the chip reports. */
  count: number;
  /** Text label without the leading icon glyph, e.g. `3 halts prevented`. */
  label: string;
  /** Deep-link intent activated on click. */
  nav: HealthChipNavIntent;
  /** Stable test id for the chip element. */
  testId: string;
}

/** The changes-recorded chip additionally carries the disk footprint. */
export interface ChangesRecordedChipVM extends HealthChipVM {
  /**
   * Whether the chip is shown, by the TUI session viewer's rule
   * (`SessionIndicatorsViewModel::shows_changes`, SVSB-AREQ1): whenever the
   * session takes filesystem snapshots, even before its first one, and never
   * when it runs with `--fs-snapshots disable`, whatever its count.
   */
  shown: boolean;
  /** On-disk bytes the recorded changes consume (nominal footprint). */
  diskBytes: number;
  /** Human-readable disk label, e.g. `412 MB`. */
  diskLabel: string;
}

/** The full set of Task Details header health chips. */
export interface TaskHealthChips {
  haltsPrevented: HealthChipVM;
  changesRecorded: ChangesRecordedChipVM;
}

/** Inputs the chips are derived from (session-scoped analytics data). */
export interface TaskHealthChipsInput {
  /** The session the chips are scoped to. */
  sessionId: string;
  /** Prevented-halts count for the session (see `countPreventedHaltEvents`). */
  preventedHalts: number;
  /** Number of recorded changes (filesystem snapshots) the session holds. */
  changesRecorded: number;
  /** On-disk bytes the recorded changes consume (nominal footprint). */
  diskBytes: number;
  /**
   * Whether the session takes filesystem snapshots at all (`snapshotsDisabled`
   * of `GET /api/v1/sessions/{id}/fs-snapshots` negated). Unknown (absent)
   * counts as taking them, as in the TUI.
   */
  recordsChanges?: boolean;
}

/** Formats the halts-prevented chip label (no icon glyph). */
export function formatHaltsPreventedLabel(count: number): string {
  return `${count} halts prevented`;
}

/** Formats the changes-recorded chip label (no icon glyph), e.g. `5 changes recorded · 412 MB`. */
export function formatChangesRecordedLabel(count: number, diskBytes: number): string {
  if (count === 0) {
    return `0 snapshots recorded · ${formatSnapshotSize(diskBytes)}`;
  }
  const noun = count === 1 ? 'change' : 'changes';
  return `${count} ${noun} recorded · ${formatSnapshotSize(diskBytes)}`;
}

/**
 * Derives the Task Details header health chips from session data.
 *
 * @param input - Session-scoped counts + disk footprint.
 * @returns The two render-ready chips with labels and deep-link intents.
 */
export function deriveTaskHealthChips(input: TaskHealthChipsInput): TaskHealthChips {
  const halts = Math.max(0, Math.floor(input.preventedHalts));
  const changes = Math.max(0, Math.floor(input.changesRecorded));
  const diskBytes = Math.max(0, input.diskBytes);

  return {
    haltsPrevented: {
      icon: 'halts-prevented',
      count: halts,
      label: formatHaltsPreventedLabel(halts),
      nav: haltsPreventedNavIntent(input.sessionId),
      testId: 'task-health-chip-halts-prevented',
    },
    changesRecorded: {
      icon: 'changes-recorded',
      count: changes,
      label: formatChangesRecordedLabel(changes, diskBytes),
      diskBytes,
      diskLabel: formatSnapshotSize(diskBytes),
      shown: input.recordsChanges ?? true,
      nav: changesRecordedNavIntent(input.sessionId),
      testId: 'task-health-chip-changes-recorded',
    },
  };
}
