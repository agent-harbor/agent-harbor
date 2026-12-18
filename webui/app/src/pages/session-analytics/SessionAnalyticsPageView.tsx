/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Session Analytics page (Session-Analytics M5): the full Analytics
 * screen (per-session, per-project and global metric views) for the selected
 * scope, rendered from its page ViewModel.
 */

import { Show, type JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { AnalyticsScreen } from '@agent-harbor/webui-shared/components/analytics/AnalyticsScreen';
import type { SessionAnalyticsPageVM } from './session-analytics-page-vm';

export function SessionAnalyticsPageView(props: { vm: SessionAnalyticsPageVM }): JSX.Element {
  return (
    <Show
      when={props.vm.view()}
      fallback={
        <div
          class="flex h-full items-center justify-center bg-surface-page text-sm text-muted"
          data-testid="session-analytics-loading"
        >
          {format(t`Loading analytics…`)}
        </div>
      }
    >
      {view => (
        <AnalyticsScreen
          view={view()}
          scopes={props.vm.scopes()}
          onSelectScope={tier => props.vm.selectScope(tier)}
        />
      )}
    </Show>
  );
}
