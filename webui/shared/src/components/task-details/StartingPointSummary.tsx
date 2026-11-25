/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Present } from '../common/Present';
import { type JSX } from 'solid-js';

import type { TaskDetailsStartingPointSummaryVM } from '../../viewmodel/task-details-starting-point-summary-vm.js';

export interface StartingPointSummaryProps {
  summary: TaskDetailsStartingPointSummaryVM | null | undefined;
  class?: string;
  /**
   * One short chip (the title and the state); the details stay in the
   * tooltip. For the page status bar.
   */
  compact?: boolean;
}

export function StartingPointSummary(props: StartingPointSummaryProps): JSX.Element {
  const title = () => {
    const summary = props.summary;
    if (!summary) return '';
    return [
      summary.startingPointId ? `starting point ${summary.startingPointId}` : undefined,
      summary.selectedArtifactIdentity ? `artifact ${summary.selectedArtifactIdentity}` : undefined,
      summary.fallbackReason ? `fallback: ${summary.fallbackReason}` : undefined,
    ]
      .filter(Boolean)
      .join(' | ');
  };

  return (
    <Present when={props.summary}>
      {summary => (
        <div
          class={`
            inline-flex max-w-full min-w-0 items-center gap-1.5 rounded border
            border-brand-primary/25 bg-brand-primary/10 px-2 py-1 text-[11px]
            leading-none text-secondary
            ${props.compact ? 'flex-none whitespace-nowrap [&>*:not(:first-child):not([data-keep])]:hidden' : ''}
            ${props.class ?? ''}
          `}
          title={title()}
          data-testid="task-details-starting-point-summary"
        >
          <span class="flex-none font-medium text-brand">{summary().title}</span>
          <Present when={summary().startingPointId}>
            {id => (
              <code
                class="max-w-36 truncate font-mono text-[10px] text-primary"
                data-testid="task-details-selected-starting-point-id"
              >
                {id()}
              </code>
            )}
          </Present>
          <Present when={summary().selectedArtifactIdentity}>
            {identity => (
              <>
                <span class="flex-none text-muted">artifact</span>
                <code
                  class="max-w-40 truncate font-mono text-[10px] text-primary"
                  data-testid="task-details-selected-artifact-identity"
                >
                  {identity()}
                </code>
              </>
            )}
          </Present>
          <Present when={summary().fallbackReason}>
            {reason => (
              <span
                class="max-w-56 truncate text-status-warning"
                data-testid="task-details-starting-point-fallback-reason"
              >
                {reason()}
              </span>
            )}
          </Present>
        </div>
      )}
    </Present>
  );
}

export default StartingPointSummary;
