/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Snapshot Browser reclamation store (Session-Analytics M4).
 *
 * Encapsulates the multi-select + delete/reclaim state of the AgentHarborFS Snapshot
 * Browser's recorded-changes management surface
 * (`specs/Public/WebUI-PRD.md` §AgentHarborFS Snapshot Browser). It operates on the
 * SA M2 `SessionFsSnapshot` + `SessionSnapshotFootprint` shapes and drives the
 * reclaim through `POST /api/v1/sessions/:id/fs-snapshots/reclaim` (injected as
 * an async callback so the store stays framework/transport agnostic and
 * unit-testable).
 *
 * Semantics mirror the TUI Snapshot Management Modal
 * (`crates/ah-tui/src/view_model/changes_modal.rs`):
 * - Pinned rows (the active snapshot and branch points with live descendants)
 *   are non-selectable and rejected by reclaim.
 * - The footer reports the selected count and the bytes freed.
 * - After a reclaim the snapshot list, footprint, and storage bar update live.
 *
 * **Key Principle**: pure state management, no Solid/DOM imports. The View
 * layer mirrors the store into signals and maps semantic state to presentation.
 */

import type {
  SessionFsSnapshot,
  SessionSnapshotFootprint,
  ReclaimSessionFsSnapshotsResponse,
} from '@agent-harbor/rest-client';

import { formatSnapshotSize } from './snapshot-vm.js';

// =============================================================================
// Pure helpers (exported for unit testing and View reuse)
// =============================================================================

/**
 * Whether a snapshot may be selected for reclamation. Pinned snapshots (active
 * snapshot / branch points with live descendants) are protected.
 */
export function isSnapshotSelectable(snapshot: SessionFsSnapshot): boolean {
  return snapshot.pinned !== true;
}

/**
 * The bytes actually freed by deleting a snapshot: the reclaimable bytes where
 * the provider reports them, otherwise the nominal size. Mirrors the
 * per-snapshot reclaimable computation in `specs/Public/Session-Analytics.md`.
 */
export function snapshotFreeableBytes(snapshot: SessionFsSnapshot): number {
  if (typeof snapshot.reclaimableBytes === 'number') {
    return Math.max(0, snapshot.reclaimableBytes);
  }
  return Math.max(0, snapshot.nominalBytes);
}

/** The ids of all selectable (non-pinned) snapshots in a list. */
export function selectableSnapshotIds(snapshots: ReadonlyArray<SessionFsSnapshot>): string[] {
  return snapshots.filter(isSnapshotSelectable).map(s => s.id);
}

/**
 * The total bytes freed by reclaiming the given selection, summing only the
 * selected, selectable snapshots' freeable bytes.
 */
export function bytesToFreeForSelection(
  snapshots: ReadonlyArray<SessionFsSnapshot>,
  selectedIds: ReadonlySet<string> | ReadonlyArray<string>,
): number {
  const selected = selectedIds instanceof Set ? selectedIds : new Set(selectedIds);
  let total = 0;
  for (const snapshot of snapshots) {
    if (selected.has(snapshot.id) && isSnapshotSelectable(snapshot)) {
      total += snapshotFreeableBytes(snapshot);
    }
  }
  return total;
}

/** Render-ready storage-bar / footprint state derived from the footprint. */
export interface StorageBarState {
  /** Number of recorded changes (snapshots) the session holds. */
  snapshotCount: number;
  /** Total nominal on-disk bytes. */
  totalNominalBytes: number;
  /** Human-readable nominal footprint, e.g. `412 MB`. */
  nominalLabel: string;
  /** Total reclaimable bytes for the session (0 when not reportable). */
  reclaimableBytes: number;
  /** Human-readable reclaimable label. */
  reclaimableLabel: string;
  /** Whether the provider reports reclaimable bytes (else nominal-only). */
  reclaimableReportable: boolean;
  /** Fill percentage (0-100) of the bar against `totalSpaceBytes` when known. */
  percent: number;
  /** Human-readable `used / total` label when total space is known. */
  usageLabel?: string;
}

/**
 * Derives the storage bar state from a session footprint and, optionally, the
 * provider's total space (for the used/total percentage bar).
 */
export function deriveStorageBar(
  footprint: SessionSnapshotFootprint,
  totalSpaceBytes?: number,
): StorageBarState {
  const totalNominalBytes = Math.max(0, footprint.totalNominalBytes);
  const reclaimableBytes = Math.max(0, footprint.totalReclaimableBytes);

  let percent = 0;
  let usageLabel: string | undefined;
  if (totalSpaceBytes && totalSpaceBytes > 0) {
    percent = Math.min(100, Math.round((totalNominalBytes / totalSpaceBytes) * 100));
    usageLabel = `${formatSnapshotSize(totalNominalBytes)} / ${formatSnapshotSize(totalSpaceBytes)}`;
  }

  return {
    snapshotCount: footprint.snapshotCount,
    totalNominalBytes,
    nominalLabel: formatSnapshotSize(totalNominalBytes),
    reclaimableBytes,
    reclaimableLabel: formatSnapshotSize(reclaimableBytes),
    reclaimableReportable: footprint.reclaimableReportable,
    percent,
    ...(usageLabel !== undefined ? { usageLabel } : {}),
  };
}

// =============================================================================
// Store
// =============================================================================

