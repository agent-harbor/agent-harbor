/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SnapshotBrowser component.
 *
 * Displays AgentHarborFS snapshot timeline with provider status, branching
 * visualization, and branch management panel. Shows chronological
 * snapshot history with connecting lines and branch point indicators.
 *
 * **Architecture Pattern**: Pure view component following MVVM. All business
 * logic lives in the ViewModel (snapshot-vm.ts). The component only handles
 * rendering and user interaction.
 */

import { createMemo, createSignal, For, Show } from 'solid-js';
import type {
  FsSnapshot,
  FsBranch,
  FsProviderStatus,
  FsSnapshotProvider,
  SessionFsSnapshot,
  SessionSnapshotFootprint,
} from '@agent-harbor/rest-client';

import {
  getProviderIcon,
  getProviderLabel,
  formatSnapshotSize,
  getSnapshotAge,
  buildSnapshotTree,
  calculateStorageUsage,
  type SnapshotTreeNode,
} from '../../viewmodel/snapshot-vm.js';
import {
  SnapshotBrowserStore,
  isSnapshotSelectable,
  snapshotFreeableBytes,
  type ReclaimFn,
} from '../../viewmodel/snapshot-browser-store.js';

// =============================================================================
// Props
// =============================================================================

export interface SnapshotBrowserProps {
  /** All snapshots in the session */
  snapshots: FsSnapshot[];
  /** All branches in the session */
  branches: FsBranch[];
  /** Provider status information */
  providerStatus: FsProviderStatus;
  /** ID of the currently active snapshot */
  currentSnapshotId?: string;
  /** Called when "Create Branch" is clicked on a snapshot */
  onCreateBranch?: (snapshotId: string, branchName: string) => void;
  /**
   * Render as a strictly read-only tree (Session-Sharing M16 shared viewer):
   * suppresses every mutating affordance — the per-snapshot "Create Branch"
   * button — while preserving the branch-point badge for context. The
   * reclamation surface is independently gated on its own callbacks/data.
   */
  readOnly?: boolean;

  // ---------------------------------------------------------------------------
  // Recorded-changes reclamation (Session-Analytics M4)
  // ---------------------------------------------------------------------------
  /**
   * The session's recorded changes (SA M2 `SessionFsSnapshot` shape, from
   * `GET /sessions/:id/fs-snapshots`). When provided, the browser renders the
   * multi-select + delete/reclaim management surface.
   */
  recordedChanges?: SessionFsSnapshot[];
  /** The session footprint backing the storage bar and the total-reclaimable display. */
  footprint?: SessionSnapshotFootprint;
  /** Provider total space in bytes for the used/total storage bar (optional). */
  totalSpaceBytes?: number;
  /**
   * Reclaim boundary — wraps `client.reclaimSessionFsSnapshots`. Required to
   * enable the "Delete Selected" action.
   */
  onReclaim?: ReclaimFn;
  /**
   * Called after a reclaim with the server-recomputed footprint so the parent
   * (Task Details header) can update the "N changes recorded · S MB" chip live.
   */
  onFootprintChange?: (footprint: SessionSnapshotFootprint) => void;
}

// =============================================================================
// Constants
// =============================================================================

const PROVIDER_ICON_PATHS: Record<string, string> = {
  layers: 'M12 2 2 7l10 5 10-5-10-5ZM2 17l10 5 10-5M2 12l10 5 10-5',
  database:
    'M21 5c0 1.657-4.03 3-9 3S3 6.657 3 5m18 0c0-1.657-4.03-3-9-3S3 3.343 3 5m18 0v14c0 1.657-4.03 3-9 3s-9-1.343-9-3V5m18 7c0 1.657-4.03 3-9 3s-9-1.343-9-3',
  'hard-drive':
    'M22 12H2m20 0a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2m20 0a2 2 0 0 0-2-2H4a2 2 0 0 0-2 2m2 2v4a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-4M6 16h.01M10 16h.01',
  'git-branch':
    'M6 3v12m0 0a3 3 0 1 0 3 3M6 15a3 3 0 0 1 3-3h6a3 3 0 0 0 3-3V3m0 0a3 3 0 1 0 0 6 3 3 0 0 0 0-6Z',
  copy: 'M16 3H4v13m4-9h12v13H8V7Z',
  files: 'M15 2H6v7m4-5h11v16H10V4Zm-4 9h6m-6 3h6m-6 3h4',
};

