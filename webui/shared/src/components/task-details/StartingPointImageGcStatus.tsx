/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Present } from '../common/Present';
import { For, Show, type JSX } from 'solid-js';

import type { TaskDetailsStartingPointImageGcVM } from '../../viewmodel/task-details-starting-point-image-gc-vm.js';

export interface StartingPointImageGcStatusProps {
  status: TaskDetailsStartingPointImageGcVM | null | undefined;
  class?: string;
  /**
   * One short chip (the title and the state); the details stay in the
   * tooltip. For the page status bar.
   */
  compact?: boolean;
}

function rootTone(status: TaskDetailsStartingPointImageGcVM): string {
  if (status.tone === 'error') return 'border-status-error/25 bg-status-error/10';
  if (status.tone === 'warning') return 'border-status-warning/25 bg-status-warning/10';
  return 'border-status-success/25 bg-status-success/10';
}

function stateTone(status: TaskDetailsStartingPointImageGcVM): string {
  if (status.tone === 'error') return 'text-status-error';
  if (status.tone === 'warning') return 'text-status-warning';
  return 'text-status-success';
}

export function StartingPointImageGcStatus(props: StartingPointImageGcStatusProps): JSX.Element {
  const title = () => {
    const status = props.status;
    if (!status) return '';
    return [
      `${status.activeImageArtifactCount} active image artifacts`,
      `${status.activeProviderNativeReferenceCount} provider-native refs`,
      status.missingProviderNativeReferenceCount > 0
        ? `${status.missingProviderNativeReferenceCount} missing refs`
        : undefined,
      status.unfinishedIntentCount > 0
        ? `${status.unfinishedIntentCount} unfinished cloud image intents`
        : undefined,
      status.groupLabels.length > 0 ? status.groupLabels.join(', ') : undefined,
      `intent tracking ${status.intentStatus}`,
      `last reconciliation ${status.lastReconciliationStatus}`,
      status.message,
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
          data-testid="task-details-starting-point-image-gc-status"
        >
          <span class="flex-none font-medium text-primary">{status().title}</span>
          <span
            class={`flex-none font-medium ${stateTone(status())}`}
            data-testid="task-details-starting-point-image-gc-state"
            data-keep
          >
            {status().stateLabel}
          </span>
          <span
            class="flex-none text-muted"
            data-testid="task-details-starting-point-image-gc-count"
          >
            {status().activeImageArtifactCount} images
          </span>
          <Show when={status().unfinishedIntentCount > 0}>
            <span
              class="flex-none text-status-warning"
              data-testid="task-details-starting-point-image-gc-intents"
            >
              {status().unfinishedIntentCount} intent
              {status().unfinishedIntentCount === 1 ? '' : 's'}
            </span>
          </Show>
          <Show when={status().missingProviderNativeReferenceCount > 0}>
            <span
              class="flex-none text-status-error"
              data-testid="task-details-starting-point-image-gc-missing-refs"
            >
              {status().missingProviderNativeReferenceCount} missing refs
            </span>
          </Show>
          <For each={status().groupLabels.slice(0, 2)}>
            {label => (
              <code
                class="max-w-32 truncate font-mono text-[10px] text-primary"
                data-testid="task-details-starting-point-image-gc-group"
              >
                {label}
              </code>
            )}
          </For>
          <Present when={status().message}>
            {message => (
              <span
                class="max-w-48 truncate text-muted"
                data-testid="task-details-starting-point-image-gc-message"
              >
                {message()}
              </span>
            )}
          </Present>
        </div>
      )}
    </Present>
  );
}

export default StartingPointImageGcStatus;