/** Async reclaim boundary — wraps `client.reclaimSessionFsSnapshots`. */
export type ReclaimFn = (snapshotIds: string[]) => Promise<ReclaimSessionFsSnapshotsResponse>;

/** Configuration for the SnapshotBrowserStore. */
export interface SnapshotBrowserStoreConfig {
  /** The session the browser is scoped to. */
  sessionId: string;
  /** Initial recorded-change snapshots. */
  snapshots: SessionFsSnapshot[];
  /** Initial session footprint. */
  footprint: SessionSnapshotFootprint;
  /** Provider total space in bytes (for the used/total bar), if known. */
  totalSpaceBytes?: number;
  /** Async reclaim boundary; tests inject a stub. */
  reclaim: ReclaimFn;
}

/** Reclaim outcome exposed to the View after a reclaim completes. */
export interface ReclaimOutcome {
  deleted: string[];
  rejected: ReclaimSessionFsSnapshotsResponse['rejected'];
  footprint: SessionSnapshotFootprint;
}

/**
 * The recorded-changes reclamation store backing the Snapshot Browser.
 */
export class SnapshotBrowserStore {
  private readonly _sessionId: string;
  private _snapshots: SessionFsSnapshot[];
  private _footprint: SessionSnapshotFootprint;
  private readonly _totalSpaceBytes: number | undefined;
  private readonly _reclaim: ReclaimFn;
  private _selected = new Set<string>();
  private _reclaiming = false;
  private _lastRejected: ReclaimSessionFsSnapshotsResponse['rejected'] = [];

  constructor(config: SnapshotBrowserStoreConfig) {
    this._sessionId = config.sessionId;
    this._snapshots = [...config.snapshots];
    this._footprint = config.footprint;
    this._totalSpaceBytes = config.totalSpaceBytes;
    this._reclaim = config.reclaim;
  }

  // ---- Accessors ----------------------------------------------------------

  get sessionId(): string {
    return this._sessionId;
  }

  get snapshots(): readonly SessionFsSnapshot[] {
    return this._snapshots;
  }

  get footprint(): SessionSnapshotFootprint {
    return this._footprint;
  }

  get selectedIds(): string[] {
    return [...this._selected];
  }

  get selectedCount(): number {
    return this._selected.size;
  }

  get isReclaiming(): boolean {
    return this._reclaiming;
  }

  /** Rejections from the most recent reclaim (empty before the first). */
  get lastRejected(): ReclaimSessionFsSnapshotsResponse['rejected'] {
    return this._lastRejected;
  }

  /** The bytes freed if the current selection is reclaimed. */
  get bytesToFree(): number {
    return bytesToFreeForSelection(this._snapshots, this._selected);
  }

  /** The render-ready storage-bar / footprint state. */
  get storageBar(): StorageBarState {
    return deriveStorageBar(this._footprint, this._totalSpaceBytes);
  }

  isSelectable(id: string): boolean {
    const snapshot = this._snapshots.find(s => s.id === id);
    return snapshot ? isSnapshotSelectable(snapshot) : false;
  }

  isSelected(id: string): boolean {
    return this._selected.has(id);
  }

  /** Whether a reclaim can be attempted (selection non-empty, not in-flight). */
  get canReclaim(): boolean {
    return this._selected.size > 0 && !this._reclaiming;
  }

  // ---- Selection ----------------------------------------------------------

  /**
   * Toggles selection of a snapshot. Pinned (non-selectable) rows are rejected
   * — the selection is left unchanged and `false` is returned.
   */
  toggle(id: string): boolean {
    if (!this.isSelectable(id)) return false;
    if (this._selected.has(id)) {
      this._selected.delete(id);
    } else {
      this._selected.add(id);
    }
    return true;
  }

  /** Selects all selectable (non-pinned) snapshots. */
  selectAll(): void {
    this._selected = new Set(selectableSnapshotIds(this._snapshots));
  }

  /** Clears the selection. */
  clearSelection(): void {
    this._selected = new Set();
  }

  // ---- Reclaim ------------------------------------------------------------

  /**
   * Reclaims the currently-selected snapshots via the injected reclaim
   * boundary. Deleted snapshots are removed from the list, the footprint (and
   * hence the storage bar and the Task Details changes chip) is replaced with
   * the server-recomputed footprint, and rejected (pinned) ids are retained in
   * the list and surfaced via `lastRejected`.
   *
   * @returns The reclaim outcome, or `null` when there was nothing to reclaim.
   */
  async reclaimSelected(): Promise<ReclaimOutcome | null> {
    if (this._selected.size === 0 || this._reclaiming) return null;

    const ids = [...this._selected];
    this._reclaiming = true;
    try {
      const response = await this._reclaim(ids);
      const deleted = new Set(response.deleted);
      this._snapshots = this._snapshots.filter(s => !deleted.has(s.id));
      this._footprint = response.footprint;
      this._lastRejected = response.rejected;
      // Drop deleted ids from the selection; keep any that were rejected so the
      // user still sees what could not be freed.
      for (const id of response.deleted) {
        this._selected.delete(id);
      }
      return {
        deleted: response.deleted,
        rejected: response.rejected,
        footprint: response.footprint,
      };
    } finally {
      this._reclaiming = false;
    }
  }
}
