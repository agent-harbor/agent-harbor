/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * DomainApprovalCard — WebUI approval dialog for the configurable egress
 * (domain) broker (EG1), the analog of `SudoApprovalCard`. Renders each pending
 * `DomainApproval` with the same framing and the same three actions as the TUI
 * overlay (`crates/ah-tui/src/view/domain_approval_view.rs`):
 *
 *   "The agent requested network access to `<host>` in order to: '<reason>'"
 *   [ Approve ] [ Approve for session ] [ Deny ]
 *
 * Unlike the sudo card there is NO password field — a domain grant needs no OS
 * credential.
 *
 * This View is a thin renderer over {@link DomainApprovalVM}: it delegates every
 * decision to the VM and re-reads VM state after each mutation via a render tick
 * (the established WebUI VM-binding idiom).
 */

import { createSignal, For, Show, type JSX } from 'solid-js';

import type { DomainApproval } from '@agent-harbor/rest-client';

import { format, t } from '../../../l10n';
import {
  DomainApprovalVM,
  type DomainApprovalAction,
} from '../../../viewmodel/domain-approval-vm.js';
import { approvalActionLabel } from './card-labels.js';

// =============================================================================
// View-layer presentation helpers (text lives in the View, not the VM)
// =============================================================================

/**
 * Spec framing line for a request. Kept in the View layer because it is
 * user-facing copy (i18n-translatable), per the WebUI ViewModel guidelines.
 */
export function domainRequestSummary(approval: DomainApproval): string {
  const host = approval.host;
  const reason = approval.reason?.trim();
  return reason
    ? format(
        t({
          comment: 'host: the network host the agent asks to reach; reason: the agent’s own words',
        })`The agent requested network access to \`${host}\` in order to: '${reason}'`,
      )
    : format(
        t({
          comment: 'host: the network host the agent asks to reach',
        })`The agent requested network access to \`${host}\`.`,
      );
}

/** Human label for each action (View layer). */
const actionLabel = (action: DomainApprovalAction): string => approvalActionLabel(action);

// =============================================================================
// Props
// =============================================================================

export interface DomainApprovalCardProps {
  /** The view model driving this dialog. */
  vm: DomainApprovalVM;
  /**
   * Optional callback fired after a request is resolved (allow/deny), so the
   * host can refresh other surfaces. Receives the resolved request id and the
   * chosen action.
   */
  onResolved?: (requestId: number, action: DomainApprovalAction) => void;
}

// =============================================================================
// Component
// =============================================================================

export function DomainApprovalCard(props: DomainApprovalCardProps): JSX.Element {
  // Render tick: bump after each VM mutation so the View re-reads VM getters.
  const [tick, setTick] = createSignal(0);
  const bump = (): void => {
    setTick(n => n + 1);
  };

  // Reactive view over the VM's pending list (re-read on every tick).
  const approvals = (): DomainApproval[] => {
    void tick();
    return props.vm.approvals;
  };

  async function run(requestId: number, action: DomainApprovalAction): Promise<void> {
    await props.vm.submit(requestId, action);
    bump();
    props.onResolved?.(requestId, action);
  }

  return (
    <div data-testid="domain-approval-dialog">
      <Show
        when={approvals().length > 0}
        fallback={
          <div class="text-muted py-2 text-xs" data-testid="domain-approval-empty">
            {format(t`No pending network-access requests.`)}
          </div>
        }
      >
        <For each={approvals()}>
          {approval => {
            const submitting = (): boolean => {
              void tick();
              return props.vm.isSubmitting(approval.id);
            };
            const error = (): string | undefined => {
              void tick();
              return props.vm.getError(approval.id);
            };
            const canSubmit = (action: DomainApprovalAction): boolean => {
              void tick();
              return props.vm.canSubmit(approval.id, action);
            };

            return (
              <div
                class="mb-3 rounded-lg border border-question-border bg-question-bg px-4 py-3"
                data-testid="domain-approval-item"
                data-request-id={approval.id}
              >
                {/* Header */}
                <div class="mb-2 flex items-center gap-2">
                  <svg
                    class="h-4 w-4 flex-shrink-0 text-status-waiting-text"
                    fill="none"
                    stroke="currentColor"
                    viewBox="0 0 24 24"
                    aria-hidden="true"
                  >
                    <path
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      stroke-width="2"
                      d="M12 9v2m0 4h.01m-6.938 4h13.856c1.54 0 2.502-1.667 1.732-3L13.732 4c-.77-1.333-2.694-1.333-3.464 0L3.34 16c-.77 1.333.192 3 1.732 3z"
                    />
                  </svg>
                  <span class="text-sm font-medium text-question-fg">
                    {format(t`Network access request`)}
                  </span>
                </div>

                {/* Spec framing */}
                <p
                  class="mb-3 text-sm whitespace-pre-wrap break-words text-primary"
                  data-testid="domain-approval-summary"
                >
                  {domainRequestSummary(approval)}
                </p>

                {/* Error */}
                <Show when={error()}>
                  <p class="mb-2 text-xs text-status-error" data-testid="domain-approval-error">
                    {error()}
                  </p>
                </Show>

                {/* Actions */}
                <div class="flex flex-wrap gap-2" data-testid="domain-approval-actions">
                  <For each={['approve', 'approve-session'] as DomainApprovalAction[]}>
                    {action => (
                      <button
                        type="button"
                        disabled={!canSubmit(action)}
                        onClick={() => void run(approval.id, action)}
                        class={`rounded-lg border px-3 py-1.5 text-sm font-medium transition-all duration-base focus-ring ${
                          canSubmit(action)
                            ? 'cursor-pointer border-status-success/40 bg-status-success/20 text-status-success-text hover:bg-status-success/30'
                            : 'cursor-not-allowed border-bdr bg-surface-hover text-muted'
                        }`}
                        data-testid={`domain-approval-${action}`}
                      >
                        {actionLabel(action)}
                      </button>
                    )}
                  </For>
                  <button
                    type="button"
                    disabled={submitting()}
                    onClick={() => void run(approval.id, 'deny')}
                    class={`rounded-lg border px-3 py-1.5 text-sm font-medium transition-all duration-base focus-ring ${
                      submitting()
                        ? 'cursor-not-allowed border-bdr bg-surface-hover text-muted'
                        : 'cursor-pointer border-status-error/40 bg-status-error/20 text-status-error-text hover:bg-status-error/30'
                    }`}
                    data-testid="domain-approval-deny"
                  >
                    {actionLabel('deny')}
                  </button>
                </div>
              </div>
            );
          }}
        </For>
      </Show>
    </div>
  );
}

export default DomainApprovalCard;
