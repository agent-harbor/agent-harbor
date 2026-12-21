/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Mouse-over Task Cost & CPU/RAM Weight-Shape Tooltip for launched rows in
 * "Sent from this page" (specs/Design-System/WebUI/home.md HOME-53).
 *
 * Renders via `<Portal>` with viewport-clamped fixed positioning so it is
 * never clipped by the scrollable fired-task list. Displays:
 * - True CoW storage delta vs. base workspace size,
 * - Cumulative CPU time,
 * - Peak memory,
 * - Paired horizontal quantile/density weight-shape capsules for CPU and RAM
 *   (mean marker, p95 density span, peak burst whisker, burstiness badge — NOT
 *   a time-series line plot).
 */

import { Show, type JSX } from 'solid-js';
import { Portal } from 'solid-js/web';

import type {
  BurstinessKind,
  ResourceWeightShape,
  TaskResourceMetrics,
} from '@agent-harbor/rest-client';
import {
  formatBytesCompact,
  formatCpuDuration,
} from '@agent-harbor/webui-shared/lib/fleet-summary/home-capacity';
import { format, t } from '@agent-harbor/webui-shared/l10n';

export interface TaskResourceTooltipProps {
  anchorRect: DOMRect;
  slug: string;
  targetLabel: string;
  metrics: TaskResourceMetrics | undefined;
  liveActivity: string;
}

function burstinessMeta(kind: BurstinessKind): {
  label: string;
  badgeClass: string;
  capsuleClass: string;
} {
  switch (kind) {
    case 'steady':
      return {
        label: format(t`Steady`),
        badgeClass: 'bg-status-success-bg text-status-success-text',
        capsuleClass: 'bg-status-success',
      };
    case 'moderate':
      return {
        label: format(t`Moderate`),
        badgeClass: 'bg-status-active-bg text-status-active-text',
        capsuleClass: 'bg-brand',
      };
    case 'spiky':
      return {
        label: format(t`Spiky`),
        badgeClass: 'bg-status-warning-bg text-status-warning-text',
        capsuleClass: 'bg-status-warning',
      };
  }
}

function formatShapeValue(value: number, unit: string): string {
  if (unit === 'cores') return `${value.toFixed(2).replace(/\.?0+$/, '')}c`;
  if (unit === 'gib') return `${value.toFixed(2).replace(/0$/, '')} GiB`;
  return `${value.toFixed(1)} ${unit}`;
}

/**
 * Compact horizontal quantile/density capsule for CPU or RAM weight-shape
 * (NOT a time-series line plot):
 * - Track bar (`8px`) showing full budget scale
 * - Sustained density capsule from p50*0.3 to p95 (packing mass)
 * - Explicit peak whisker: `2px` horizontal stem from p95 to peak + `2px × 12px` vertical peak end-cap
 * - High-contrast `2px × 14px` vertical average tick with outer halo at mean
 */
