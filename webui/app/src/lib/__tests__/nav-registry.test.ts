/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, it, expect } from 'vitest';
import type { PlatformCapabilities } from '~/contexts/PlatformContext';
import {
  getPortalNavSections,
  getAdminNavSections,
  getAppMenuSections,
  getHomePinnedPortalNavItems,
  getHomePortalNavItems,
  getHomePortalNavSections,
  HOME_PORTAL_EXCLUDED_HREFS,
} from '~/lib/nav-registry';

const ALL_FALSE: PlatformCapabilities = {
  mode: 'local',
  auth: false,
  billing: false,
  teams: false,
  managedExecutors: false,
  pdfExport: false,
};

const ALL_TRUE: PlatformCapabilities = {
  mode: 'hosted',
  auth: true,
  billing: true,
  teams: true,
  managedExecutors: true,
  byoExecutors: true,
  pdfExport: true,
};

const TEAMS_AND_BILLING: PlatformCapabilities = {
  mode: 'self_hosted',
  auth: true,
  billing: true,
  teams: true,
  managedExecutors: false,
  pdfExport: false,
};

describe('getPortalNavSections', () => {
  it('returns only core sections with all-false capabilities', () => {
    const sections = getPortalNavSections(ALL_FALSE);

    // Should have exactly one section (core, no title)
    expect(sections.length).toBe(1);
    expect(sections[0]!.title).toBeNull();

    // Core section should not contain items that require platform features
    const itemNames = sections[0]!.items.map(i => i.name);
    // Self-Hosted-Fleet M14: the hosted-only pages are hidden outside a
    // hosted deployment (their routes show the not-available page).
    expect(itemNames).not.toContain('Dashboard');
    expect(itemNames).not.toContain('API Keys');
    expect(itemNames).not.toContain('Usage');
    expect(itemNames).not.toContain('Support');
    // AL5: the account limits dashboard is served by the local daemon.
    expect(itemNames).toContain('Account limits');
    expect(itemNames).toContain('Credentials');
    expect(itemNames).toContain('Documentation');

    // The Invoices page requires 'billing', so it is filtered out
    expect(itemNames).not.toContain('Invoices');

    // Platform sections should not appear
    const sectionTitles = sections.map(s => s.title);
    expect(sectionTitles).not.toContain('Organization');
    expect(sectionTitles).not.toContain('Billing');
  });

  it('returns core + Organization + Billing sections when teams and billing are true', () => {
    const sections = getPortalNavSections(TEAMS_AND_BILLING);

    const sectionTitles = sections.map(s => s.title);
    expect(sectionTitles).toContain(null); // core
    expect(sectionTitles).toContain('Organization');
    expect(sectionTitles).toContain('Billing');

    // Organization section should have Team and Settings
    const orgSection = sections.find(s => s.title === 'Organization');
    expect(orgSection).toBeDefined();
    const orgItemNames = orgSection!.items.map(i => i.name);
    expect(orgItemNames).toContain('Members');
    expect(orgItemNames).toContain('Settings');

    // Billing is independent from the executor section.
    const billingSection = sections.find(s => s.title === 'Billing');
    expect(billingSection).toBeDefined();
    const billingItemNames = billingSection!.items.map(i => i.name);
    expect(billingItemNames).toContain('Subscription');
    expect(billingItemNames).toContain('Invoices');
    expect(billingItemNames).not.toContain('Executors');
  });

  it('repeats no label in the section row: no tab shares a name with another or with a group', () => {
    const sections = getPortalNavSections({ ...ALL_TRUE, orgAccess: true });
    const labels = [
      ...sections.flatMap(section => (section.title ? [section.title] : [])),
      ...sections.flatMap(section => section.items.map(item => item.name)),
    ];
    expect(new Set(labels).size).toBe(labels.length);
  });

  it('includes all items when all capabilities are true', () => {
    const sections = getPortalNavSections(ALL_TRUE);

    const allItems = sections.flatMap(s => s.items);
    const allNames = allItems.map(i => i.name);

    expect(allNames).toContain('Dashboard');
    expect(allNames).toContain('Invoices');
    expect(allNames).toContain('Members');
    expect(allNames).toContain('Settings');
    expect(allNames).toContain('Subscription');
    expect(allNames).toContain('Executors');
  });

  it('exposes BYO executors without billing or managed capacity', () => {
    const sections = getPortalNavSections({
      ...ALL_FALSE,
      mode: 'hosted',
      auth: true,
      byoExecutors: true,
    });

    const compute = sections.find(section => section.title === 'Compute');
    expect(compute?.items.map(item => item.name)).toEqual(['Executors']);
    expect(sections.some(section => section.title === 'Billing')).toBe(false);
  });

  it('filters out individual items with unmet requires', () => {
    // Only billing enabled, not teams or managedExecutors
    const caps: PlatformCapabilities = {
      mode: 'self_hosted',
      auth: true,
      billing: true,
      teams: false,
      managedExecutors: false,
      pdfExport: false,
    };
    const sections = getPortalNavSections(caps);

    // Organization section requires 'teams', should be gone
    const sectionTitles = sections.map(s => s.title);
    expect(sectionTitles).not.toContain('Organization');

    // Billing section should exist but without Executors
    const billingSection = sections.find(s => s.title === 'Billing');
    expect(billingSection).toBeDefined();
    const billingNames = billingSection!.items.map(i => i.name);
    expect(billingNames).toContain('Subscription');
    expect(billingNames).not.toContain('Executors');
  });
});

