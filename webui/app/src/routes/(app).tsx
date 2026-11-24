/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */
import { useLocation, useNavigate, type RouteSectionProps } from '@solidjs/router';
import { Show } from 'solid-js';

import { Navbar } from '../components/layout/Navbar';
import { InboxNavigation } from '../components/common/InboxNavigation';
import { AppFrame } from '../components/layout/AppFrame';
import { HOME_PATH } from '../pages/home/config';
import { HostedAuthGate } from '../components/platform/HostedAuthGate';
import { InboxProvider } from '../contexts/InboxContext';
import { createLiveWorkspaceSwitcherServices } from '../lib/workspace-switcher-live';
import { sharedHomeApi } from '../components/sidebar/live-services';
import { treeSearchCompletions } from '../components/sidebar/tree-search';

/**
 * The task details page carries its own top bar (the menu, the priority light,
 * the single breadcrumb, the inbox), so the global navbar is not rendered above
 * it (TDP-AREQ2): two bars with two breadcrumb trails said the same thing
 * twice. `/tasks/<id>` only; `/tasks` and other paths keep the navbar.
 */
const hasOwnTopBar = (pathname: string) =>
  /^\/tasks\/[^/]+/.test(pathname) ||
  // The home and Manager conversation pages share the task page's top bar.
  pathname === HOME_PATH ||
  /^\/c\/[^/]+/.test(pathname) ||
  // The workspace index's browse page (specs/Workspace-Index.md, WSIX-AREQ4).
  /^\/workspaces\/[^/]+\/(issues|areqs)\/?$/.test(pathname);

export default function AppLayout(props: RouteSectionProps) {
  const location = useLocation();
  const navigate = useNavigate();
  const workspaceSwitcher = createLiveWorkspaceSwitcherServices();
  // The shell bar's search, as on the home page: conversations and sessions.
  const search = {
    complete: (query: string) => treeSearchCompletions(sharedHomeApi(), query),
    onSelect: (completion: { id: string }) => navigate(completion.id),
  };
  return (
    <HostedAuthGate>
      <InboxProvider>
        <AppFrame
          navbar={
            <Show when={!hasOwnTopBar(location.pathname)}>
              <Navbar
                inputRequired={<InboxNavigation />}
                workspaceSwitcher={workspaceSwitcher}
                search={search}
              />
            </Show>
          }
        >
          {props.children}
        </AppFrame>
      </InboxProvider>
    </HostedAuthGate>
  );
}
