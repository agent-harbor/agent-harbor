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
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { AgentAvatar } from '@agent-harbor/webui-shared/components/task-details/AgentAvatar';
import type { ActiveAgent } from '@agent-harbor/webui-shared/components/task-details/agent-roles';

/** The file a Shift-sent Manager message appends to: a path, never localized. */
const INSTRUCTIONS_FILE = '.ah/instructions.md';

export interface ManagerPopupHeaderProps {
  managerAgent: ActiveAgent;
  onClose: () => void;
  /**
   * Optional override for the hint at the strap's end. Defaults to
   * "⇧ Appends to .ah/instructions.md".
   */
  hint?: JSX.Element;
}

export function ManagerPopupHeader(props: ManagerPopupHeaderProps): JSX.Element {
  const title = () => {
    const name = props.managerAgent.label;
    return format(
      t({
        comment: "The Manager popup's strap; name is the Manager agent's label",
      })`Manager — ${name}`,
    );
  };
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
      <span class="text-manager">{title()}</span>
      <span class="ms-auto text-muted">
        {props.hint ?? (
          <>
            ⇧{' '}
            {format(
              t({
                comment:
                  'Shift-key hint; followed by the file name .ah/instructions.md, shown as code',
              })`Appends to`,
            )}{' '}
            <code class="text-brand" dir="ltr">
              {INSTRUCTIONS_FILE}
            </code>
          </>
        )}
      </span>
      <button
        type="button"
        onClick={() => props.onClose()}
        class="ms-1 rounded p-0.5 text-muted hover:bg-surface-hover hover:text-primary cursor-pointer"
        aria-label={format(t`Close manager popup`)}
        title={format(t`Close (Esc)`)}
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
