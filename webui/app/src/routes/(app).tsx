/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */
import { useLocation, type RouteSectionProps } from '@solidjs/router';

import { AppShell } from '../components/layout/AppShell';
import { HOME_PATH } from '../pages/home/config';
import { HostedAuthGate } from '../components/platform/HostedAuthGate';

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
  return (
    <HostedAuthGate>
      <AppShell navbar={!hasOwnTopBar(location.pathname)}>{props.children}</AppShell>
    </HostedAuthGate>
  );
}
