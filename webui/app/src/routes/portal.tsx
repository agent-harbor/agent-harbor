/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Tenant Self-Service Portal Layout
 *
 * The root layout of every /portal/* route: the app's shell (top bar with the
 * page's title, status bar, window-controls safe area) around the portal's
 * section tabs and the page, as every other page of the app
 * (specs/Design-System/WebUI/portal-and-admin.md). The tabs are the
 * tenant-scoped sections, filtered by the deployment's capabilities.
 * Unlike the admin dashboard, portal users can only see their own tenant's data.
 */

import { RouteSectionProps, useLocation } from '@solidjs/router';
import { Title, Meta } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { AppShell } from '~/components/layout/AppShell';
import { SectionTabsPage, activeSectionItem } from '~/components/layout/SectionTabsPage';
import { HostedAuthGate } from '~/components/platform/HostedAuthGate';
import { usePlatform } from '~/contexts/PlatformContext';
import { getPortalNavSections } from '~/lib/nav-registry';

export default function PortalLayout(props: RouteSectionProps) {
  const location = useLocation();
  const { capabilities } = usePlatform();

  const sections = () => getPortalNavSections(capabilities());
  const active = () => activeSectionItem(sections(), location.pathname);

  return (
    <>
      <Title>{format(t`Agent Harbor Portal`)}</Title>
      <Meta name="description" content={format(t`Tenant self-service portal for Agent Harbor`)} />

      <HostedAuthGate>
        <AppShell title={active()?.name ?? format(t`Portal`)}>
          <SectionTabsPage
            label={format(t`Portal`)}
            sections={sections()}
            isActive={item => item === active()}
            contentId="portal-main"
          >
            {props.children}
          </SectionTabsPage>
        </AppShell>
      </HostedAuthGate>
    </>
  );
}