// =============================================================================
// Component
// =============================================================================

export const SnapshotBrowser = (props: SnapshotBrowserProps) => {
  const [branchDialogSnapshotId, setBranchDialogSnapshotId] = createSignal<string | null>(null);
  const [newBranchName, setNewBranchName] = createSignal('');
  const [showBranches, setShowBranches] = createSignal(true);

  const tree = () => buildSnapshotTree(props.snapshots);
  const storageUsage = () => calculateStorageUsage(props.providerStatus);

  const providerIconName = () =>
    getProviderIcon(props.providerStatus.provider as FsSnapshotProvider);
  const providerIconPath = () =>
    PROVIDER_ICON_PATHS[providerIconName()] ?? PROVIDER_ICON_PATHS['layers'];

  const handleCreateBranch = () => {
    const snapId = branchDialogSnapshotId();
    if (snapId && newBranchName().trim()) {
      props.onCreateBranch?.(snapId, newBranchName().trim());
      setBranchDialogSnapshotId(null);
      setNewBranchName('');
    }
  };

  // ---------------------------------------------------------------------------
  // Recorded-changes reclamation (SA M4)
  //
  // The store owns the multi-select + reclaim logic; the component mirrors its
  // state through a `tick` signal bumped after every mutation so Solid
  // re-derives the rendered rows, footer, and storage bar.
  // ---------------------------------------------------------------------------
  const [tick, setTick] = createSignal(0);
  const bump = () => setTick(t => t + 1);
  const [confirmingReclaim, setConfirmingReclaim] = createSignal(false);

  // Re-create the store when the recorded-changes data identity changes (e.g.
  // an external refetch). The store then owns the state until the next reset.
  const reclaimStore = createMemo<SnapshotBrowserStore | null>(() => {
    if (!props.recordedChanges || !props.footprint || !props.onReclaim) return null;
    return new SnapshotBrowserStore({
      // The reclaim boundary (`onReclaim`) already binds the session id; the
      // store's own id is only an identity tag here.
      sessionId: props.currentSnapshotId ?? 'session',
      snapshots: props.recordedChanges,
      footprint: props.footprint,
      reclaim: props.onReclaim,
      ...(props.totalSpaceBytes !== undefined ? { totalSpaceBytes: props.totalSpaceBytes } : {}),
    });
  });

  const reclaimBar = () => {
    tick();
    return reclaimStore()?.storageBar;
  };
  const reclaimSelectedCount = () => {
    tick();
    return reclaimStore()?.selectedCount ?? 0;
  };
  const reclaimBytesToFree = () => {
    tick();
    return reclaimStore()?.bytesToFree ?? 0;
  };
  const canReclaim = () => {
    tick();
    return reclaimStore()?.canReclaim ?? false;
  };
  const recordedRows = () => {
    tick();
    return reclaimStore()?.snapshots ?? [];
  };

  const handleReclaim = async () => {
    const store = reclaimStore();
    if (!store || !store.canReclaim) return;
    const outcome = await store.reclaimSelected();
    bump();
    setConfirmingReclaim(false);
    if (outcome) {
      props.onFootprintChange?.(outcome.footprint);
    }
  };

  const renderNode = (node: SnapshotTreeNode): any => {
    const isCurrent = node.snapshot.id === props.currentSnapshotId;

    return (
      <div class="relative">
        <div class="flex items-start gap-3" style={{ 'padding-left': `${node.depth * 24}px` }}>
          {/* Timeline connector */}
          <div class="relative flex flex-col items-center">
            <div
              class={`h-3 w-3 rounded-full border-2 shrink-0 mt-1 ${
                isCurrent
                  ? 'border-brand-primary bg-brand-primary'
                  : node.snapshot.isBranchPoint
                    ? 'border-amber-400 bg-amber-400/20'
                    : 'border-bdr-subtle bg-surface-card'
              }`}
            />
            <Show when={node.children.length > 0}>
              <div class="w-px flex-1 bg-subtle min-h-[16px]" />
            </Show>
          </div>

          {/* Snapshot content */}
          <div
            class={`flex-1 rounded-lg border p-3 mb-2 ${
              isCurrent
                ? 'border-brand-primary/40 bg-brand-primary/5'
                : 'border-bdr-subtle bg-surface-card'
            }`}
          >
            <div class="flex items-center justify-between">
              <div class="flex items-center gap-2">
                <span class="font-medium text-heading text-sm">{node.snapshot.label}</span>
                <Show when={node.snapshot.isBranchPoint}>
                  <span class="inline-flex items-center rounded-full bg-amber-500/10 border border-amber-500/20 px-1.5 py-0.5 text-[10px] font-medium text-amber-400">
                    Branch Point
                  </span>
                </Show>
                <Show when={isCurrent}>
                  <span class="inline-flex items-center rounded-full bg-brand-primary/10 border border-brand-primary/20 px-1.5 py-0.5 text-[10px] font-medium text-brand-primary">
                    Current
                  </span>
                </Show>
              </div>
              <div class="flex items-center gap-2">
                <span class="text-xs text-muted">{getSnapshotAge(node.snapshot.createdAt)}</span>
                <Show when={node.snapshot.size !== undefined}>
                  <span class="text-xs text-muted opacity-60">
                    {formatSnapshotSize(node.snapshot.size)}
                  </span>
                </Show>
                <Show when={node.snapshot.isBranchPoint && !props.readOnly}>
                  <button
                    type="button"
                    class="rounded px-2 py-0.5 text-xs text-brand-primary transition-colors hover:bg-brand-primary/10"
                    onClick={() => {
                      setBranchDialogSnapshotId(node.snapshot.id);
                      setNewBranchName('');
                    }}
                  >
                    Create Branch
                  </button>
                </Show>
              </div>
            </div>
          </div>
        </div>

        {/* Children */}
        <For each={node.children}>{child => renderNode(child)}</For>
      </div>
    );
  };

  return (
    <div class="space-y-4">
      {/* Provider Status Bar */}
      <div class="flex items-center justify-between rounded-lg border border-bdr-subtle bg-surface-card p-3">
        <div class="flex items-center gap-3">
          <svg
            class="h-5 w-5 text-muted shrink-0"
            fill="none"
            viewBox="0 0 24 24"
            stroke="currentColor"
            stroke-width="1.5"
          >
            <path stroke-linecap="round" stroke-linejoin="round" d={providerIconPath()} />
          </svg>
          <div>
            <span class="text-sm font-medium text-heading">
              {getProviderLabel(props.providerStatus.provider as FsSnapshotProvider)}
            </span>
            <span class="ml-2 text-xs text-muted">
              {props.providerStatus.snapshotCount} snapshot
              {props.providerStatus.snapshotCount !== 1 ? 's' : ''}
            </span>
          </div>
          {/* Availability dot */}
          <span
            class={`h-2 w-2 rounded-full ${
              props.providerStatus.available ? 'bg-green-400' : 'bg-red-400'
            }`}
          />
        </div>

        {/* Storage usage bar */}
        <Show when={props.providerStatus.totalSpace && props.providerStatus.usedSpace}>
          <div class="flex items-center gap-3 min-w-[200px]">
            <div class="flex-1 h-2 rounded-full bg-surface-hover overflow-hidden">
              <div
                class={`h-full rounded-full transition-all ${
                  storageUsage().percent > 90
                    ? 'bg-red-400'
                    : storageUsage().percent > 70
                      ? 'bg-amber-400'
                      : 'bg-brand-primary'
                }`}
                style={{ width: `${storageUsage().percent}%` }}
              />
            </div>
            <span class="text-xs text-muted whitespace-nowrap">{storageUsage().label}</span>
          </div>
        </Show>
      </div>

      {/* Recorded-changes reclamation surface (SA M4). Rendered only when the
          session's recorded changes + footprint + reclaim boundary are wired. */}
      <Show when={reclaimStore()}>
        <div
          class="rounded-lg border border-bdr-subtle bg-surface-card"
          data-testid="snapshot-reclamation"
        >
          {/* Footprint / storage summary bar */}
          <div class="flex flex-wrap items-center justify-between gap-3 border-b border-bdr-subtle p-3">
            <div class="text-sm text-heading">
              <span class="font-medium" data-testid="reclamation-count">
                {reclaimBar()!.snapshotCount} recorded change
                {reclaimBar()!.snapshotCount !== 1 ? 's' : ''}
              </span>
              <span class="ml-2 text-xs text-muted" data-testid="reclamation-footprint">
                {reclaimBar()!.nominalLabel}
              </span>
            </div>
            <div class="flex items-center gap-3">
              <Show
                when={reclaimBar()!.reclaimableReportable}
                fallback={
                  <span class="text-xs text-muted" data-testid="reclamation-reclaimable">
                    reclaimable: not reported
                  </span>
                }
              >
                <span class="text-xs text-muted" data-testid="reclamation-reclaimable">
                  {reclaimBar()!.reclaimableLabel} reclaimable
                </span>
              </Show>
              <Show when={reclaimBar()!.usageLabel}>
                <div class="flex items-center gap-2 min-w-[160px]">
                  <div class="flex-1 h-2 rounded-full bg-surface-hover overflow-hidden">
                    <div
                      class={`h-full rounded-full transition-all ${
                        reclaimBar()!.percent > 90
                          ? 'bg-red-400'
                          : reclaimBar()!.percent > 70
                            ? 'bg-amber-400'
                            : 'bg-brand-primary'
                      }`}
                      style={{ width: `${reclaimBar()!.percent}%` }}
                      data-testid="reclamation-storage-bar"
                    />
                  </div>
                  <span class="text-xs text-muted whitespace-nowrap">
                    {reclaimBar()!.usageLabel}
                  </span>
                </div>
              </Show>
            </div>
          </div>

          {/* Recorded-change rows with multi-select */}
          <div class="divide-y divide-bdr-subtle">
            <For each={recordedRows()}>
              {change => {
                const store = () => reclaimStore()!;
                const selectable = () => isSnapshotSelectable(change);
                const checked = () => {
                  tick();
                  return store().isSelected(change.id);
                };
                return (
                  <div
                    class={`flex items-center gap-3 p-3 ${selectable() ? '' : 'opacity-50'}`}
                    data-testid="reclamation-row"
                    data-snapshot-id={change.id}
                    data-pinned={change.pinned ? 'true' : 'false'}
                  >
                    <input
                      type="checkbox"
                      class="h-4 w-4 shrink-0 accent-brand-primary"
                      checked={checked()}
                      disabled={!selectable()}
                      aria-label={`Select ${change.label}`}
                      data-testid="reclamation-checkbox"
                      onChange={() => {
                        store().toggle(change.id);
                        bump();
                      }}
                    />
                    <div class="min-w-0 flex-1">
                      <div class="flex items-center gap-2">
                        <span class="truncate text-sm text-heading">{change.label}</span>
                        <Show when={change.pinned}>
                          <span
                            class="inline-flex items-center rounded-full border border-amber-500/20 bg-amber-500/10 px-1.5 py-0.5 text-[10px] font-medium text-amber-400"
                            data-testid="reclamation-pinned-badge"
                            title={change.pinnedReason ?? 'pinned'}
                          >
                            Pinned
                          </span>
                        </Show>
                      </div>
                      <div class="text-xs text-muted">
                        {getSnapshotAge(change.snapshot.createdAt)}
                      </div>
                    </div>
                    <div class="shrink-0 text-right">
                      <div class="text-xs text-muted">
                        {formatSnapshotSize(change.nominalBytes)}
                      </div>
                      <div
                        class="text-[11px] text-brand-primary"
                        data-testid="reclamation-row-reclaimable"
                      >
                        {formatSnapshotSize(snapshotFreeableBytes(change))} reclaimable
                      </div>
                    </div>
                  </div>
                );
              }}
            </For>
          </div>

          {/* Footer: selection summary + Delete Selected */}
          <div class="flex flex-wrap items-center justify-between gap-3 border-t border-bdr-subtle p-3">
            <div class="text-xs text-muted" data-testid="reclamation-selection-summary">
              {reclaimSelectedCount()} selected · {formatSnapshotSize(reclaimBytesToFree())} to free
            </div>
            <div class="flex items-center gap-2">
              <Show when={reclaimStore()!.lastRejected.length > 0}>
                <span class="text-[11px] text-amber-400" data-testid="reclamation-rejected">
                  {reclaimStore()!.lastRejected.length} pinned skipped
                </span>
              </Show>
              <button
                type="button"
                class="rounded-lg bg-red-500/90 px-3 py-1.5 text-xs font-medium text-white transition-colors hover:bg-red-500 disabled:cursor-not-allowed disabled:opacity-40"
                disabled={!canReclaim()}
                data-testid="reclamation-delete-selected"
                onClick={() => setConfirmingReclaim(true)}
              >
                Delete Selected
              </button>
            </div>
          </div>
        </div>
      </Show>

      {/* Reclaim confirmation dialog */}
      <Show when={confirmingReclaim() && reclaimStore()}>
        <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/50">
          <div class="w-96 rounded-xl border border-bdr-subtle bg-surface-page p-6 shadow-xl">
            <h4 class="mb-2 text-sm font-semibold text-heading">Delete recorded changes?</h4>
            <p class="mb-4 text-xs text-muted">
              This permanently deletes {reclaimStore()!.selectedCount} recorded change
              {reclaimStore()!.selectedCount !== 1 ? 's' : ''} and frees{' '}
              {formatSnapshotSize(reclaimStore()!.bytesToFree)}. Pinned changes are skipped. This
              cannot be undone.
            </p>
            <div class="flex justify-end gap-2">
              <button
                type="button"
                class="rounded-lg px-3 py-1.5 text-xs text-secondary transition-colors hover:text-heading"
                onClick={() => setConfirmingReclaim(false)}
              >
                Cancel
              </button>
              <button
                type="button"
                class="rounded-lg bg-red-500/90 px-3 py-1.5 text-xs font-medium text-white transition-colors hover:bg-red-500"
                data-testid="reclamation-confirm-delete"
                onClick={() => void handleReclaim()}
              >
                Delete
              </button>
            </div>
          </div>
        </div>
      </Show>

      <div class="flex gap-4">
        {/* Snapshot Timeline */}
        <div class="flex-1 min-w-0">
          <Show
            when={props.snapshots.length > 0}
            fallback={
              <div class="rounded-lg border border-bdr-subtle bg-surface-card px-4 py-12 text-center">
                <svg
                  class="mx-auto mb-3 h-10 w-10 text-muted opacity-30"
                  fill="none"
                  viewBox="0 0 24 24"
                  stroke="currentColor"
                  stroke-width="1.5"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    d="M12 2 2 7l10 5 10-5-10-5ZM2 17l10 5 10-5M2 12l10 5 10-5"
                  />
                </svg>
                <p class="text-sm text-muted">No snapshots available for this session.</p>
              </div>
            }
          >
            <div class="space-y-0">
              <For each={tree()}>{node => renderNode(node)}</For>
            </div>
          </Show>
        </div>

        {/* Branches Panel */}
        <Show when={props.branches.length > 0}>
          <div class="w-64 shrink-0">
            <button
              type="button"
              class="flex w-full items-center justify-between rounded-t-lg border border-bdr-subtle bg-surface-card/50 px-3 py-2 text-xs font-medium uppercase tracking-wider text-muted hover:bg-surface-hover/30 transition-colors"
              onClick={() => setShowBranches(!showBranches())}
            >
              <span>Branches ({props.branches.length})</span>
              <svg
                class={`h-3.5 w-3.5 transition-transform ${showBranches() ? 'rotate-180' : ''}`}
                fill="none"
                viewBox="0 0 24 24"
                stroke="currentColor"
                stroke-width="2"
              >
                <path stroke-linecap="round" stroke-linejoin="round" d="m19 9-7 7-7-7" />
              </svg>
            </button>

            <Show when={showBranches()}>
              <div class="rounded-b-lg border border-t-0 border-bdr-subtle overflow-hidden">
                <For each={props.branches}>
                  {branch => (
                    <div class="border-b border-bdr-subtle last:border-b-0 bg-surface-card p-3 hover:bg-surface-hover/30 transition-colors">
                      <div class="flex items-center gap-2 mb-1">
                        <svg
                          class="h-3.5 w-3.5 text-muted shrink-0"
                          fill="none"
                          viewBox="0 0 24 24"
                          stroke="currentColor"
                          stroke-width="2"
                        >
                          <path
                            stroke-linecap="round"
                            stroke-linejoin="round"
                            d={PROVIDER_ICON_PATHS['git-branch']}
                          />
                        </svg>
                        <span class="font-medium text-heading text-sm truncate">{branch.name}</span>
                      </div>
                      <div class="text-xs text-muted space-y-0.5 ml-5.5">
                        <div>
                          {branch.snapshotCount} snapshot{branch.snapshotCount !== 1 ? 's' : ''}
                        </div>
                        <div>{getSnapshotAge(branch.createdAt)}</div>
                      </div>
                    </div>
                  )}
                </For>
              </div>
            </Show>
          </div>
        </Show>
      </div>

      {/* Create Branch Dialog */}
      <Show when={branchDialogSnapshotId()}>
        <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/50">
          <div class="rounded-xl border border-bdr-subtle bg-surface-page p-6 shadow-xl w-96">
            <h4 class="text-sm font-semibold text-heading mb-4">Create Branch</h4>
            <div>
              <label class="mb-1 block text-xs font-medium text-muted">Branch Name</label>
              <input
                type="text"
                class="w-full rounded-lg border border-bdr-subtle bg-surface-card px-3 py-1.5 text-sm text-heading placeholder:text-muted focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                placeholder="e.g., experiment/alt-auth"
                value={newBranchName()}
                onInput={e => setNewBranchName(e.currentTarget.value)}
                autofocus
              />
            </div>
            <div class="flex justify-end gap-2 mt-4">
              <button
                type="button"
                class="rounded-lg px-3 py-1.5 text-xs text-secondary hover:text-heading transition-colors"
                onClick={() => setBranchDialogSnapshotId(null)}
              >
                Cancel
              </button>
              <button
                type="button"
                class="rounded-lg bg-brand-primary px-3 py-1.5 text-xs font-medium text-black transition-colors hover:bg-brand-primary/90"
                onClick={handleCreateBranch}
              >
                Create
              </button>
            </div>
          </div>
        </div>
      </Show>
    </div>
  );
};
