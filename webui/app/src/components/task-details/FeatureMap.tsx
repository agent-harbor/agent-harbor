/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FeatureMap — Scalable feature dependency visualization.
 *
 * Displays features as a compact list with inline dependency indicators.
 * Scales to hundreds of features. Each feature row shows:
 * - Status dot, priority badge, name, complexity
 * - Dependency count (click to expand and see deps)
 * - Reverse dependency count (how many features depend on this)
 *
 * When a feature is selected, a detail panel shows full info and
 * highlights its dependencies and dependents in the list.
 *
 * The list is topologically sorted so dependencies always appear
 * above their dependents.
 */

import { createSignal, For, Show, type JSX } from 'solid-js';
import {
  buildDSM,
  computeFeatureMapStats,
  COARSE_PRIORITIES,
  FINE_PRIORITIES,
  type FeatureEntry,
  type FeaturePriority,
  type FeatureStatus,
  type FeatureComplexity,
} from '~/viewmodel/feature-map-vm';

// =============================================================================
// Props
// =============================================================================

export interface FeatureMapProps {
  features: FeatureEntry[];
  onPriorityChange?: (featureId: string, priority: FeaturePriority) => void;
  onFeatureClick?: (featureId: string) => void;
  onClose?: () => void;
}

// =============================================================================
// Constants
// =============================================================================

const STATUS_DOT: Record<FeatureStatus, string> = {
  proposed: 'bg-gray-500',
  approved: 'bg-blue-400',
  in_progress: 'bg-cyan-400 animate-pulse',
  completed: 'bg-green-400',
  deferred: 'bg-gray-600 opacity-50',
};

/** Priority color gradient: P1 (red/hot) → P10 (gray/cold) */
function priorityColor(p: FeaturePriority): string {
  const n = parseInt(p.slice(1), 10);
  if (n <= 2) return 'text-red-400 bg-red-500/20';
  if (n <= 4) return 'text-orange-400 bg-orange-500/15';
  if (n <= 6) return 'text-yellow-400 bg-yellow-500/10';
  if (n <= 8) return 'text-gray-400 bg-gray-500/10';
  return 'text-gray-500 bg-gray-700/10';
}

const COMPLEXITY_LABEL: Record<FeatureComplexity, { text: string; cls: string }> = {
  trivial: { text: 'T', cls: 'text-green-500' },
  low: { text: 'L', cls: 'text-green-400' },
  medium: { text: 'M', cls: 'text-yellow-400' },
  high: { text: 'H', cls: 'text-orange-400' },
  very_high: { text: 'XH', cls: 'text-red-400' },
};

const ROW_HEIGHT = 26;

// =============================================================================
// Component
// =============================================================================

