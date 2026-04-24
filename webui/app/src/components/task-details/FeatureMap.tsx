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

const PRIORITY_BADGE: Record<FeaturePriority, { cls: string; label: string }> = {
  critical: { cls: 'bg-red-500/20 text-red-400', label: 'CRIT' },
  high: { cls: 'bg-orange-500/20 text-orange-400', label: 'HIGH' },
  medium: { cls: 'bg-yellow-500/15 text-yellow-400', label: 'MED' },
  low: { cls: 'bg-gray-500/15 text-gray-400', label: 'LOW' },
  deferred: { cls: 'bg-gray-700/15 text-gray-500', label: 'DEF' },
};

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
          <Show when={stats().byPriority.critical > 0}>
            <span class="text-[8px] px-1 rounded bg-red-500/20 text-red-400">
              {stats().byPriority.critical} crit
            </span>
          </Show>
        </div>

        <div class="flex items-center gap-2">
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
            <span class="w-5" />
            <span class="w-10">Pri</span>
            <span class="flex-1">Feature</span>
            <span class="w-8 text-center">Cplx</span>
            <span class="w-8 text-center">↑</span>
            <span class="w-8 text-center">↓</span>
            <span class="w-16 text-right">Status</span>
          </div>

          <For each={displayFeatures()}>
            {feature => {
              const isSelected = () => selectedId() === feature.id;
              const isDep = () => highlightDeps().has(feature.id);
              const isDependent = () => highlightDependents().has(feature.id);
              const depCount = () => feature.dependsOn.length;
              const revDepCount = () => (reverseDeps().get(feature.id) ?? []).length;
              const pri = () => PRIORITY_BADGE[feature.priority];
              const cplx = () => COMPLEXITY_LABEL[feature.complexity];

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
                    class={`w-2 h-2 rounded-full flex-shrink-0 mr-2 ${STATUS_DOT[feature.status]}`}
                  />

                  {/* Priority */}
                  <span
                    class={`text-[7px] font-bold px-1 rounded flex-shrink-0 w-8 text-center ${pri().cls}`}
                  >
                    {pri().label}
                  </span>

                  {/* Name */}
                  <span class="text-[10px] truncate flex-1 min-w-0 ml-1.5">{feature.name}</span>

                  {/* Complexity */}
                  <span class={`text-[8px] font-bold w-8 text-center flex-shrink-0 ${cplx().cls}`}>
                    {cplx().text}
                  </span>

                  {/* Dependency count (↑ = depends on) */}
                  <span
                    class={`text-[9px] w-8 text-center flex-shrink-0 ${depCount() > 0 ? 'text-blue-400' : 'text-gray-700'}`}
                  >
                    {depCount() > 0 ? depCount() : '·'}
                  </span>

                  {/* Reverse dep count (↓ = depended on by) */}
                  <span
                    class={`text-[9px] w-8 text-center flex-shrink-0 ${revDepCount() > 0 ? 'text-green-400' : 'text-gray-700'}`}
                  >
                    {revDepCount() > 0 ? revDepCount() : '·'}
                  </span>

                  {/* Status text */}
                  <span class="text-[8px] w-16 text-right flex-shrink-0 text-muted">
                    {feature.status.replace('_', ' ')}
                  </span>
                </button>
              );
            }}
          </For>
        </div>

        {/* Detail panel */}
        <Show when={selectedFeature()}>
          <div class="w-60 flex-shrink-0 border-l border-white/[0.06] p-3 overflow-y-auto bg-surface-overlay/20">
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
                    <span class={PRIORITY_BADGE[f.priority].cls.split(' ')[1]}>{f.priority}</span>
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
