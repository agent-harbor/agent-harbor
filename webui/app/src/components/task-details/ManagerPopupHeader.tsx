/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ManagerPopupHeader — strap rendered at the top of the manager-message
 * popup anchored to the chevron next to the Manager avatar.
 *
 * Shared between the production task-details route and the Storybook
 * stories so the popup styling stays consistent. The popup body (the
 * InstructionsCard) is rendered by the consumer alongside this header.
 */

import type { JSX } from 'solid-js';
import { AgentAvatar } from '@agent-harbor/webui-shared/components/task-details/AgentAvatar';
import type { ActiveAgent } from '@agent-harbor/webui-shared/components/task-details/agent-roles';

export interface ManagerPopupHeaderProps {
  managerAgent: ActiveAgent;
  onClose: () => void;
  /**
   * Optional override for the right-side hint. Defaults to
   * "⇧ Appends to .ah/instructions.md".
   */
  hint?: JSX.Element;
}

export function ManagerPopupHeader(props: ManagerPopupHeaderProps): JSX.Element {
  return (
    <div
      class="flex items-center gap-2 border-b border-bdr-subtle px-3 py-1.5 text-[10px] uppercase tracking-wider text-muted"
      style={{
        background:
          'linear-gradient(90deg, color-mix(in oklab, var(--manager-accent) 8%, transparent), transparent 60%)',
      }}
      data-testid="manager-popup-header"
    >
      <AgentAvatar agent={props.managerAgent} size="sm" hideStatus />
      <span class="text-manager">Manager — {props.managerAgent.label}</span>
      <span class="ml-auto text-muted">
        {props.hint ?? (
          <>
            ⇧ Appends to <code class="text-brand">.ah/instructions.md</code>
          </>
        )}
      </span>
      <button
        type="button"
        onClick={() => props.onClose()}
        class="ml-1 rounded p-0.5 text-muted hover:bg-surface-hover hover:text-primary cursor-pointer"
        aria-label="Close manager popup"
        title="Close (Esc)"
        data-testid="manager-popup-close"
      >
        <svg class="h-3 w-3" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M6 18L18 6M6 6l12 12"
          />
        </svg>
      </button>
    </div>
  );
}

export default ManagerPopupHeader;