function WeightShapeCapsule(props: {
  label: string;
  shape: ResourceWeightShape;
  testId: string;
}): JSX.Element {
  const meta = () => burstinessMeta(props.shape.burstiness);
  const scale = () => Math.max(props.shape.capacityReference, props.shape.peak, 0.1);
  const toPct = (v: number) => Math.max(0, Math.min(100, (v / scale()) * 100));
  const pct = (v: number) => `${toPct(v).toFixed(1)}%`;

  const capsuleStart = () => Math.max(0, props.shape.p50 * 0.25);
  const capsuleLeft = () => pct(capsuleStart());
  const capsuleWidth = () => {
    const start = capsuleStart();
    const span = Math.max(props.shape.p95 - start, scale() * 0.06);
    const capped = Math.min(scale() - start, span);
    return `${Math.max(4, Math.min(100, (capped / scale()) * 100)).toFixed(1)}%`;
  };
  const whiskerLeft = () => pct(props.shape.p95);
  const whiskerWidth = () => {
    const delta = Math.max(0, props.shape.peak - props.shape.p95);
    return `${Math.max(0, Math.min(100, (delta / scale()) * 100)).toFixed(1)}%`;
  };

  return (
    <div class="space-y-1.5" data-testid={props.testId} data-burstiness={props.shape.burstiness}>
      <div class="flex items-center justify-between gap-2 text-[11px]">
        <span class="font-medium text-primary">{props.label}</span>
        <div class="flex items-center gap-1.5">
          <span class="font-mono text-[11px] tabular-nums text-secondary">
            {formatShapeValue(scale(), props.shape.unit)}
          </span>
          <span class={`rounded px-1.5 py-0.5 text-[11px] font-medium ${meta().badgeClass}`}>
            {meta().label}
          </span>
        </div>
      </div>
      {/* Paired quantile/density capsule with explicit average tick & peak whisker */}
      <div
        class="relative my-1.5 h-2 w-full overflow-visible rounded-full bg-surface-inset"
        role="img"
        aria-label={(() => {
          const label = props.label;
          const avg = formatShapeValue(props.shape.mean, props.shape.unit);
          const p95 = formatShapeValue(props.shape.p95, props.shape.unit);
          const peak = formatShapeValue(props.shape.peak, props.shape.unit);
          const kind = meta().label;
          return format(
            t({
              comment:
                'Accessible summary of CPU/RAM weight shape: label, average, p95, peak, burstiness kind',
            })`${label}: avg ${avg}, p95 ${p95}, peak ${peak}, ${kind}`,
          );
        })()}
      >
        {/* Sustained density capsule (typical → p95) */}
        <div
          class={`absolute inset-y-0 rounded-full opacity-85 ${meta().capsuleClass}`}
          style={{ left: capsuleLeft(), width: capsuleWidth() }}
          data-testid={`${props.testId}-capsule`}
        />
        {/* Peak whisker stem (p95 → peak) */}
        <div
          class="absolute top-1/2 h-0.5 -translate-y-1/2 rounded-full"
          style={{
            left: whiskerLeft(),
            width: whiskerWidth(),
            'background-color': 'var(--text-secondary)',
          }}
          data-testid={`${props.testId}-whisker`}
        />
        {/* Peak burst end-cap tick */}
        <div
          class="absolute top-1/2 h-3 w-0.5 -translate-x-1/2 -translate-y-1/2 rounded-full"
          style={{
            left: pct(props.shape.peak),
            'background-color': 'var(--text-primary)',
            'box-shadow': '0 0 0 1px var(--surface-elevated)',
          }}
          data-testid={`${props.testId}-peak-cap`}
        />
        {/* High-contrast vertical average tick marker */}
        <div
          class="absolute top-1/2 h-3.5 w-0.5 -translate-x-1/2 -translate-y-1/2 rounded-full"
          style={{
            left: pct(props.shape.mean),
            'background-color': 'var(--text-heading)',
            'box-shadow': '0 0 0 1.5px var(--surface-elevated)',
          }}
          data-testid={`${props.testId}-avg-tick`}
        />
      </div>
      <div class="flex items-center justify-between gap-2 font-mono text-[11px] tabular-nums text-secondary">
        <span>
          {(() => {
            const val = formatShapeValue(props.shape.mean, props.shape.unit);
            return format(t({ comment: '{$val} is average CPU or RAM weight' })`avg ${val}`);
          })()}
        </span>
        <span>
          {(() => {
            const val = formatShapeValue(props.shape.p95, props.shape.unit);
            return format(
              t({ comment: '{$val} is 95th percentile CPU or RAM weight' })`p95 ${val}`,
            );
          })()}
        </span>
        <span>
          {(() => {
            const val = formatShapeValue(props.shape.peak, props.shape.unit);
            return format(t({ comment: '{$val} is peak CPU or RAM weight' })`peak ${val}`);
          })()}
        </span>
      </div>
    </div>
  );
}

function packingHint(cpu: BurstinessKind, mem: BurstinessKind): string {
  if (cpu === 'spiky' || mem === 'spiky') {
    return format(t`Spiky bursts — leave extra CPU/RAM headroom when packing parallel sessions.`);
  }
  if (cpu === 'moderate' || mem === 'moderate') {
    return format(t`Moderate bursts — packs well alongside steady tasks on shared nodes.`);
  }
  return format(t`Steady weight profile — packs densely alongside active sessions.`);
}

