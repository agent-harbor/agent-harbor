/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */
import { useLocation, type RouteSectionProps } from '@solidjs/router';
import { Show } from 'solid-js';

import { Navbar } from '../components/layout/Navbar';
import { InboxNavigation } from '../components/common/InboxNavigation';
import { AppFrame } from '../components/layout/AppFrame';
import { FullScreenExit } from '../components/home/FullScreenExit';
import { DASHBOARD_PATH, HOME_PATH } from '../pages/home/config';
import { HostedAuthGate } from '../components/platform/HostedAuthGate';
import { InboxProvider } from '../contexts/InboxContext';
import {
  loadWorkspaceTemplates as loadTemplates,
  submitWorkspaceTemplate as submitTemplate,
} from '../lib/workspace-switcher-live';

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
  /^\/c\/[^/]+/.test(pathname);

export default function AppLayout(props: RouteSectionProps) {
  const location = useLocation();
  return (
    <HostedAuthGate>
      <InboxProvider>
        <AppFrame
          navbar={
            <Show when={!hasOwnTopBar(location.pathname)}>
              <Navbar
                inputRequired={<InboxNavigation />}
                templatePicker={{ loadTemplates, onSubmit: submitTemplate }}
              />
            </Show>
          }
        >
          {props.children}
          {/* WHOME-AREQ3: the dashboard is the home sidebar's full-screen mode. */}
          <Show when={location.pathname === DASHBOARD_PATH}>
            <FullScreenExit />
          </Show>
        </AppFrame>
      </InboxProvider>
    </HostedAuthGate>
  );
}
