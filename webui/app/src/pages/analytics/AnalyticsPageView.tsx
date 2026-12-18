/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The global Analytics page's View: the Analytics screen at the global tier,
 * then the sections its capabilities allow — commercial analytics, the prompt
 * feed, the plugin activity and the plugin panels — drawn from its ViewModel.
 */

import { Show, type JSX } from 'solid-js';
import { AnalyticsScreen } from '@agent-harbor/webui-shared/components/analytics/AnalyticsScreen';
import { CommercialAnalyticsSections } from '@agent-harbor/webui-shared/components/analytics/CommercialAnalyticsSections';
import { PromptFeedSection } from '@agent-harbor/webui-shared/components/analytics/PromptFeedSection';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import LivePluginActivity from '../../components/plugins/LivePluginActivity';
import LivePluginPanels from '../../components/plugins/LivePluginPanels';
import type { AnalyticsPageVM } from './analytics-page-vm';

export function AnalyticsPageView(props: { vm: AnalyticsPageVM }): JSX.Element {
  const vm = props.vm;
  return (
    <>
      <Show
        when={vm.view()}
        fallback={
          <div class="flex h-full items-center justify-center bg-surface-page text-sm text-muted">
            {format(t`Loading analytics…`)}
          </div>
        }
      >
        <div class="flex h-full flex-col overflow-auto bg-surface-page">
          <AnalyticsScreen
            view={vm.view()!}
            scopes={[{ tier: 'global', label: format(t({ ctx: 'analytics scope' })`Global`) }]}
            onSelectScope={() => undefined}
          />
          <Show when={vm.commercialEnabled() && vm.commercialView()}>
            <div class="px-6 pb-6">
              <CommercialAnalyticsSections view={vm.commercialView()!} />
            </div>
          </Show>
          <Show when={vm.promptFeedEnabled() && vm.promptFeedView()}>
            <div class="px-6 pb-6">
              <PromptFeedSection view={vm.promptFeedView()!} />
            </div>
          </Show>
          <Show when={vm.pluginActivityEnabled()}>
            <div class="px-6 pb-6">
              <LivePluginActivity activityUrl={vm.pluginActivityUrl()} tenant={vm.pluginTenant()} />
            </div>
          </Show>
          <Show when={vm.pluginsEnabled()}>
            <LivePluginPanels
              framesUrl={vm.pluginFramesUrl()}
              eventsUrl={vm.pluginEventsUrl()}
              scopes={[{ tier: 'global', label: format(t({ ctx: 'analytics scope' })`Global`) }]}
              tenant={vm.pluginTenant()}
              {...(vm.pluginPanels ? { transport: vm.pluginPanels } : {})}
            />
          </Show>
        </div>
      </Show>
    </>
  );
}
