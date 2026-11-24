/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The admin and portal route layouts (routes/admin.tsx, routes/portal.tsx)
 * for the page stories: the story app frame (AppPageFrame: top bar with the
 * page's title, status bar, window-controls safe area) around the same
 * SectionTabsPage the routes render. A story has no route, so it names its
 * current section (`activeNav`); the sections are those of a hosted
 * deployment with every capability, as a tenant or operator of the platform
 * sees them.
 */

import type { JSX } from 'solid-js';

import { StorybookProviders } from './MockProviders';
import { AppPageFrame } from './app-page-frame';
import { SectionTabsPage } from '../components/layout/SectionTabsPage';
import type { PlatformCapabilities } from '../contexts/PlatformContext';
import { getAdminNavSections, getPortalNavSections, type NavSection } from '../lib/nav-registry';

const HOSTED_CAPABILITIES: PlatformCapabilities = {
  mode: 'hosted',
  auth: true,
  billing: true,
  teams: true,
  managedExecutors: true,
  byoExecutors: true,
  orgAccess: true,
  pdfExport: true,
  commercialAnalytics: true,
  promptFeed: true,
  sessionSharingPolicy: true,
  thirdPartyGrants: true,
  experimentalPlugins: true,
};

function SectionPageLayout(props: {
  label: string;
  sections: NavSection[];
  activeNav: string;
  children: JSX.Element;
}): JSX.Element {
  return (
    <StorybookProviders>
      <AppPageFrame title={props.activeNav}>
        <SectionTabsPage
          label={props.label}
          sections={props.sections}
          isActive={item => item.name === props.activeNav}
        >
          {props.children}
        </SectionTabsPage>
      </AppPageFrame>
    </StorybookProviders>
  );
}

/** routes/admin.tsx in a story. */
export const AdminPageLayout = (props: { children: JSX.Element; activeNav?: string }) => (
  <SectionPageLayout
    label="Admin"
    sections={getAdminNavSections(HOSTED_CAPABILITIES)}
    activeNav={props.activeNav ?? 'Dashboard'}
  >
    {props.children}
  </SectionPageLayout>
);

/** routes/portal.tsx in a story. */
export const PortalPageLayout = (props: { children: JSX.Element; activeNav?: string }) => (
  <SectionPageLayout
    label="Portal"
    sections={getPortalNavSections(HOSTED_CAPABILITIES)}
    activeNav={props.activeNav ?? 'Dashboard'}
  >
    {props.children}
  </SectionPageLayout>
);
