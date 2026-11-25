/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The admin and portal page stories render the production page Views over
 * the stand-in APIs (WTA-AREQ5, WTA-AREQ10): no request leaves the story,
 * and each page shows the stand-in's data, not an error or the "not
 * available on this server" note.
 */

import { cleanup, render, screen } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { MetaProvider } from '@solidjs/meta';
import type { JSX } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import * as admin from '../pages/Admin.stories';
import * as portal from '../pages/Portal.stories';

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

interface StoryLike {
  render?: (args: Record<string, unknown>, context: unknown) => JSX.Element;
}

function renderStory(story: StoryLike) {
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL) => {
      throw new Error(`a story reached the network: ${String(input)}`);
    }),
  );
  const history = createMemoryHistory();
  history.set({ value: '/portal' });
  render(() => (
    <MetaProvider>
      <MemoryRouter history={history}>
        <Route path="*" component={() => story.render!({}, {})} />
      </MemoryRouter>
    </MetaProvider>
  ));
}

/** The contract's notice, which a platform page shows without the platform submodule. */
const CLOUD = /available on Agent Harbor Cloud/;
const platform = (data: RegExp) => new RegExp(`${data.source}|${CLOUD.source}`);

const expected: Record<string, RegExp> = {
  'admin Dashboard': /Globex Industries/,
  'admin Tenants': /Initech/,
  'admin AuditLogs': /\/etc\/passwd/,
  'portal Dashboard': /Acme Corporation/,
  'portal ApiKeys': /CI\/CD Pipeline/,
  'portal Documentation': /API/,
  'portal Support': /Subject/i,
  // The platform's pages: their stand-in data with the platform submodule,
  // the contract's notice without it (CLOUD).
  'admin Customers': platform(/Beta Industries/),
  'admin CustomerDetail': platform(/Ada Lovelace/),
  'admin ExecutorFleet': platform(/xlarge \(16 vCPU\)/),
  'admin Revenue': platform(/\$910\.00/),
  'admin TenantDetail': /acme-corp/,
  'admin TenantApiKeys': /No API keys/,
  'admin TenantQuotas': /Max Requests Per Day/,
  'admin TenantUsage': /1,247/,
  'admin CreateTenant': /Create New Tenant/,
  'admin CreateTenantSlugTaken': /Create New Tenant/,
  'portal Billing': platform(/Current Period/),
  'portal BillingNoOrganization': /not part of an organization/,
  'portal Subscription': platform(/Current Plan/),
  'portal Executors': platform(/Connect your executor/),
  'portal OrgSettings': platform(/Organization Info/),
  'portal Team': platform(/Ada Lovelace/),
  'portal TeamManagement': platform(/Mobile/),
  'portal OrgConfig': platform(/Define the roles, people, and grants/),
  'portal Usage': platform(/Billing-relevant usage/),
  'portal UsageCore': /Monitor your resource usage/,
  'portal Marketplace': /Browse the offered catalog/,
};

describe('the admin and portal stories run over the stand-ins', () => {
  for (const [file, stories] of Object.entries({ admin, portal }) as [
    string,
    Record<string, StoryLike>,
  ][]) {
    for (const [name, story] of Object.entries(stories)) {
      if (name === 'default' || typeof story.render !== 'function') continue;
      it(`${file} ${name}`, async () => {
        renderStory(story);
        expect((await screen.findAllByText(expected[`${file} ${name}`]!)).length).toBeGreaterThan(
          0,
        );
        expect(document.body.textContent).not.toMatch(/not available on this server/i);
      });
    }
  }
});
