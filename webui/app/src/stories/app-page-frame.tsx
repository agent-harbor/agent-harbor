/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A page story's frame: the production {@link AppShellView} (the AppFrame and
 * the shell's one top bar, as `routes/(app).tsx`, `routes/portal.tsx` and
 * `routes/admin.tsx` render every page through `AppShell`) over the
 * stand-ins: the story workspaces with their counters for the crumb, the
 * search box over the stand-in session index, the stand-in tree in the left
 * sidebar (open by default on every page, WUI-SH-10) and the stand-in inbox.
 * Wrap it in `StorybookProviders`.
 */

import type { JSX } from 'solid-js';

import { AppShellView } from '../components/layout/AppShell';
import type { InboxItem } from '@agent-harbor/rest-client';
import { createStandInExecutorSummary } from '../stand-ins/executors';
import { createStandInSessionSearch } from '../stand-ins/session-search';
import { createSessionsSearchSource } from '@agent-harbor/webui-shared/lib/session-search-results';
import { FakeInboxProvider, type StandInInboxOptions } from '../stand-ins/inbox';
import { createStandInWorkspaceSidebarServices } from '../stand-ins/sidebar';
import { createFakeWorkspaceSwitcher } from '../stand-ins/workspaces';
import type { CallsServices } from '../lib/voice/calls/rings';
import type { AnsweredCallServices } from '../lib/voice/calls/answered';

export function AppPageFrame(props: {
  children: JSX.Element;
  /** The page's title in the bar's crumbs (a story's location has no route). */
  title?: string;
  /** False for a page that carries its own top bar, as the `(app)` layout decides. */
  navbar?: boolean;
  /** The stand-in inbox's items; absent: its default items. */
  inboxItems?: InboxItem[];
  /** How the stand-in inbox's read goes (loading, failed, a server not read). */
  inbox?: StandInInboxOptions;
  /** The calls stand-in's services: the shell rings from them (WCALL-AREQ1); absent: no ring. */
  calls?: CallsServices;
  /** The answered call's stand-in services: an answer opens the call panel (WCALL-AREQ4). */
  answeredCalls?: AnsweredCallServices;
}): JSX.Element {
  // One executor-summary service for the shell: its top bar's executor
  // button and its sidebar's fleet pulse read the same stand-in fleet.
  const executors = createStandInExecutorSummary();
  // The bar's search box over the stand-in session index (HSS4).
  const sessionSearch = createStandInSessionSearch();
  return (
    <FakeInboxProvider
      {...(props.inboxItems ? { items: props.inboxItems } : {})}
      {...(props.inbox ? { options: props.inbox } : {})}
    >
      <AppShellView
        {...(props.navbar === undefined ? {} : { navbar: props.navbar })}
        title={props.title}
        workspaceSwitcher={createFakeWorkspaceSwitcher()}
        search={{
          sources: [createSessionsSearchSource(sessionSearch.searchSessions)],
          values: sessionSearch.values,
          navigate: () => {},
        }}
        executors={executors}
        sidebar={createStandInWorkspaceSidebarServices({ executors })}
        {...(props.calls ? { calls: props.calls } : {})}
        {...(props.answeredCalls ? { answeredCalls: props.answeredCalls } : {})}
      >
        {props.children}
      </AppShellView>
    </FakeInboxProvider>
  );
}
