/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Portal and Admin areas' section tabs (SectionTabsPage,
 * specs/Design-System/WebUI/portal-and-admin.md PORT-2..PORT-5): the current
 * section for a path, and the header the routes and stories render.
 */

import { Route, Router } from '@solidjs/router';
import { cleanup, render, screen, within } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import { SectionTabsPage, activeSectionItem } from '../SectionTabsPage';
import type { PlatformCapabilities } from '../../../contexts/PlatformContext';
import { getAdminNavSections, getPortalNavSections } from '../../../lib/nav-registry';

const HOSTED: PlatformCapabilities = {
  mode: 'hosted',
  auth: true,
  billing: true,
  teams: true,
  managedExecutors: true,
  pdfExport: true,
};

afterEach(cleanup);

describe('activeSectionItem', () => {
  const portal = getPortalNavSections(HOSTED);
  const admin = getAdminNavSections(HOSTED);

  it('matches an exact item on its own path only', () => {
    expect(activeSectionItem(portal, '/portal')?.name).toBe('Dashboard');
    expect(activeSectionItem(portal, '/portal/api-keys')?.name).toBe('API Keys');
    // `/portal/team` is exact: `/portal/team-management` is its own page.
    expect(activeSectionItem(portal, '/portal/team-management')?.name).toBe('Teams');
    expect(activeSectionItem(portal, '/portal/nowhere')).toBeUndefined();
  });

  it('matches a prefix item on its sub-pages', () => {
    expect(activeSectionItem(admin, '/admin/tenants/t-1/api-keys')?.name).toBe('Tenants');
    expect(activeSectionItem(admin, '/admin')?.name).toBe('Dashboard');
  });
});

describe('SectionTabsPage', () => {
  it('renders the area label, one underline tab link per item, and the page', () => {
    const sections = getPortalNavSections(HOSTED);
    render(() => (
      <Router>
        <Route
          path="*"
          component={() => (
            <SectionTabsPage
              label="Portal"
              sections={sections}
              isActive={item => item.name === 'Usage'}
              contentId="portal-main"
            >
              <p>page body</p>
            </SectionTabsPage>
          )}
        />
      </Router>
    ));

    expect(screen.getByRole('heading', { level: 2, name: 'Portal' })).toBeTruthy();
    const nav = screen.getByRole('navigation', { name: 'Portal sections' });
    const links = within(nav).getAllByRole('link');
    expect(links.map(link => link.textContent)).toEqual(
      sections.flatMap(section => section.items.map(item => item.name)),
    );
    for (const link of links) expect(link.classList.contains('tab')).toBe(true);
    expect(links.filter(link => link.getAttribute('aria-current') === 'page')).toEqual([
      within(nav).getByRole('link', { name: 'Usage' }),
    ]);
    // A titled section is a labelled group.
    expect(within(nav).getByRole('group', { name: 'Organization' })).toBeTruthy();
    // Its title is an eyebrow, not a tab: muted small caps, no link.
    const title = within(nav).getAllByTestId('section-tabs-group-title')[0]!;
    expect(title.closest('a')).toBeNull();
    for (const cls of ['uppercase', 'text-muted', 'text-[11px]'])
      expect(title.classList).toContain(cls);
    expect(screen.getByText('page body').closest('#portal-main')).not.toBeNull();
  });
});
