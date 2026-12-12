/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Task-Details health chips ViewModel (Session-Analytics M4).
 *
 * Derives the two session-health chips shown on the Task Details header
 * (`specs/WebUI-PRD.md` §Task Details Header) from session data:
 *
 * - **N halts prevented** — the count of prevented halts the session's host
 *   published (`specs/Prevented-Halts-Metric.md` PHM-AREQ1: computed once, in
 *   the daemon or the session's host, and displayed here). Clicking it opens
 *   the halts popup (SVSB-AREQ19): the published leaves by name, whose last
 *   row, `Open analytics`, deep-links into the Session Analytics session view.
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

import type { PreventedHaltLeafTable } from '@agent-harbor/rest-client';

import { format, t, tn } from '../l10n';
import { haltsPopupRows, type HaltsPopupRow, type PublishedLeaf } from './halts-popup-vm.js';
import { formatSnapshotSize } from './snapshot-vm.js';

// =============================================================================
// Prevented halts: a published number, never counted here
// =============================================================================

// The prevented-halts count is NOT derived in the WebUI. It is computed once,
// by `ah_analytics::SessionPreventedHalts` (which applies the selection and
// per-episode dedup rule of `crates/ah-analytics/src/prevented_halts.rs`), in
// the Agent Harbor daemon or in the process that hosts the session, and
// published live on the session event stream as a
// `SessionPreventedHaltsEvent` (`type: 'prevented_halts'`). This ViewModel's
// `preventedHalts` input is that published number.
//
// `specs/Prevented-Halts-Metric.md` PHM-AREQ1 (operator, 2026-11-25) removed
// the client-side `countPreventedHaltEvents` that used to live here rather
// than keeping a second rule: a rule written in another language drifts from
// the Rust one, and a rule applied to whichever events a page had loaded could
// not agree with it even while the two rules matched (the chip counted the
// initially-loaded activity events only, so it missed every qualifying event
// that arrived afterwards).
//
// What stays here is display logic: the clamping and formatting below.

/** The SSE/stream `type` discriminator of a prevented-halts publication. */
const PREVENTED_HALTS_PUBLICATION_TYPE = 'prevented_halts';

/**
 * The count a session event publishes, or `undefined` when the event is not a
 * prevented-halts publication.
 *
 * This is the WHOLE of the WebUI's prevented-halts logic: read the number the
 * session's host published. Every display surface (the Task Details page and
 * its tests) reads a publication through this one function, so there is a
 * single place the shape of the publication is known and no place at all where
 * events are selected or deduplicated.
 *
 * A publication whose `count` is not a finite non-negative number is ignored
 * (`undefined`), so a malformed frame leaves the last known count standing
 * rather than blanking the chip.
 *
 * `unknown` rather than a typed session event: the same reader serves the
 * typed `SessionEvent` union the live stream delivers and the plain frames a
 * test or a stand-in hands it, and a frame from an unknown producer is data to
 * be checked, not a shape to be trusted. Everything it needs is narrowed here.
 */
export function readPreventedHaltsPublication(event: unknown): number | undefined {
  if (event === null || typeof event !== 'object') return undefined;
  if (!('type' in event) || event.type !== PREVENTED_HALTS_PUBLICATION_TYPE) return undefined;
  if (!('count' in event)) return undefined;
  const count: unknown = event.count;
  if (typeof count !== 'number' || !Number.isFinite(count) || count < 0) return undefined;
  return count;
}

/**
 * The leaves a session event publishes (`SessionPreventedHaltsEvent.leaves`:
 * keys and counts), or `undefined` when the event is not a prevented-halts
 * publication. A publication without the field (written before the leaves)
 * publishes none. An entry whose key is not a string or whose count is not a
 * finite positive number is dropped, so a malformed entry never shows as a
 * row.
 *
 * Like {@link readPreventedHaltsPublication}, it only reads what the host
 * published: the popup's rows come from these and the server's leaf table.
 */
export function readPreventedHaltsLeaves(event: unknown): PublishedLeaf[] | undefined {
  if (readPreventedHaltsPublication(event) === undefined) return undefined;
  const leaves: unknown = (event as { leaves?: unknown }).leaves;
  if (!Array.isArray(leaves)) return [];
  return leaves.flatMap((entry: unknown): PublishedLeaf[] => {
    if (entry === null || typeof entry !== 'object') return [];
    const { leaf, count } = entry as { leaf?: unknown; count?: unknown };
    if (typeof leaf !== 'string' || typeof count !== 'number') return [];
    if (!Number.isFinite(count) || count <= 0) return [];
    return [{ leaf, count }];
  });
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

/**
 * The halts chip additionally carries the halts popup it opens
 * (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ19, § Halts popup).
 */
export interface HaltsPreventedChipVM extends HealthChipVM {
  /**
   * The popup's rows (`halts-popup-vm`): the published leaves named from the
   * server's leaf table, `Open analytics` last. Its `Open analytics` row
   * activates {@link HealthChipVM.nav}, where the chip itself used to go.
   */
  popupRows: HaltsPopupRow[];
}

/** The full set of Task Details header health chips. */
export interface TaskHealthChips {
  haltsPrevented: HaltsPreventedChipVM;
  changesRecorded: ChangesRecordedChipVM;
}

/** Inputs the chips are derived from (session-scoped analytics data). */
export interface TaskHealthChipsInput {
  /** The session the chips are scoped to. */
  sessionId: string;
  /**
   * The prevented-halts count the session's host published
   * (`SessionPreventedHaltsEvent.count`), held as received. Never counted
   * here: PHM-AREQ1 keeps the one computation in the daemon / session host.
   */
  preventedHalts: number;
  /**
   * The non-zero leaves the same publication carried
   * (`SessionPreventedHaltsEvent.leaves`), held as received; none when absent.
   */
  preventedHaltLeaves?: readonly PublishedLeaf[];
  /**
   * The leaf names `GET /api/v1/analytics/prevented-halt-leaves` served;
   * absent while it has not arrived (the popup then lists keys).
   */
  leafTable?: PreventedHaltLeafTable;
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

/**
 * Formats the halts-prevented chip label (no icon glyph). The English label
 * has always used the plural for every count (`1 halts prevented`), so both
 * plural forms read the same in English.
 */
export function formatHaltsPreventedLabel(count: number): string {
  return format(
    tn(
      '{$count} halts prevented',
      '{$count} halts prevented',
      { count },
      {
        comment: 'count: halts the harness prevented in this session',
      },
    ),
  );
}

/** Formats the changes-recorded chip label (no icon glyph), e.g. `5 changes recorded · 412 MB`. */
export function formatChangesRecordedLabel(count: number, diskBytes: number): string {
  const size = formatSnapshotSize(diskBytes);
  if (count === 0) {
    return format(
      t({
        comment: 'size: the disk space the recorded snapshots use (412 MB)',
      })`0 snapshots recorded · ${size}`,
    );
  }
  return format(
    tn(
      '{$count} change recorded · {$size}',
      '{$count} changes recorded · {$size}',
      { count, size },
      {
        comment: 'count: recorded filesystem changes; size: the disk space they use (412 MB)',
      },
    ),
  );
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
      popupRows: haltsPopupRows(input.preventedHaltLeaves ?? [], input.leafTable),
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
