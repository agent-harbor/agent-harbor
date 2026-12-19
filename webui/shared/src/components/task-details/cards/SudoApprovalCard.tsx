/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SudoApprovalCard — WebUI approval dialog for the configurable sudo broker
 * (M5). Renders each pending `SudoApproval` with the same framing and the same
 * three actions as the TUI overlay
 * (`crates/ah-tui/src/view/sudo_approval_view.rs`):
 *
 *   "The agent requested to run `<cmd>` as <run_as> in order to: '<reason>'"
 *   [ Approve ] [ Approve for session ] [ Deny ]
 *
 * When the broker is unarmed (`armed === false`) a secure password field is
 * shown; the typed password is sent — over the already-authenticated REST
 * channel — as the decision's transient `credential` and is never persisted by
 * the UI (it lives only in the `SudoApprovalVM`'s transient per-request map and
 * is scrubbed after the resolve call).
 *
 * This View is a thin renderer over {@link SudoApprovalVM}: it delegates every
 * decision to the VM and re-reads VM state after each mutation via a render
 * tick (the established WebUI VM-binding idiom — see `useManagerFollowup`).
 */

import { createSignal, For, Show, type JSX } from 'solid-js';

import type { SudoApproval } from '@agent-harbor/rest-client';

import { format, t } from '../../../l10n';
import { SudoApprovalVM, type SudoApprovalAction } from '../../../viewmodel/sudo-approval-vm.js';
import { approvalActionLabel } from './card-labels.js';

// =============================================================================
// View-layer presentation helpers (text lives in the View, not the VM)
// =============================================================================

/**
 * Spec framing line for a request. Kept in the View layer because it is
 * user-facing copy (i18n-translatable), per the WebUI ViewModel guidelines.
 */
export function sudoRequestSummary(approval: SudoApproval): string {
  const command = approval.command;
  const user = approval.runAs;
  const reason = approval.reason?.trim();
  return reason
    ? format(
        t({
          comment:
            'command: the shell command; user: the account it runs as (e.g. root); reason: the agent’s own words',
        })`The agent requested to run \`${command}\` as ${user} in order to: '${reason}'`,
      )
    : format(
        t({
          comment: 'command: the shell command; user: the account it runs as (e.g. root)',
        })`The agent requested to run \`${command}\` as ${user}.`,
      );
}

/** Human label for each action (View layer). */
const actionLabel = (action: SudoApprovalAction): string => approvalActionLabel(action);

// =============================================================================
// Props
// =============================================================================

export interface SudoApprovalCardProps {
  /** The view model driving this dialog. */
  vm: SudoApprovalVM;
  /**
   * Optional callback fired after a request is resolved (allow/deny), so the
   * host can refresh other surfaces. Receives the resolved request id and the
   * chosen action.
   */
  onResolved?: (requestId: number, action: SudoApprovalAction) => void;
}

// =============================================================================
// Component
// =============================================================================

export function SudoApprovalCard(props: SudoApprovalCardProps): JSX.Element {
  // Render tick: bump after each VM mutation so the View re-reads VM getters.
  const [tick, setTick] = createSignal(0);
  const bump = (): void => {
    setTick(n => n + 1);
  };

  // Reactive view over the VM's pending list (re-read on every tick).
  const approvals = (): SudoApproval[] => {
    void tick();
    return props.vm.approvals;
  };

  async function run(requestId: number, action: SudoApprovalAction): Promise<void> {
    await props.vm.submit(requestId, action);
    bump();
    props.onResolved?.(requestId, action);
  }

  function onPasswordInput(requestId: number, value: string): void {
    props.vm.setPassword(requestId, value);
    bump();
  }

  return (
    <div data-testid="sudo-approval-dialog">
      <Show
        when={approvals().length > 0}
        fallback={
          <div class="text-muted py-2 text-xs" data-testid="sudo-approval-empty">
            {format(t`No pending privileged-command requests.`)}
          </div>
        }
      >
        <For each={approvals()}>
          {approval => {
            const requiresPassword = (): boolean => {
              void tick();
              return props.vm.requiresPassword(approval.id);
            };
            const submitting = (): boolean => {
              void tick();
              return props.vm.isSubmitting(approval.id);
            };
            const error = (): string | undefined => {
              void tick();
              return props.vm.getError(approval.id);
            };
            const password = (): string => {
              void tick();
              return props.vm.getPassword(approval.id);
            };
            const canSubmit = (action: SudoApprovalAction): boolean => {
              void tick();
              return props.vm.canSubmit(approval.id, action);
            };

            return (
              <div
                class="mb-3 rounded-lg border border-question-border bg-question-bg px-4 py-3"
                data-testid="sudo-approval-item"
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
                    {format(t`Privileged command approval`)}
                  </span>
                </div>

                {/* Spec framing */}
                <p
                  class="mb-3 text-sm whitespace-pre-wrap break-words text-primary"
                  data-testid="sudo-approval-summary"
                >
                  {sudoRequestSummary(approval)}
                </p>

                {/* Secure password field (only when unarmed) */}
                <Show when={requiresPassword()}>
                  <div class="mb-3">
                    <label
                      class="mb-1 block text-xs font-medium tracking-wider text-muted uppercase"
                      for={`sudo-password-${approval.id}`}
                    >
                      {format(t`Password to arm`)}
                    </label>
                    <input
                      id={`sudo-password-${approval.id}`}
                      type="password"
                      autocomplete="off"
                      value={password()}
                      disabled={submitting()}
                      onInput={e => onPasswordInput(approval.id, e.currentTarget.value)}
                      placeholder={format(t`Enter password to authorize…`)}
                      class="w-full rounded-lg border border-bdr bg-surface-hover px-3 py-2 text-sm text-primary placeholder-muted focus:border-question-edge focus-ring focus:outline-none"
                      data-testid="sudo-approval-password"
                    />
                  </div>
                </Show>

                {/* Error */}
                <Show when={error()}>
                  <p class="mb-2 text-xs text-status-error" data-testid="sudo-approval-error">
                    {error()}
                  </p>
                </Show>

                {/* Actions */}
                <div class="flex flex-wrap gap-2" data-testid="sudo-approval-actions">
                  <For each={['approve', 'approve-session'] as SudoApprovalAction[]}>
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
                        data-testid={`sudo-approval-${action}`}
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
                    data-testid="sudo-approval-deny"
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

export default SudoApprovalCard;