export function TaskResourceTooltip(props: TaskResourceTooltipProps): JSX.Element {
  const TOOLTIP_WIDTH = 384;
  const TOOLTIP_HEIGHT_EST = 276;
  const TOP_BAR_SAFE_Y = 58;

  const position = () => {
    const rect = props.anchorRect;
    const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
    const vh = typeof window !== 'undefined' ? window.innerHeight : 800;

    const spaceBelow = vh - rect.bottom;
    const spaceAbove = rect.top - TOP_BAR_SAFE_Y;
    // Prefer opening BELOW the hovered row so the composer & top bar stay completely unobstructed.
    const placeBelow = spaceBelow >= TOOLTIP_HEIGHT_EST + 16 || spaceBelow >= spaceAbove;
    const top = placeBelow
      ? Math.min(vh - TOOLTIP_HEIGHT_EST - 12, rect.bottom + 8)
      : Math.max(TOP_BAR_SAFE_Y, rect.top - TOOLTIP_HEIGHT_EST - 8);
    const left = Math.max(12, Math.min(vw - TOOLTIP_WIDTH - 12, rect.left + 8));

    return {
      top: `${Math.round(top)}px`,
      left: `${Math.round(left)}px`,
      width: `${TOOLTIP_WIDTH}px`,
    };
  };

  return (
    <Portal>
      <div
        role="tooltip"
        class="pointer-events-none fixed z-50 rounded-xl border border-bdr bg-surface-elevated p-3 text-xs shadow-xl"
        style={position()}
        data-testid="task-resource-tooltip"
      >
        <div class="flex items-center justify-between gap-2 border-b border-bdr-subtle pb-2">
          <span class="truncate font-mono text-xs font-semibold text-heading">{props.slug}</span>
          <span class="flex-none rounded bg-surface-inset px-1.5 py-0.5 text-[11px] text-secondary">
            {props.targetLabel}
          </span>
        </div>

        <Show
          when={props.metrics}
          fallback={
            <p class="pt-2 text-xs text-secondary" data-testid="task-resource-tooltip-loading">
              {props.liveActivity}
            </p>
          }
        >
          {m => (
            <div class="mt-2.5 space-y-2.5">
              {/* Key cost strip: True CoW delta, Total CPU time, Peak RAM */}
              <div class="grid grid-cols-3 gap-1.5">
                <div
                  class="rounded-lg bg-surface-inset px-2 py-1.5"
                  data-testid="tooltip-cow-delta"
                >
                  <div class="text-[11px] text-secondary">{format(t`CoW delta`)}</div>
                  <div class="mt-0.5 font-mono text-xs font-semibold tabular-nums text-status-success-text">
                    {formatBytesCompact(m().cowDeltaBytes)}
                  </div>
                  <div class="font-mono text-[11px] tabular-nums text-secondary">
                    {(() => {
                      const base = formatBytesCompact(m().baseWorkspaceBytes);
                      return format(
                        t({
                          comment: '{$base} is base workspace size (e.g. 18.4 GiB)',
                        })`of ${base}`,
                      );
                    })()}
                  </div>
                </div>
                <div class="rounded-lg bg-surface-inset px-2 py-1.5" data-testid="tooltip-cpu-time">
                  <div class="text-[11px] text-secondary">{format(t`CPU time`)}</div>
                  <div class="mt-0.5 font-mono text-xs font-semibold tabular-nums text-heading">
                    {(() => {
                      const duration = formatCpuDuration(m().totalCpuMs);
                      return format(
                        t({
                          comment: '{$duration} is cumulative CPU time such as 18.4s',
                        })`${duration} CPU`,
                      );
                    })()}
                  </div>
                  <div class="truncate text-[11px] text-muted">{format(t`cumulative`)}</div>
                </div>
                <div
                  class="rounded-lg bg-surface-inset px-2 py-1.5"
                  data-testid="tooltip-peak-memory"
                >
                  <div class="text-[11px] text-secondary">{format(t`Peak RAM`)}</div>
                  <div class="mt-0.5 font-mono text-xs font-semibold tabular-nums text-heading">
                    {formatBytesCompact(m().peakMemoryBytes)}
                  </div>
                  <div class="truncate text-[11px] text-muted">{format(t`peak RSS`)}</div>
                </div>
              </div>

              {/* Paired horizontal CPU & RAM weight-shape distribution capsules */}
              <div
                class="space-y-2 rounded-lg border border-bdr-subtle bg-surface-overlay/60 p-2"
                data-testid="tooltip-weight-shapes"
              >
                <WeightShapeCapsule
                  label={format(t`CPU weight shape`)}
                  shape={m().cpuWeightShape}
                  testId="tooltip-cpu-weight-shape"
                />
                <WeightShapeCapsule
                  label={format(t`RAM weight shape`)}
                  shape={m().memoryWeightShape}
                  testId="tooltip-ram-weight-shape"
                />
              </div>

              <p class="text-[11px] text-secondary">
                {packingHint(m().cpuWeightShape.burstiness, m().memoryWeightShape.burstiness)}
              </p>
            </div>
          )}
        </Show>
      </div>
    </Portal>
  );
}
