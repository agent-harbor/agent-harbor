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
 * sees them: the platform context is fixed to those capabilities, and the
 * admin and portal APIs are the stand-ins (`stand-ins/admin.ts`,
 * `stand-ins/portal.ts`) the pages' components read through their providers.
 */

import type { JSX } from 'solid-js';

import { StorybookProviders } from './MockProviders';
import { AppPageFrame } from './app-page-frame';
import { SectionTabsPage } from '../components/layout/SectionTabsPage';
import { getAdminNavSections, getPortalNavSections, type NavSection } from '../lib/nav-registry';
import { FixedPlatformProvider } from '../contexts/PlatformContext';
import { AdminApiProvider } from '../services/admin/context';
import { PortalApiProvider } from '../services/portal/context';
import { createStandInAdminApi } from '../stand-ins/admin';
import { HOSTED_CAPABILITIES } from '../stand-ins/capabilities';
import { createStandInPortalApi, type StandInPortalOptions } from '../stand-ins/portal';

function SectionPageLayout(props: {
  label: string;
  portal?: StandInPortalOptions;
  sections: NavSection[];
  activeNav: string;
  children: JSX.Element;
}): JSX.Element {
  return (
    <StorybookProviders>
      <FixedPlatformProvider capabilities={HOSTED_CAPABILITIES}>
        <AdminApiProvider api={createStandInAdminApi()}>
          <PortalApiProvider api={createStandInPortalApi(props.portal)}>
            <AppPageFrame title={props.activeNav}>
              <SectionTabsPage
                label={props.label}
                sections={props.sections}
                isActive={item => item.name === props.activeNav}
              >
                {props.children}
              </SectionTabsPage>
            </AppPageFrame>
          </PortalApiProvider>
        </AdminApiProvider>
      </FixedPlatformProvider>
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
export const PortalPageLayout = (props: {
  children: JSX.Element;
  activeNav?: string;
  /** The stand-in portal API's options (the API keys page's states). */
  portal?: StandInPortalOptions;
}) => (
  <SectionPageLayout
    {...(props.portal ? { portal: props.portal } : {})}
    label="Portal"
    sections={getPortalNavSections(HOSTED_CAPABILITIES)}
    activeNav={props.activeNav ?? 'Dashboard'}
  >
    {props.children}
  </SectionPageLayout>
);
