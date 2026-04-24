/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FeatureMap — Design Structure Matrix (DSM) visualization.
 *
 * Displays features as a compact adjacency matrix where:
 * - Rows = features (topologically sorted)
 * - Columns = same features (as tiny header)
 * - Cell (i,j) marked if feature i depends on feature j
 * - Dependencies form a lower-triangular pattern
 *
 * Inspired by Edward Tufte's principles: high data-ink ratio,
 * no chartjunk, no edge crossings, scales to 50+ features.
 *
 * See: https://en.wikipedia.org/wiki/Design_structure_matrix
 */

import { createSignal, For, Show, type JSX } from 'solid-js';
import {
  buildDSM,
  computeFeatureMapStats,
  type FeatureEntry,
  type FeaturePriority,
  type FeatureStatus,
  type FeatureComplexity,
  type DSMLayout,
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

const CELL_SIZE = 18;

const STATUS_DOT: Record<FeatureStatus, string> = {
  proposed: 'bg-gray-500',
  approved: 'bg-blue-400',
  in_progress: 'bg-cyan-400 animate-pulse',
  completed: 'bg-green-400',
  deferred: 'bg-gray-600 opacity-50',
};

const PRIORITY_BADGE: Record<FeaturePriority, { cls: string; label: string }> = {
  critical: { cls: 'text-red-400', label: '!!' },
  high: { cls: 'text-orange-400', label: '!' },
  medium: { cls: 'text-yellow-400', label: '·' },
  low: { cls: 'text-gray-500', label: '' },
  deferred: { cls: 'text-gray-600 line-through', label: '' },
};

const COMPLEXITY_DOT: Record<FeatureComplexity, string> = {
  trivial: '·',
  low: '○',
  medium: '◐',
  high: '●',
  very_high: '◉',
};

// =============================================================================
// Component
// =============================================================================

export function FeatureMap(props: FeatureMapProps): JSX.Element {
  const [hoveredRow, setHoveredRow] = createSignal<number | null>(null);
  const [hoveredCol, setHoveredCol] = createSignal<number | null>(null);
  const [selectedFeature, setSelectedFeature] = createSignal<string | null>(null);

  const dsm = (): DSMLayout => buildDSM(props.features);
  const stats = () => computeFeatureMapStats(props.features);

  const matrixWidth = () => dsm().features.length * CELL_SIZE;

  return (
    <div
      class="relative bg-surface-page border border-default rounded-lg overflow-auto"
      style={{ 'max-height': '85vh', 'min-height': '200px' }}
      data-testid="feature-map"
    >
      {/* Header */}
      <div class="sticky top-0 z-20 flex items-center justify-between px-3 py-1.5 bg-surface-page/95 backdrop-blur border-b border-white/[0.06]">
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
        <Show when={props.onClose}>
          <button
            onClick={() => props.onClose?.()}
            class="text-muted hover:text-primary text-xs cursor-pointer px-1 rounded hover:bg-surface-hover transition-colors"
          >
            ✕
          </button>
        </Show>
      </div>

      <div class="flex">
        {/* Left: feature list + matrix */}
        <div class="flex-1 min-w-0">
          <div class="flex">
            {/* Feature rows (left labels) */}
            <div class="flex-shrink-0">
              {/* Column header spacer */}
              <div
                style={{ height: `${matrixWidth() + 8}px` }}
                class="border-b border-white/[0.04]"
              />

              {/* Feature labels */}
              <For each={dsm().features}>
                {(feature, idx) => {
                  const pri = () => PRIORITY_BADGE[feature.priority];
                  const isHovered = () => hoveredRow() === idx();
                  const isSelected = () => selectedFeature() === feature.id;

                  return (
                    <button
                      class={`
                        flex items-center gap-1 w-full text-left
                        text-[10px] font-mono pr-2 cursor-pointer
                        transition-colors border-b border-white/[0.02]
                        ${isHovered() || isSelected() ? 'bg-cyan-500/10 text-cyan-300' : 'text-secondary hover:bg-surface-hover/30'}
                        ${feature.status === 'deferred' ? 'opacity-40' : ''}
                      `}
                      style={{ height: `${CELL_SIZE}px`, 'padding-left': '8px' }}
                      onMouseEnter={() => setHoveredRow(idx())}
                      onMouseLeave={() => setHoveredRow(null)}
                      onClick={() => {
                        setSelectedFeature(feature.id);
                        props.onFeatureClick?.(feature.id);
                      }}
                      title={`${feature.name}: ${feature.description}`}
                    >
                      {/* Status dot */}
                      <span
                        class={`w-1.5 h-1.5 rounded-full flex-shrink-0 ${STATUS_DOT[feature.status]}`}
                      />

                      {/* Priority indicator */}
                      <span class={`w-3 text-[8px] font-bold flex-shrink-0 ${pri().cls}`}>
                        {pri().label}
                      </span>

                      {/* Index number */}
                      <span class="w-4 text-[8px] text-muted text-right flex-shrink-0">
                        {idx() + 1}
                      </span>

                      {/* Name */}
                      <span class="truncate ml-1 max-w-[200px]">{feature.name}</span>

                      {/* Complexity */}
                      <span class="text-[8px] text-muted ml-auto flex-shrink-0 pl-1">
                        {COMPLEXITY_DOT[feature.complexity]}
                      </span>
                    </button>
                  );
                }}
              </For>
            </div>

            {/* DSM Matrix */}
            <div class="flex-shrink-0 border-l border-white/[0.06]">
              {/* Column headers (rotated feature indices) */}
              <div
                class="relative border-b border-white/[0.04]"
                style={{ height: `${matrixWidth() + 8}px` }}
              >
                <For each={dsm().features}>
                  {(feature, colIdx) => {
                    const isHovered = () => hoveredCol() === colIdx();
                    return (
                      <div
                        class={`absolute text-[8px] font-mono origin-bottom-left ${
                          isHovered() ? 'text-cyan-300' : 'text-muted'
                        }`}
                        style={{
                          left: `${colIdx() * CELL_SIZE + CELL_SIZE / 2 + 2}px`,
                          bottom: '4px',
                          transform: 'rotate(-90deg)',
                          'white-space': 'nowrap',
                          width: `${matrixWidth()}px`,
                        }}
                        title={feature.name}
                      >
                        {colIdx() + 1}
                      </div>
                    );
                  }}
                </For>
              </div>

              {/* Matrix cells */}
              <For each={dsm().cells}>
                {(row, rowIdx) => (
                  <div
                    class="flex border-b border-white/[0.02]"
                    style={{ height: `${CELL_SIZE}px` }}
                  >
                    <For each={row}>
                      {(cell, colIdx) => {
                        const isDiagonal = () => rowIdx() === colIdx();
                        const isHoveredCross = () =>
                          hoveredRow() === rowIdx() || hoveredCol() === colIdx();

                        return (
                          <div
                            class={`
                              flex items-center justify-center flex-shrink-0
                              border-r border-white/[0.02] transition-colors
                              ${isDiagonal() ? 'bg-white/[0.03]' : ''}
                              ${isHoveredCross() && !isDiagonal() ? 'bg-cyan-500/5' : ''}
                            `}
                            style={{ width: `${CELL_SIZE}px`, height: `${CELL_SIZE}px` }}
                            onMouseEnter={() => setHoveredCol(colIdx())}
                            onMouseLeave={() => setHoveredCol(null)}
                            title={
                              cell.isDependency
                                ? `${dsm().features[rowIdx()]?.name} depends on ${dsm().features[colIdx()]?.name}`
                                : ''
                            }
                          >
                            {/* Diagonal: self */}
                            <Show when={isDiagonal()}>
                              <span class="text-[7px] text-gray-600">■</span>
                            </Show>

                            {/* Dependency mark: row depends on col (lower triangle = good) */}
                            <Show when={cell.isDependency && !isDiagonal()}>
                              <span
                                class={`text-[9px] font-bold ${
                                  colIdx() < rowIdx()
                                    ? 'text-cyan-400' // Lower triangle (expected)
                                    : 'text-red-400' // Upper triangle (potential cycle!)
                                }`}
                              >
                                ●
                              </span>
                            </Show>
                          </div>
                        );
                      }}
                    </For>
                  </div>
                )}
              </For>
            </div>
          </div>
        </div>

        {/* Right: selected feature detail panel */}
        <Show when={selectedFeature()}>
          <div class="w-64 flex-shrink-0 border-l border-white/[0.06] p-3 bg-surface-overlay/30">
            {(() => {
              const feature = props.features.find(f => f.id === selectedFeature());
              if (!feature) return null;

              return (
                <div class="space-y-2">
                  <div class="flex items-center gap-2">
                    <span class={`w-2 h-2 rounded-full ${STATUS_DOT[feature.status]}`} />
                    <span class="text-xs font-medium text-primary">{feature.name}</span>
                  </div>

                  <p class="text-[10px] text-secondary leading-relaxed">{feature.description}</p>

                  <div class="flex items-center gap-2 text-[9px]">
                    <span class="text-muted">Priority:</span>
                    <span class={PRIORITY_BADGE[feature.priority].cls}>{feature.priority}</span>
                  </div>

                  <div class="flex items-center gap-2 text-[9px]">
                    <span class="text-muted">Complexity:</span>
                    <span class="text-primary">{feature.complexity}</span>
                  </div>

                  <Show when={feature.dependsOn.length > 0}>
                    <div class="text-[9px]">
                      <span class="text-muted">Depends on:</span>
                      <div class="mt-1 space-y-0.5">
                        <For each={feature.dependsOn}>
                          {depId => {
                            const dep = props.features.find(f => f.id === depId);
                            return (
                              <button
                                class="block text-cyan-400 hover:text-cyan-300 cursor-pointer text-left"
                                onClick={() => {
                                  setSelectedFeature(depId);
                                  props.onFeatureClick?.(depId);
                                }}
                              >
                                → {dep?.name ?? depId}
                              </button>
                            );
                          }}
                        </For>
                      </div>
                    </div>
                  </Show>

                  <Show when={feature.acceptanceCriteria && feature.acceptanceCriteria.length > 0}>
                    <div class="text-[9px]">
                      <span class="text-muted">Acceptance criteria:</span>
                      <ul class="mt-1 space-y-0.5 text-secondary">
                        <For each={feature.acceptanceCriteria}>
                          {criterion => (
                            <li class="flex gap-1">
                              <span class="text-muted">○</span>
                              {criterion}
                            </li>
                          )}
                        </For>
                      </ul>
                    </div>
                  </Show>

                  <Show when={feature.milestone}>
                    <div class="text-[9px]">
                      <span class="text-muted">Milestone:</span>
                      <span class="text-primary ml-1">{feature.milestone}</span>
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