describe('getAdminNavSections', () => {
  it('returns only core admin sections with all-false capabilities', () => {
    const sections = getAdminNavSections(ALL_FALSE);

    expect(sections.length).toBe(1);
    expect(sections[0]!.title).toBeNull();

    const itemNames = sections[0]!.items.map(i => i.name);
    expect(itemNames).toContain('Dashboard');
    expect(itemNames).toContain('Tenants');
    expect(itemNames).toContain('Audit Logs');
    // No admin Settings page: its form saved nothing (portal-and-admin PORT-5b).
    expect(itemNames).not.toContain('Settings');
  });

  it('includes Platform section when billing is true', () => {
    const sections = getAdminNavSections(ALL_TRUE);

    const sectionTitles = sections.map(s => s.title);
    expect(sectionTitles).toContain('Platform');

    const platformSection = sections.find(s => s.title === 'Platform');
    expect(platformSection).toBeDefined();
    const names = platformSection!.items.map(i => i.name);
    expect(names).toContain('Customers');
    expect(names).toContain('Revenue');
    expect(names).toContain('Executors');
  });

  it('filters platform items based on individual requires', () => {
    // billing true but managedExecutors false
    const caps: PlatformCapabilities = {
      mode: 'hosted',
      auth: true,
      billing: true,
      teams: true,
      managedExecutors: false,
      pdfExport: false,
    };
    const sections = getAdminNavSections(caps);

    const platformSection = sections.find(s => s.title === 'Platform');
    expect(platformSection).toBeDefined();
    const names = platformSection!.items.map(i => i.name);
    expect(names).toContain('Customers');
    expect(names).toContain('Revenue');
    expect(names).not.toContain('Executors');
  });
});

/**
 * Every combination of the capabilities the portal navigation reads, in each
 * deployment mode: the home screen's portal entries must equal the sidebar's
 * (AL47 § "Portal navigation from the home screen", the gating rule).
 */
function everyCapabilitySet(): PlatformCapabilities[] {
  const flags = ['billing', 'teams', 'managedExecutors', 'byoExecutors', 'orgAccess'] as const;
  const sets: PlatformCapabilities[] = [];
  for (const mode of ['local', 'self_hosted', 'hosted'] as const) {
    for (let bits = 0; bits < 1 << flags.length; bits++) {
      const capabilities: PlatformCapabilities = { ...ALL_FALSE, mode, auth: mode !== 'local' };
      flags.forEach((flag, index) => {
        capabilities[flag] = (bits & (1 << index)) !== 0;
      });
      sets.push(capabilities);
    }
  }
  return sets;
}

const hrefs = (items: { href: string }[]) => items.map(item => item.href);
const sidebarItems = (capabilities: PlatformCapabilities) =>
  getPortalNavSections(capabilities).flatMap(section => section.items);

