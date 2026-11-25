/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FeatureCatalog — Scalable feature dependency visualization.
 *
 * - Topologically sorted list with inline priority scrubbing
 * - Click-drag priority badges (like Figma numeric value scrub)
 * - Draggable divider between table and detail sidebar
 * - Deferred sorting: "Sort now" button re-applies topological order
 */

import { createSignal, For, Show, type JSX } from 'solid-js';
import { STATUS_DOT_CLASS } from '../common/status-tone.js';
import {
  buildDSM,
  computeFeatureCatalogStats,
  COARSE_PRIORITIES,
  FINE_PRIORITIES,
  type FeatureEntry,
  type FeaturePriority,
  type FeatureStatus,
  type FeatureComplexity,
} from '../../viewmodel/feature-catalog-vm.js';

// =============================================================================
// Props
// =============================================================================

export interface FeatureCatalogProps {
  features: FeatureEntry[];
  onPriorityChange?: (featureId: string, priority: FeaturePriority) => void;
  onFeatureClick?: (featureId: string) => void;
  onClose?: () => void;
}

// =============================================================================
// Constants
// =============================================================================

/** A feature's dot, in the shared status tones (common/status-tone). */
const STATUS_DOT: Record<FeatureStatus, string> = {
  proposed: STATUS_DOT_CLASS.neutral,
  approved: STATUS_DOT_CLASS.queued,
  in_progress: `${STATUS_DOT_CLASS.active} animate-pulse`,
  completed: STATUS_DOT_CLASS.success,
  deferred: STATUS_DOT_CLASS.skipped,
};

function priorityColor(p: FeaturePriority): string {
  const n = parseInt(p.slice(1), 10);
  if (n <= 2) return 'text-status-error bg-status-error/20';
  if (n <= 4) return 'text-status-warning-text bg-status-warning/15';
  if (n <= 6) return 'text-status-waiting-text bg-status-waiting/10';
  if (n <= 8) return 'text-secondary bg-surface-hover';
  return 'text-muted bg-surface-hover/50';
}

const COMPLEXITY_LABEL: Record<FeatureComplexity, { text: string; cls: string }> = {
  trivial: { text: 'T', cls: 'text-status-success' },
  low: { text: 'L', cls: 'text-status-success' },
  medium: { text: 'M', cls: 'text-status-waiting-text' },
  high: { text: 'H', cls: 'text-status-warning-text' },
  very_high: { text: 'XH', cls: 'text-status-error' },
};

const ROW_HEIGHT = 26;
const MIN_SIDEBAR_WIDTH = 200;
const MAX_SIDEBAR_WIDTH = 500;
const DEFAULT_SIDEBAR_WIDTH = 300;

// =============================================================================
// Priority Scrub Hook
// =============================================================================

function usePriorityScrub(
  onPriorityChange: ((id: string, p: FeaturePriority) => void) | undefined,
  fine: () => boolean,
) {
  const [scrubbing, setScrubbing] = createSignal<{
    featureId: string;
    startX: number;
    startPriority: number;
  } | null>(null);
  const [scrubPreview, setScrubPreview] = createSignal<FeaturePriority | null>(null);

  const scale = () => (fine() ? FINE_PRIORITIES : COARSE_PRIORITIES);

  function onPointerDown(featureId: string, currentPriority: FeaturePriority, e: PointerEvent) {
    e.preventDefault();
    e.stopPropagation();
    const startP = parseInt(currentPriority.slice(1), 10);
    setScrubbing({ featureId, startX: e.clientY, startPriority: startP });
    setScrubPreview(null);
    (e.target as HTMLElement).setPointerCapture(e.pointerId);
  }

  function onPointerMove(e: PointerEvent) {
    const s = scrubbing();
    if (!s) return;
    const dy = e.clientY - s.startX; // startX stores startY
    const steps = Math.round(dy / 12); // 12px per step
    const sc = scale();
    const currentIdx = sc.findIndex(p => parseInt(p.slice(1), 10) === s.startPriority);
    const newIdx = Math.max(0, Math.min(sc.length - 1, currentIdx + steps)); // down = lower priority
    setScrubPreview(sc[newIdx]!);
  }

  function onPointerUp(_e: PointerEvent) {
    const s = scrubbing();
    const preview = scrubPreview();
    if (s && preview) {
      onPriorityChange?.(s.featureId, preview);
    }
    setScrubbing(null);
    setScrubPreview(null);
  }

  return { scrubbing, scrubPreview, onPointerDown, onPointerMove, onPointerUp };
}

// =============================================================================
// Component
// =============================================================================

