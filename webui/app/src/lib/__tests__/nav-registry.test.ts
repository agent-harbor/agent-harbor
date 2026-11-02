/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, it, expect } from 'vitest';
import type { PlatformCapabilities } from '~/contexts/PlatformContext';
import {
  getPortalNavSections,
  getAdminNavSections,
  getHomePortalNavItems,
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

    // Billing item in core section requires 'billing', so it should be filtered out
    expect(itemNames).not.toContain('Billing');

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
    expect(orgItemNames).toContain('Team');
    expect(orgItemNames).toContain('Settings');

    // Billing is independent from the executor section.
    const billingSection = sections.find(s => s.title === 'Billing');
    expect(billingSection).toBeDefined();
    const billingItemNames = billingSection!.items.map(i => i.name);
    expect(billingItemNames).toContain('Subscription');
    expect(billingItemNames).not.toContain('Executors');
  });

  it('includes all items when all capabilities are true', () => {
    const sections = getPortalNavSections(ALL_TRUE);

    const allItems = sections.flatMap(s => s.items);
    const allNames = allItems.map(i => i.name);

    expect(allNames).toContain('Dashboard');
    expect(allNames).toContain('Billing');
    expect(allNames).toContain('Team');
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
    expect(itemNames).toContain('Settings');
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

describe('getHomePortalNavItems (AL46)', () => {
  it('links the account limits page from the home screen under every capability set', () => {
    for (const capabilities of [ALL_FALSE, ALL_TRUE, TEAMS_AND_BILLING]) {
      const items = getHomePortalNavItems(capabilities);
      expect(items.map(item => item.href)).toEqual(['/portal/account-limits']);
      expect(items[0]?.name).toBe('Account limits');
    }
  });

  it('takes each item from the portal navigation, so name, icon and gates agree', () => {
    const portalItems = getPortalNavSections(ALL_TRUE).flatMap(section => section.items);
    for (const item of getHomePortalNavItems(ALL_TRUE)) {
      expect(portalItems).toContainEqual(item);
    }
  });
});
