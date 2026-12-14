/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The account limits page (`/portal/account-limits`,
 * specs/Account-Limits-Dashboard.md § WebUI dashboard): the one adaptive
 * dashboard in every data state, the error banner, or the sign-in notice
 * when this window is not signed in to the daemon; rendered from its page
 * ViewModel. A `#<account_id>` link's card is scrolled to once it is drawn.
 */

import { createEffect, Show, type JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { scrollIntoView } from '@agent-harbor/webui-shared/lib/motion';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';

import { AccountLimitsDashboard } from '../../components/portal';
import { SIGN_IN_COMMAND } from '../../lib/chat-history-access';
import type { AccountLimitsPageVM } from './account-limits-page-vm';

export function AccountLimitsPageView(props: { vm: AccountLimitsPageVM }): JSX.Element {
  let scrolledTo: string | null = null;
  createEffect(() => {
    const target = props.vm.focusAccountId();
    // Tracks the model (rebuilt every second, and on a filter change) as
    // before; no row exists while it is a placeholder.
    if (props.vm.model().placeholder !== null || target === null || target === scrolledTo) return;
    // After this render, so the card exists. An account the page does not
    // list (removed from the registry, or filtered out) is not scrolled to.
    queueMicrotask(() => {
      const card = document.getElementById(target);
      if (card === null) return;
      scrolledTo = target;
      scrollIntoView(card, { block: 'center' });
      card.focus({ preventScroll: true });
    });
  });

  return (
    <div class="space-y-6" data-testid="account-limits-page">
      <div>
        <h2 class="text-xl font-semibold text-heading">{format(t`Agent account limits`)}</h2>
        <p class="mt-1 text-sm text-secondary">
          {format(
            t`Usage-limit windows, reset times and credential expiry for every agent account.`,
          )}
        </p>
      </div>

      <Show when={props.vm.status() === 'sign-in'}>
        <div
          role="status"
          data-testid="account-limits-sign-in-required"
          class={`rounded-lg border ${SESSION_CARD_SURFACE} px-4 py-3 text-sm text-secondary`}
        >
          <p class="font-medium text-primary">{format(t`Sign in to see your account limits`)}</p>
          <p class="mt-1">
            {format(
              t`This window is not signed in to the Agent Harbor daemon, so it cannot show your accounts. To open a signed-in window, run this command in a terminal:`,
            )}{' '}
            <code class="font-mono" dir="ltr">
              {SIGN_IN_COMMAND}
            </code>
          </p>
        </div>
      </Show>

      <Show when={props.vm.error()}>
        <div
          role="alert"
          class="rounded-lg border border-status-error/30 bg-status-error/10 px-4 py-2 text-xs text-status-error"
          data-testid="account-limits-error"
        >
          {(() => {
            const reason = props.vm.error() ?? '';
            return format(t`Could not read the account limits: ${reason}`);
          })()}
        </div>
      </Show>

      {/*
          One adaptive layout (spec § WebUI dashboard, "One adaptive
          layout"): the dashboard is drawn in every data state, loading and
          an unreadable list included; only its banners, lines, cells and
          the table body's placeholder change. The sign-in notice is not a
          data state: it is the page's gate, and shows instead.
        */}
      <Show when={props.vm.status() !== 'sign-in'}>
        <AccountLimitsDashboard
          model={props.vm.model()}
          sort={props.vm.sort()}
          onSortChange={next => props.vm.setSort(next)}
          filters={props.vm.filters()}
          onFiltersChange={next => props.vm.setFilters(next)}
          live={props.vm.live()}
          focusAccountId={props.vm.focusAccountId()}
          onRefresh={accountId => props.vm.refreshAccount(accountId)}
          onRefreshAll={() => props.vm.refreshAll()}
          refreshAll={props.vm.refreshAllModel()}
        />
      </Show>
    </div>
  );
}