export function FeatureMap(props: FeatureMapProps): JSX.Element {
  const [selectedId, setSelectedId] = createSignal<string | null>(null);
  const [filter, setFilter] = createSignal('');
  const [finePriority, setFinePriority] = createSignal(false);
  const [editingPriority, setEditingPriority] = createSignal<string | null>(null);

  const priorityScale = () => (finePriority() ? FINE_PRIORITIES : COARSE_PRIORITIES);

  const dsm = () => buildDSM(props.features);
  const stats = () => computeFeatureMapStats(props.features);

  // Build reverse dependency map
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

  // Filtered + sorted features
  const displayFeatures = () => {
    const sorted = dsm().features;
    const q = filter().toLowerCase();
    if (!q) return sorted;
    return sorted.filter(f => f.name.toLowerCase().includes(q) || f.id.toLowerCase().includes(q));
  };

  // Highlight state: which features are deps/dependents of selected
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

  return (
    <div
      class="relative bg-surface-page border border-default rounded-lg overflow-hidden flex flex-col"
      style={{ 'max-height': '85vh', 'min-height': '200px' }}
      data-testid="feature-map"
    >
      {/* Header */}
      <div class="flex items-center justify-between px-3 py-1.5 border-b border-white/[0.06] flex-shrink-0">
        <div class="flex items-center gap-3">
          <span class="text-[10px] font-bold uppercase tracking-wider text-muted">Feature Map</span>
          <span class="text-[10px] text-muted font-mono">
            {stats().total} features · {stats().dependencyCount} deps · {stats().completionPercent}%
          </span>
          <Show when={stats().highPriorityCount > 0}>
            <span class="text-[8px] px-1 rounded bg-red-500/20 text-red-400">
              {stats().highPriorityCount} high-pri
            </span>
          </Show>
        </div>

        <div class="flex items-center gap-2">
          {/* Priority precision toggle */}
          <button
            onClick={() => setFinePriority(v => !v)}
            class={`text-[8px] px-1.5 py-0.5 rounded border cursor-pointer transition-colors ${
              finePriority()
                ? 'border-cyan-500/30 text-cyan-400 bg-cyan-500/10'
                : 'border-white/[0.06] text-muted hover:text-primary'
            }`}
            title={
              finePriority() ? 'Priority: P1-P10 (fine)' : 'Priority: P1,P3,P5,P7,P10 (coarse)'
            }
          >
            {finePriority() ? 'P1-P10' : 'P1-P5'}
          </button>
          {/* Search/filter */}
          <input
            type="text"
            placeholder="Filter..."
            value={filter()}
            onInput={e => setFilter(e.currentTarget.value)}
            class="text-[10px] bg-transparent border border-white/[0.06] rounded px-2 py-0.5 text-primary placeholder-muted w-28 outline-none focus:border-cyan-500/30"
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
            class="flex items-center px-3 text-[8px] font-bold uppercase tracking-wider text-muted border-b border-white/[0.04] sticky top-0 bg-surface-page z-10"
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
              const priColor = () => priorityColor(feature.priority);
              const cplx = () => COMPLEXITY_LABEL[feature.complexity];
              const isEditingPri = () => editingPriority() === feature.id;

              return (
                <button
                  onClick={() => {
                    setSelectedId(feature.id === selectedId() ? null : feature.id);
                    props.onFeatureClick?.(feature.id);
                  }}
                  class={`
                    flex items-center w-full text-left px-3 font-mono
                    transition-colors cursor-pointer border-b border-white/[0.02]
                    ${isSelected() ? 'bg-cyan-500/10 text-cyan-300' : ''}
                    ${isDep() ? 'bg-blue-500/8 text-blue-300' : ''}
                    ${isDependent() ? 'bg-green-500/8 text-green-300' : ''}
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

                  {/* Priority — click to change */}
                  <div class="relative flex-shrink-0">
                    <span
                      class={`text-[8px] font-bold px-1 rounded w-7 text-center cursor-pointer inline-block ${priColor()}`}
                      onClick={e => {
                        e.stopPropagation();
                        setEditingPriority(isEditingPri() ? null : feature.id);
                      }}
                      title={`Priority: ${feature.priority} (click to change)`}
                    >
                      {feature.priority}
                    </span>
                    <Show when={isEditingPri()}>
                      <div
                        class="fixed inset-0 z-30"
                        onClick={e => {
                          e.stopPropagation();
                          setEditingPriority(null);
                        }}
                      />
                      <div class="absolute top-full left-0 mt-0.5 z-40 flex gap-0.5 bg-surface-page border border-default rounded shadow-lg shadow-black/50 p-0.5">
                        <For each={priorityScale()}>
                          {p => (
                            <button
                              onClick={e => {
                                e.stopPropagation();
                                props.onPriorityChange?.(feature.id, p);
                                setEditingPriority(null);
                              }}
                              class={`text-[7px] font-bold px-1 py-0.5 rounded cursor-pointer transition-colors ${
                                p === feature.priority
                                  ? 'bg-cyan-500/20 text-cyan-400'
                                  : `${priorityColor(p)} hover:brightness-125`
                              }`}
                            >
                              {p}
                            </button>
                          )}
                        </For>
                      </div>
                    </Show>
                  </div>

                  {/* Name */}
                  <span class="text-[10px] truncate flex-1 min-w-0 ml-1">{feature.name}</span>

                  {/* Complexity */}
                  <span class={`text-[8px] font-bold w-6 text-center flex-shrink-0 ${cplx().cls}`}>
                    {cplx().text}
                  </span>

                  {/* Dependency count (↑ = depends on) */}
                  <span
                    class={`text-[9px] w-6 text-center flex-shrink-0 ${depCount() > 0 ? 'text-blue-400' : 'text-gray-700'}`}
                  >
                    {depCount() > 0 ? depCount() : '·'}
                  </span>

                  {/* Reverse dep count (↓ = depended on by) */}
                  <span
                    class={`text-[9px] w-6 text-center flex-shrink-0 ${revDepCount() > 0 ? 'text-green-400' : 'text-gray-700'}`}
                  >
                    {revDepCount() > 0 ? revDepCount() : '·'}
                  </span>
                </button>
              );
            }}
          </For>
        </div>

        {/* Detail panel */}
        <Show when={selectedFeature()}>
          <div class="w-72 flex-shrink-0 border-l border-white/[0.06] p-3 overflow-y-auto bg-surface-overlay/20">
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
                      <span class="text-blue-400 font-bold">
                        Depends on ({f.dependsOn.length}):
                      </span>
                      <div class="mt-1 space-y-0.5">
                        <For each={f.dependsOn}>
                          {depId => {
                            const dep = props.features.find(x => x.id === depId);
                            return (
                              <button
                                class="block text-blue-300 hover:text-blue-200 cursor-pointer text-left"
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
                      <span class="text-green-400 font-bold">
                        Depended on by ({(reverseDeps().get(f.id) ?? []).length}):
                      </span>
                      <div class="mt-1 space-y-0.5">
                        <For each={reverseDeps().get(f.id) ?? []}>
                          {revId => {
                            const rev = props.features.find(x => x.id === revId);
                            return (
                              <button
                                class="block text-green-300 hover:text-green-200 cursor-pointer text-left"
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

export default FeatureMap;