describe('home screen portal navigation (AL46, AL47)', () => {
  it('local mode offers exactly the pages the local sidebar shows', () => {
    expect(hrefs(getHomePortalNavItems(ALL_FALSE))).toEqual([
      '/portal/credentials',
      '/portal/account-limits',
      '/portal/docs',
    ]);
  });

  it('a hosted deployment with every capability offers every portal page', () => {
    expect(hrefs(getHomePortalNavItems(ALL_TRUE))).toEqual([
      '/portal',
      '/portal/api-keys',
      '/portal/credentials',
      '/portal/account-limits',
      '/portal/usage',
      '/portal/docs',
      '/portal/support',
      '/portal/team',
      '/portal/team-management',
      '/portal/settings',
      '/portal/executors',
      '/portal/billing',
      '/portal/subscription',
      '/portal/marketplace',
    ]);
    // `orgAccess` is not in ALL_TRUE; with it the org editor joins too.
    expect(hrefs(getHomePortalNavItems({ ...ALL_TRUE, orgAccess: true }))).toContain(
      '/portal/org-config',
    );
  });

  it('self-hosted with teams and billing shows the gated pages but no hosted-only one', () => {
    const shown = hrefs(getHomePortalNavItems(TEAMS_AND_BILLING));
    expect(shown).toEqual(
      expect.arrayContaining([
        '/portal/billing',
        '/portal/team',
        '/portal/team-management',
        '/portal/settings',
        '/portal/subscription',
        '/portal/marketplace',
      ]),
    );
    for (const hostedOnly of ['/portal', '/portal/api-keys', '/portal/usage', '/portal/support']) {
      expect(shown).not.toContain(hostedOnly);
    }
  });

  it('shows exactly what the sidebar shows, in its order and sections, under every capability set', () => {
    const sets = everyCapabilitySet();
    expect(sets).toHaveLength(96);
    for (const capabilities of sets) {
      expect(getHomePortalNavSections(capabilities)).toEqual(
        getPortalNavSections(capabilities)
          .map(section => ({
            ...section,
            items: section.items.filter(item => !HOME_PORTAL_EXCLUDED_HREFS.includes(item.href)),
          }))
          .filter(section => section.items.length > 0),
      );
      // Never a link the sidebar would not show.
      const sidebar = sidebarItems(capabilities);
      for (const item of getHomePortalNavItems(capabilities)) {
        expect(sidebar).toContainEqual(item);
      }
      // And with no exclusion, nothing the sidebar shows is missing.
      expect(hrefs(getHomePortalNavItems(capabilities))).toEqual(
        hrefs(sidebar).filter(href => !HOME_PORTAL_EXCLUDED_HREFS.includes(href)),
      );
    }
  });

  it('pins Account limits as a direct link under every capability set', () => {
    for (const capabilities of everyCapabilitySet()) {
      const pinned = getHomePinnedPortalNavItems(capabilities);
      expect(hrefs(pinned)).toEqual(['/portal/account-limits']);
      expect(pinned[0]?.name).toBe('Account limits');
      expect(getHomePortalNavItems(capabilities)).toContainEqual(pinned[0]);
    }
  });
});

describe('getAppMenuSections (TDP-AREQ8)', () => {
  const LOCAL_CAPS = {
    mode: 'local',
    auth: false,
    billing: false,
    teams: false,
    managedExecutors: false,
    pdfExport: false,
  } as const;

  it('tdp_areq8_app_menu_has_the_app_destinations_then_the_portal_pages', () => {
    const sections = getAppMenuSections(LOCAL_CAPS);
    const names = sections.flatMap(section => section.items.map(item => item.name));
    expect(names.slice(0, 4)).toEqual(['Dashboard', 'Analytics', 'Org & Heartbeat', 'Settings']);
    expect(names).toContain('Account limits');
    // The call history (WCALL-AREQ7), after the app's own four.
    expect(names[4]).toBe('Calls');
    expect(sections.flatMap(s => s.items).find(i => i.name === 'Calls')?.href).toBe('/calls');
    expect(sections.find(section => section.title === 'Portal')).toBeTruthy();
  });

  it('tdp_areq8_app_menu_follows_the_portal_navigation_so_a_new_page_appears_without_edits', () => {
    const portalHrefs = getHomePortalNavItems(LOCAL_CAPS).map(item => item.href);
    const menuHrefs = getAppMenuSections(LOCAL_CAPS).flatMap(section =>
      section.items.map(item => item.href),
    );
    for (const href of portalHrefs) expect(menuHrefs).toContain(href);
  });
});
