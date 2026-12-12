/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Admin Dashboard Layout
 *
 * The root layout of every /admin/* route: the app's shell (top bar with the
 * page's title, status bar, window-controls safe area) around the admin
 * plane's section tabs and the page, as every other page of the app
 * (specs/Design-System/WebUI/portal-and-admin.md).
 */

import { RouteSectionProps, useLocation } from '@solidjs/router';
import { Title, Meta } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { AppShell } from '~/components/layout/AppShell';
import { SectionTabsPage, activeSectionItem } from '~/components/layout/SectionTabsPage';
import { HostedAuthGate } from '~/components/platform/HostedAuthGate';
import { HostedOnlyRoute } from '~/components/platform/HostedOnlyRoute';
import { usePlatform } from '~/contexts/PlatformContext';
import { getAdminNavSections } from '~/lib/nav-registry';

export default function AdminLayout(props: RouteSectionProps) {
  const location = useLocation();
  const { capabilities } = usePlatform();

  const sections = () => getAdminNavSections(capabilities());
  const active = () => activeSectionItem(sections(), location.pathname);

  return (
    <>
      <Title>{format(t`Agent Harbor Admin`)}</Title>
      <Meta
        name="description"
        content={format(t`Admin dashboard for managing Agent Harbor multi-tenant deployment`)}
      />

      {/* Self-Hosted-Fleet M14: the admin plane exists only in a hosted
          deployment; an open-source server says so instead of rendering
          pages whose endpoints it does not serve. */}
      <HostedOnlyRoute areaLabel={format(t`The admin dashboard`)}>
        <HostedAuthGate requireAdmin>
          <AppShell title={active()?.name ?? format(t`Admin`)}>
            <SectionTabsPage
              label={format(t`Admin`)}
              sections={sections()}
              isActive={item => item === active()}
              contentId="admin-main"
            >
              {props.children}
            </SectionTabsPage>
          </AppShell>
        </HostedAuthGate>
      </HostedOnlyRoute>
    </>
  );
}
