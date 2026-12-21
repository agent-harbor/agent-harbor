/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page over the home fixture, in the app frame: the one place the
 * page stories build it (Home.stories.tsx), so every story is the same page.
 */

import { createSignal } from 'solid-js';

import type { ChangesApi } from '../../components/changes-sidebar/changes-api';
import type { ChatHistorySessionItemDto } from '../../pages/task-details/history-types';
import { createMockChangesApi } from '../../stand-ins/changes';
import { createStandInWorkspaceSidebarServices } from '../../stand-ins/sidebar';
import { createFixtureHomeApi } from '../../stand-ins/home';
import { createStandInSessionSearch } from '../../stand-ins/session-search';
import { createHomePageVM } from '../../pages/home/home-page-vm';
import { HomePageView } from '../../pages/home/HomePageView';
import type { HomeApi, HomeFleetServices, HomeLaunchServices } from '../../pages/home/services';
import {
  createStandInHomeFleetServices,
  createStandInTaskTelemetry,
  type StandInTaskTelemetry,
} from '../../stand-ins/home-fleet';
import { createFixtureLaunch } from '../../stand-ins/home-launch';
import { getAppMenuSections } from '../../lib/nav-registry';
import type { WorkspaceSwitcherServices } from '../../viewmodel/workspace-switcher-services';
import { standInServices } from '../../stand-ins';
import { AppPageFrame } from '../app-page-frame';
import { StorybookProviders } from '../MockProviders';
import { createFakeWorkspaceSwitcher } from '../../stand-ins/workspaces';
import { LOCAL_CAPABILITIES } from '../../stand-ins/capabilities';
import {
  createStandInComposerAutocomplete,
  type StandInComposerAutocompleteOptions,
} from '../../stand-ins/composer-autocomplete';

export interface HomePageOptions {
  conversationId?: string;
  api?: Partial<HomeApi>;
  notice?: string;
  /** `null`: no changes service (the placeholder); absent: the changes stand-in. */
  changes?: ChangesApi | null;
  /** The sidebar maximized at first; the toggles' double click maximizes and restores either one. */
  expanded?: 'left' | 'right';
  /** The History group's entries; absent: the stand-in's. */
  history?: ChatHistorySessionItemDto[];
  /** The breadcrumb's workspace switcher; absent: `createFakeWorkspaceSwitcher()`. */
  workspaceSwitcher?: WorkspaceSwitcherServices;
  /** The composer's completion stand-in's options (WAC-AREQ6). */
  autocomplete?: StandInComposerAutocompleteOptions;
  /** A coding task's launch (POP-29); `null`: not offered; absent: `createFixtureLaunch()`. */
  launch?: HomeLaunchServices | null;
  /** Fleet sidebar services; `null`: pulse-only fallback; absent: `createStandInHomeFleetServices()`. */
  fleet?: HomeFleetServices | null;
  /** Optional task SSE + resource metrics telemetry stand-in for launched rows. */
  telemetry?: StandInTaskTelemetry;
}

/** The page over the fixture; following a conversation link stays in the story. */
export function page(opts: HomePageOptions = {}) {
  const [conversationId, setConversationId] = createSignal(opts.conversationId);
  const navigate = (path: string) => {
    const match = /^\/c\/(.+)$/.exec(path);
    if (match) setConversationId(decodeURIComponent(match[1]!));
    else if (path === '/home' || path === '/') setConversationId(undefined);
  };
  // One fixture behind the page and its sidebar: a conversation started shows in the tree.
  const api = { ...createFixtureHomeApi(), ...opts.api };
  const telemetry = opts.telemetry ?? createStandInTaskTelemetry();
  const vm = createHomePageVM(
    standInServices({
      api,
      navigate,
      // The left sidebar's stand-in, the very one the task page's stories inject.
      sidebar: createStandInWorkspaceSidebarServices({
        tree: api,
        navigate,
        pollMs: 2_000,
        ...(opts.history
          ? { readHistory: async () => ({ ok: true as const, items: opts.history! }) }
          : {}),
      }),
      pollMs: 2_000,
      models: () => ['claude-opus', 'gpt-5'],
      // The composer's completion: the stand-in workspace (WAC-AREQ2).
      autocomplete: createStandInComposerAutocomplete(opts.autocomplete),
      // The same menu the app's top bar shows, over the task page stories' capabilities.
      menuSections: () => getAppMenuSections(LOCAL_CAPABILITIES),
      ...(opts.notice ? { notice: opts.notice } : {}),
      // The right sidebar's stand-in: live fleet dashboard on new conversation,
      // changes sidebar inside an existing conversation.
      ...(opts.changes === null
        ? {}
        : { changes: opts.changes ?? createMockChangesApi({ latencyMs: 120 }) }),
      ...(opts.fleet === null ? {} : { fleet: opts.fleet ?? createStandInHomeFleetServices() }),
      workspaceSwitcher: opts.workspaceSwitcher ?? createFakeWorkspaceSwitcher(),
      // The top bar search box: the stand-in session index (HSS4).
      search: createStandInSessionSearch(),
      ...(opts.launch === null ? {} : { launch: opts.launch ?? createFixtureLaunch() }),
      subscribeSessionEvents: telemetry.subscribeSessionEvents,
      getSessionResourceMetrics: telemetry.getSessionResourceMetrics,
    }),
    { conversationId, ...(opts.expanded ? { expanded: opts.expanded } : {}) },
  );
  return (
    <StorybookProviders>
      <AppPageFrame navbar={false}>
        <HomePageView vm={vm} />
      </AppPageFrame>
    </StorybookProviders>
  );
}
