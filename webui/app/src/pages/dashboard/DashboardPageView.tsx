/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The dashboard page (specs/WebUI-Testing-Architecture.md, WTA-AREQ9). One View
 * for the three dashboard routes and for the Storybook story: it renders only
 * from its ViewModel and from components.
 */

import { Meta, Title } from '@solidjs/meta';
import { For, Show, Suspense, type JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';
import { PageStatusBar } from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';

import { StatusBarInbox } from '../../components/common/InboxNavigation';
import { DashboardLoading } from '../../components/dashboard/DashboardLoading';
import { BrowserHandoffInbox } from '../../components/inbox/BrowserHandoffInbox';
import LivePluginInbox from '../../components/plugins/LivePluginInbox';
import { SessionCardServicesProvider } from '../../contexts/SessionCardServicesContext';
import { TaskFeed } from '../../components/task-feed/TaskFeed';
import type { DashboardPageVM } from './dashboard-page-vm';

export function DashboardPageView(props: { vm: DashboardPageVM }) {
  const vm = props.vm;
  return (
    <>
      <Title>
        {format(
          t({ comment: 'The browser tab title of the dashboard.' })`Agent Harbor — Dashboard`,
        )}
      </Title>
      <Meta
        name="description"
        content={format(t`Create and manage AI agent coding sessions with real-time monitoring`)}
      />
      {/* Experimental: with the flag off no plugin inbox runtime is loaded, no
          stream is opened and no card is rendered, so the default dashboard is
          unchanged. */}
      <Show when={vm.pluginInbox?.enabled()}>
        <LivePluginInbox
          inboxUrl={vm.pluginInbox!.inboxUrl()}
          eventsUrl={vm.pluginInbox!.eventsUrl()}
          tenant={vm.pluginInbox!.tenant()}
          {...(vm.pluginInbox!.transport ? { transport: vm.pluginInbox!.transport } : {})}
        />
      </Show>
      {/* Org-Team OT4: the team switcher, rendered only when the user belongs to
          teams. Selecting an option scopes the dashboard to that team. */}
      <Show when={vm.teamSwitcher()}>
        {switcher => (
          <nav aria-label={format(t`Team switcher`)} data-testid="team-switcher">
            <Show when={switcher().allowAll}>
              <button
                type="button"
                data-testid="team-option"
                aria-pressed={!switcher().active}
                onClick={() => switcher().select(undefined)}
              >
                {format(t`All teams`)}
              </button>
            </Show>
            <For each={switcher().options}>
              {team => (
                <button
                  type="button"
                  data-testid="team-option"
                  data-team-id={team.id}
                  aria-pressed={switcher().active === team.id}
                  onClick={() => switcher().select(team.id)}
                  dir="auto"
                >
                  {team.label}
                </button>
              )}
            </For>
          </nav>
        )}
      </Show>
      {/* BRW-AREQ2: a browser handoff waiting for the person, with its live
          page behind the daemon's authenticated proxy. Nothing renders while
          none waits. */}
      <Show when={vm.browserHandoffs}>
        {handoffs => (
          <BrowserHandoffInbox fetcher={handoffs().list} responder={handoffs().respond} />
        )}
      </Show>
      {/* `vm.ready()` reads the routes' async resources, and a pending read suspends
          the nearest boundary. Without this one that is the app's root boundary,
          which has no fallback: the whole page, header included, stayed blank
          until the slowest read (the task list) settled. Here only the feed waits. */}
      <Suspense fallback={<DashboardLoading />}>
        <Show when={vm.ready()} fallback={<DashboardLoading />}>
          <SessionCardServices vm={vm}>
            <TaskFeed
              initialTasks={vm.tasks()!}
              initialSessions={vm.sessions()!}
              initialDrafts={vm.drafts()!}
              {...(vm.availableModels() ? { availableModels: vm.availableModels()! } : {})}
              {...(vm.repositoryCatalog ? { repositoryCatalog: vm.repositoryCatalog } : {})}
              onDraftTaskCreated={vm.onDraftTaskCreated}
            />
          </SessionCardServices>
        </Show>
      </Suspense>
      {/* The one-line status bar of the home and task pages (TDP-AREQ21;
          operator, 2026-11-21): in the app frame's footer, New conversation
          and All shortcuts, the focused element's hints, and the inbox's
          bell, Prev and Next; the inbox draws nothing without the app's
          InboxProvider (tests). */}
      <PageStatusBar
        testId="dashboard-status-bar"
        label={format(t({ ctx: 'status bar' })`Status`)}
        trailing={<StatusBarInbox />}
      />
    </>
  );
}

/** Provides the services' event subscription and diff read to the session cards, for those the services name. */
function SessionCardServices(props: { vm: DashboardPageVM; children: JSX.Element }) {
  return (
    <SessionCardServicesProvider
      services={{
        ...(props.vm.events ? { subscribe: props.vm.events } : {}),
        ...(props.vm.diffSession ? { diffSession: props.vm.diffSession } : {}),
        ...(props.vm.createShare ? { createShare: props.vm.createShare } : {}),
      }}
    >
      {props.children}
    </SessionCardServicesProvider>
  );
}
