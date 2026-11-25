/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Present } from '../common/Present';
import { type JSX } from 'solid-js';

import type { TaskDetailsContextReconstructionHintVM } from '../../viewmodel/task-details-context-reconstruction-vm.js';

export interface ContextReconstructionHintProps {
  hint: TaskDetailsContextReconstructionHintVM | null | undefined;
  class?: string;
}

/**
 * Marks a session whose agent context was reconstructed rather than resumed
 * (prompt replay), with the server's warning as its tooltip.
 */
export function ContextReconstructionHint(props: ContextReconstructionHintProps): JSX.Element {
  return (
    <Present when={props.hint}>
      {hint => (
        <div
          class={`
            inline-flex max-w-full min-w-0 items-center gap-1.5 rounded border
            border-status-waiting/25 bg-status-waiting/10 px-2 py-1 text-[11px]
            leading-none text-status-warning
            ${props.class ?? ''}
          `}
          title={hint().warning ?? hint().label}
          role="note"
          data-testid="task-details-context-reconstruction-hint"
          data-method={hint().method}
        >
          <span class="flex-none font-medium">{hint().label}</span>
          <Present when={hint().warning}>
            {warning => (
              <span
                class="max-w-72 truncate text-secondary"
                data-testid="task-details-context-reconstruction-warning"
              >
                {warning()}
              </span>
            )}
          </Present>
        </div>
      )}
    </Present>
  );
}

export default ContextReconstructionHint;
