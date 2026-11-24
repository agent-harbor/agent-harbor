/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Present } from '../common/Present';
import { type JSX } from 'solid-js';

import type { TaskDetailsStartingPointMaintenanceVM } from '../../viewmodel/task-details-starting-point-maintenance-vm.js';

export interface StartingPointMaintenanceStatusProps {
  status: TaskDetailsStartingPointMaintenanceVM | null | undefined;
  class?: string;
  /**
   * One short chip (the title and the state); the details stay in the
   * tooltip. For the page status bar.
   */
  compact?: boolean;
}

function rootTone(status: TaskDetailsStartingPointMaintenanceVM): string {
  if (status.isInFlight) return 'border-brand-primary/25 bg-brand-primary/10';
  if (status.outcome === 'failed' || status.outcome === 'backing-off') {
    return 'border-status-error/25 bg-status-error/10';
  }
  return 'border-status-success/25 bg-status-success/10';
}

function stateTone(status: TaskDetailsStartingPointMaintenanceVM): string {
  if (status.isInFlight) return 'text-brand';
  if (status.outcome === 'failed' || status.outcome === 'backing-off') return 'text-status-error';
  return 'text-status-success';
}

export function StartingPointMaintenanceStatus(
  props: StartingPointMaintenanceStatusProps,
): JSX.Element {
  const title = () => {
    const status = props.status;
    if (!status) return '';
    return [
      `${status.repoUrl} ${status.refName}`,
      status.message,
      status.resolvedSourceCommit ? `commit ${status.resolvedSourceCommit}` : undefined,
      status.selectedArtifactIdentity ? `artifact ${status.selectedArtifactIdentity}` : undefined,
      status.previousArtifactIdentity
        ? `previous artifact ${status.previousArtifactIdentity}`
        : undefined,
      status.nextRetryAt ? `next retry ${status.nextRetryAt}` : undefined,
    ]
      .filter(Boolean)
      .join(' | ');
  };

  return (
    <Present when={props.status}>
      {status => (
        <div
          class={`
            inline-flex max-w-full min-w-0 items-center gap-1.5 rounded border
            px-2 py-1 text-[11px] leading-none text-secondary
            ${rootTone(status())}
            ${props.compact ? 'flex-none whitespace-nowrap [&>*:not(:first-child):not([data-keep])]:hidden' : ''}
            ${props.class ?? ''}
          `}
          title={title()}
          data-testid="task-details-starting-point-maintenance-status"
        >
          <span class="flex-none font-medium text-primary">{status().title}</span>
          <span
            class={`flex-none font-medium ${stateTone(status())}`}
            data-testid="task-details-starting-point-maintenance-state"
            data-keep
          >
            {status().stateLabel}
          </span>
          <Present when={status().outcome}>
            {outcome => (
              <span class="sr-only" data-testid="task-details-starting-point-maintenance-outcome">
                {outcome()}
              </span>
            )}
          </Present>
          <Present when={status().resolvedSourceCommit}>
            {commit => (
              <code
                class="max-w-24 truncate font-mono text-[10px] text-primary"
                data-testid="task-details-starting-point-maintenance-commit"
              >
                {commit()}
              </code>
            )}
          </Present>
          <Present when={status().selectedArtifactIdentity}>
            {identity => (
              <>
                <span class="flex-none text-muted">artifact</span>
                <code
                  class="max-w-36 truncate font-mono text-[10px] text-primary"
                  data-testid="task-details-starting-point-maintenance-selected-artifact"
                >
                  {identity()}
                </code>
              </>
            )}
          </Present>
          <Present when={!status().selectedArtifactIdentity && status().previousArtifactIdentity}>
            {identity => (
              <>
                <span class="flex-none text-muted">previous</span>
                <code
                  class="max-w-36 truncate font-mono text-[10px] text-primary"
                  data-testid="task-details-starting-point-maintenance-previous-artifact"
                >
                  {identity()}
                </code>
              </>
            )}
          </Present>
          <Present when={status().message}>
            {message => (
              <span
                class="max-w-48 truncate text-muted"
                data-testid="task-details-starting-point-maintenance-message"
              >
                {message()}
              </span>
            )}
          </Present>
          <Present when={status().consecutiveFailures}>
            {failures => (
              <span
                class="flex-none text-status-error"
                data-testid="task-details-starting-point-maintenance-failures"
              >
                {failures()} failures
              </span>
            )}
          </Present>
          <Present when={status().nextRetryAt}>
            {nextRetry => (
              <span
                class="max-w-36 truncate text-status-warning"
                data-testid="task-details-starting-point-maintenance-next-retry"
              >
                retry {nextRetry()}
              </span>
            )}
          </Present>
        </div>
      )}
    </Present>
  );
}

export default StartingPointMaintenanceStatus;