export function FeatureCatalog(props: FeatureCatalogProps): JSX.Element {
  const [selectedId, setSelectedId] = createSignal<string | null>(null);
  const [filter, setFilter] = createSignal('');
  const [finePriority, setFinePriority] = createSignal(false);
  const [sidebarWidth, setSidebarWidth] = createSignal(DEFAULT_SIDEBAR_WIDTH);
  const [isDraggingDivider, setIsDraggingDivider] = createSignal(false);
  // Sorted features: only re-sorts on explicit "Sort now" or initial load
  const [sortedFeatures, setSortedFeatures] = createSignal<FeatureEntry[]>(
    buildDSM(props.features).features,
  );
  const [needsSort, setNeedsSort] = createSignal(false);

  const stats = () => computeFeatureCatalogStats(props.features);
  const priorityScrub = usePriorityScrub((id, p) => {
    props.onPriorityChange?.(id, p);
    setNeedsSort(true);
  }, finePriority);

  // Reverse dependency map
  const reverseDeps = () => {
    const map = new Map<string, string[]>();
    for (const f of props.features) {
      for (const depId of f.dependsOn) {
        const list = map.get(depId) ?? [];
        list.push(f.id);
        map.set(depId, list);
      }
    }
    return map;
  };

  // Filtered features (from the stable sorted list, with live priority data)
  const displayFeatures = () => {
    // Merge live priority/status data into the sorted order
    const liveMap = new Map(props.features.map(f => [f.id, f]));
    const sorted = sortedFeatures()
      .map(f => liveMap.get(f.id) ?? f)
      .filter(f => {
        const q = filter().toLowerCase();
        if (!q) return true;
        return f.name.toLowerCase().includes(q) || f.id.toLowerCase().includes(q);
      });
    return sorted;
  };

  function sortNow() {
    setSortedFeatures(buildDSM(props.features).features);
    setNeedsSort(false);
  }

  // Highlight state
  const highlightDeps = () => {
    const sel = selectedId();
    if (!sel) return new Set<string>();
    const f = props.features.find(x => x.id === sel);
    return new Set(f?.dependsOn ?? []);
  };
  const highlightDependents = () => {
    const sel = selectedId();
    if (!sel) return new Set<string>();
    return new Set(reverseDeps().get(sel) ?? []);
  };
  const selectedFeature = () => props.features.find(f => f.id === selectedId());

  // Divider drag handling
  function onDividerPointerDown(e: PointerEvent) {
    e.preventDefault();
    setIsDraggingDivider(true);
    (e.target as HTMLElement).setPointerCapture(e.pointerId);
  }
  function onDividerPointerMove(e: PointerEvent) {
    if (!isDraggingDivider()) return;
    const container = (e.target as HTMLElement).closest('[data-testid="feature-catalog"]');
    if (!container) return;
    const rect = container.getBoundingClientRect();
    const newWidth = Math.max(
      MIN_SIDEBAR_WIDTH,
      Math.min(MAX_SIDEBAR_WIDTH, rect.right - e.clientX),
    );
    setSidebarWidth(newWidth);
  }
  function onDividerPointerUp() {
    setIsDraggingDivider(false);
  }

  // Global pointer events for scrubbing
  function onGlobalPointerMove(e: PointerEvent) {
    priorityScrub.onPointerMove(e);
    onDividerPointerMove(e);
  }
  function onGlobalPointerUp(e: PointerEvent) {
    priorityScrub.onPointerUp(e);
    onDividerPointerUp();
  }

  return (
    <div
      class="relative bg-surface-page border border-bdr rounded-lg overflow-hidden flex flex-col"
      style={{ 'max-height': '85vh', 'min-height': '200px' }}
      data-testid="feature-catalog"
      onPointerMove={onGlobalPointerMove}
      onPointerUp={onGlobalPointerUp}
    >
      {/* Header */}
      <div class="flex items-center justify-between px-3 py-1.5 border-b border-bdr flex-shrink-0">
        <div class="flex items-center gap-3">
          <span class="text-[10px] font-bold uppercase tracking-wider text-muted">
            Feature Catalog
          </span>
          <span class="text-[10px] text-muted font-mono">
            {stats().total} features · {stats().dependencyCount} deps · {stats().completionPercent}%
          </span>
          <Show when={stats().highPriorityCount > 0}>
            <span class="text-[8px] px-1 rounded bg-status-error/20 text-status-error">
              {stats().highPriorityCount} high-pri
            </span>
          </Show>
        </div>

        <div class="flex items-center gap-2">
          {/* Sort now button */}
          <button
            onClick={() => sortNow()}
            class={`text-[8px] px-1.5 py-0.5 rounded border cursor-pointer transition-colors ${
              needsSort()
                ? 'border-brand-primary/30 text-brand bg-brand-primary/10'
                : 'border-bdr text-muted hover:text-primary'
            }`}
            title="Re-sort features by priority and dependencies"
          >
            {needsSort() ? '↕ Sort now' : '↕ Sort'}
          </button>
          {/* Priority precision toggle */}
          <button
            onClick={() => setFinePriority(v => !v)}
            class={`text-[8px] px-1.5 py-0.5 rounded border cursor-pointer transition-colors ${
              finePriority()
                ? 'border-brand-primary/30 text-brand bg-brand-primary/10'
                : 'border-bdr text-muted hover:text-primary'
            }`}
            title={
              finePriority() ? 'Priority: P1-P10 (fine)' : 'Priority: P1,P3,P5,P7,P10 (coarse)'
            }
          >
            {finePriority() ? 'P1-P10' : 'P1-P5'}
          </button>
          {/* Filter */}
          <input
            type="text"
            placeholder="Filter..."
            value={filter()}
            onInput={e => setFilter(e.currentTarget.value)}
            class="text-[10px] bg-transparent border border-bdr rounded px-2 py-0.5 text-primary placeholder-muted w-28 outline-none focus:border-brand-primary/30"
          />
          <Show when={props.onClose}>
            <button
              onClick={() => props.onClose?.()}
              class="text-muted hover:text-primary text-xs cursor-pointer px-1 rounded hover:bg-surface-hover transition-colors"
            >
              ✕
            </button>
          </Show>
        </div>
      </div>

      <div class="flex flex-1 overflow-hidden">
        {/* Feature list */}
        <div class="flex-1 overflow-y-auto min-w-0">
          {/* Column headers */}
          <div
            class="flex items-center px-3 text-[8px] font-bold uppercase tracking-wider text-muted border-b border-bdr-subtle sticky top-0 bg-surface-page z-10"
            style={{ height: `${ROW_HEIGHT}px` }}
          >
            <span class="w-4" />
            <span class="w-9">Pri</span>
            <span class="flex-1">Feature</span>
            <span class="w-6 text-center">C</span>
            <span class="w-6 text-center">↑</span>
            <span class="w-6 text-center">↓</span>
          </div>

          <For each={displayFeatures()}>
            {feature => {
              const isSelected = () => selectedId() === feature.id;
              const isDep = () => highlightDeps().has(feature.id);
              const isDependent = () => highlightDependents().has(feature.id);
              const depCount = () => feature.dependsOn.length;
              const revDepCount = () => (reverseDeps().get(feature.id) ?? []).length;
              const cplx = () => COMPLEXITY_LABEL[feature.complexity];
              const scrubPreview = () => {
                const s = priorityScrub.scrubbing();
                if (s && s.featureId === feature.id) return priorityScrub.scrubPreview();
                return null;
              };
              const displayPriority = () => scrubPreview() ?? feature.priority;

              return (
                <button
                  onClick={() => {
                    setSelectedId(feature.id === selectedId() ? null : feature.id);
                    props.onFeatureClick?.(feature.id);
                  }}
                  class={`
                    flex items-center w-full text-left px-3 font-mono
                    transition-colors cursor-pointer border-b border-bdr-subtle
                    ${isSelected() ? 'bg-brand-primary/10 text-brand' : ''}
                    ${isDep() ? 'bg-[var(--lane-5)]/8 text-[var(--lane-5)]' : ''}
                    ${isDependent() ? 'bg-[var(--lane-4)]/8 text-[var(--lane-4)]' : ''}
                    ${!isSelected() && !isDep() && !isDependent() ? 'text-secondary hover:bg-surface-hover/30' : ''}
                    ${feature.status === 'deferred' ? 'opacity-40' : ''}
                  `}
                  style={{ height: `${ROW_HEIGHT}px` }}
                  title={feature.description}
                >
                  {/* Status dot */}
                  <span
                    class={`w-1.5 h-1.5 rounded-full flex-shrink-0 mr-1.5 ${STATUS_DOT[feature.status]}`}
                  />

                  {/* Priority — click-and-drag to scrub */}
                  <span
                    class={`text-[8px] font-bold px-1 rounded w-7 text-center inline-block select-none ${priorityColor(displayPriority())} ${
                      scrubPreview() ? 'ring-1 ring-brand-primary/50' : ''
                    }`}
                    style={{ cursor: 'grab' }}
                    onPointerDown={e =>
                      priorityScrub.onPointerDown(feature.id, feature.priority, e)
                    }
                    title={`Priority: ${displayPriority()} (drag up/down to change)`}
                  >
                    {displayPriority()}
                  </span>

                  {/* Name */}
                  <span class="text-[10px] truncate flex-1 min-w-0 ml-1">{feature.name}</span>

                  {/* Complexity */}
                  <span class={`text-[8px] font-bold w-6 text-center flex-shrink-0 ${cplx().cls}`}>
                    {cplx().text}
                  </span>

                  {/* Dep counts */}
                  <span
                    class={`text-[9px] w-6 text-center flex-shrink-0 ${depCount() > 0 ? 'text-[var(--lane-5)]' : 'text-muted'}`}
                  >
                    {depCount() > 0 ? depCount() : '·'}
                  </span>
                  <span
                    class={`text-[9px] w-6 text-center flex-shrink-0 ${revDepCount() > 0 ? 'text-[var(--lane-4)]' : 'text-muted'}`}
                  >
                    {revDepCount() > 0 ? revDepCount() : '·'}
                  </span>
                </button>
              );
            }}
          </For>
        </div>

        {/* Draggable divider + Detail sidebar */}
        <Show when={selectedFeature()}>
          {/* Divider handle */}
          <div
            class={`w-1 flex-shrink-0 cursor-col-resize hover:bg-brand-primary/20 transition-colors ${
              isDraggingDivider() ? 'bg-brand-primary/30' : 'bg-bdr'
            }`}
            onPointerDown={onDividerPointerDown}
            title="Drag to resize"
          />

          {/* Detail panel */}
          <div
            class="flex-shrink-0 p-3 overflow-y-auto bg-surface-overlay/20"
            style={{ width: `${sidebarWidth()}px` }}
          >
            {(() => {
              const f = selectedFeature()!;
              return (
                <div class="space-y-3">
                  <div class="flex items-center gap-2">
                    <span class={`w-2 h-2 rounded-full ${STATUS_DOT[f.status]}`} />
                    <span class="text-xs font-medium text-primary">{f.name}</span>
                  </div>

                  <p class="text-[10px] text-secondary leading-relaxed">{f.description}</p>

                  <div class="grid grid-cols-2 gap-1 text-[9px]">
                    <span class="text-muted">Priority:</span>
                    <span class={priorityColor(f.priority).split(' ')[0]}>{f.priority}</span>
                    <span class="text-muted">Complexity:</span>
                    <span class={COMPLEXITY_LABEL[f.complexity].cls}>
                      {f.complexity.replace('_', ' ')}
                    </span>
                    <span class="text-muted">Status:</span>
                    <span class="text-primary">{f.status.replace('_', ' ')}</span>
                    <Show when={f.milestone}>
                      <span class="text-muted">Milestone:</span>
                      <span class="text-primary">{f.milestone}</span>
                    </Show>
                  </div>

                  <Show when={f.dependsOn.length > 0}>
                    <div class="text-[9px]">
                      <span class="text-[var(--lane-5)] font-bold">
                        Depends on ({f.dependsOn.length}):
                      </span>
                      <div class="mt-1 space-y-0.5">
                        <For each={f.dependsOn}>
                          {depId => {
                            const dep = props.features.find(x => x.id === depId);
                            return (
                              <button
                                class="block text-[var(--lane-5)] hover:text-primary cursor-pointer text-left"
                                onClick={e => {
                                  e.stopPropagation();
                                  setSelectedId(depId);
                                }}
                              >
                                ↑ {dep?.name ?? depId}
                              </button>
                            );
                          }}
                        </For>
                      </div>
                    </div>
                  </Show>

                  <Show when={(reverseDeps().get(f.id) ?? []).length > 0}>
                    <div class="text-[9px]">
                      <span class="text-[var(--lane-4)] font-bold">
                        Depended on by ({(reverseDeps().get(f.id) ?? []).length}):
                      </span>
                      <div class="mt-1 space-y-0.5">
                        <For each={reverseDeps().get(f.id) ?? []}>
                          {revId => {
                            const rev = props.features.find(x => x.id === revId);
                            return (
                              <button
                                class="block text-[var(--lane-4)] hover:text-primary cursor-pointer text-left"
                                onClick={e => {
                                  e.stopPropagation();
                                  setSelectedId(revId);
                                }}
                              >
                                ↓ {rev?.name ?? revId}
                              </button>
                            );
                          }}
                        </For>
                      </div>
                    </div>
                  </Show>

                  <Show when={f.acceptanceCriteria && f.acceptanceCriteria.length > 0}>
                    <div class="text-[9px]">
                      <span class="text-muted font-bold">Acceptance criteria:</span>
                      <ul class="mt-1 space-y-0.5 text-secondary">
                        <For each={f.acceptanceCriteria}>
                          {criterion => (
                            <li class="flex gap-1">
                              <span class="text-muted flex-shrink-0">○</span>
                              <span>{criterion}</span>
                            </li>
                          )}
                        </For>
                      </ul>
                    </div>
                  </Show>
                </div>
              );
            })()}
          </div>
        </Show>
      </div>

      <Show when={props.features.length === 0}>
        <div class="flex items-center justify-center py-8 text-sm text-muted">
          No features discovered yet. Research phase in progress...
        </div>
      </Show>
    </div>
  );
}

export default FeatureCatalog;
