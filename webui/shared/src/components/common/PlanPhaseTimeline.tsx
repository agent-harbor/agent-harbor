/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PlanPhaseTimeline — renders the Discovery → Draft → Review N → Fix N
 * → Final Review → Report phase sequence for an iterative-planning
 * task (IP-M12 verification: `e2e_webui_phase_events_render_live`).
 *
 * The component is dumb: it takes the precomputed
 * `PlanPhaseRow[]` from `buildPhaseTimeline` (in `plan-modal-vm.ts`)
 * and renders one row per entry. The phase classification logic
 * (active / done / pending) lives in the viewmodel, so this view can
 * be tested by feeding it a synthetic row list.
 */

import { For, type JSX } from 'solid-js';
import { format, t } from '../../l10n';
import type { PlanPhaseRow, PlanPhaseStatus } from '../../viewmodel/plan-modal-vm.js';

export interface PlanPhaseTimelineProps {
  rows: PlanPhaseRow[];
}

function statusClass(status: PlanPhaseStatus): string {
  switch (status) {
    case 'active':
      return 'border-brand-primary bg-brand-light text-brand';
    case 'done':
      return 'border-status-success/40 bg-status-success-bg text-status-success-text';
    case 'pending':
      return 'border-bdr bg-surface-card text-muted';
  }
}

function statusIcon(status: PlanPhaseStatus): string {
  switch (status) {
    case 'active':
      return '*';
    case 'done':
      return 'v';
    case 'pending':
      return '-';
  }
}

/** The status word shown on a phase row (`status` itself stays the machine value). */
function statusLabel(status: PlanPhaseStatus): string {
  switch (status) {
    case 'active':
      return format(t({ ctx: 'planning phase status' })`active`);
    case 'done':
      return format(t({ ctx: 'planning phase status' })`done`);
    case 'pending':
      return format(t({ ctx: 'planning phase status' })`pending`);
  }
}

export function PlanPhaseTimeline(props: PlanPhaseTimelineProps): JSX.Element {
  return (
    <div
      class="space-y-1.5"
      data-testid="plan-phase-timeline"
      role="list"
      aria-label={format(t`Iterative planning phases`)}
    >
      <For each={props.rows}>
        {row => (
          <div
            role="listitem"
            data-testid="plan-phase-row"
            data-phase={row.phase}
            data-iteration={row.iteration !== undefined ? String(row.iteration) : ''}
            data-status={row.status}
            class={`flex items-center justify-between rounded border px-3 py-2 text-sm ${statusClass(
              row.status,
            )}`}
          >
            <span class="flex items-center gap-2">
              <span class="font-mono text-xs" aria-hidden="true">
                {statusIcon(row.status)}
              </span>
              <span>{row.label}</span>
            </span>
            <span class="text-xs uppercase tracking-wide">{statusLabel(row.status)}</span>
          </div>
        )}
      </For>
    </div>
  );
}

export default PlanPhaseTimeline;
