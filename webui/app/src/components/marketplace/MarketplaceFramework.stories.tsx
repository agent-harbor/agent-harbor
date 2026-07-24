/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the OSS Marketplace FRAMEWORK (EX17).
 *
 * `MarketplaceFramework` drives the shared `apiClient` (fetch under the hood), so
 * — following the webui story convention (see the auth-page stories) — these
 * stories install a `globalThis.fetch` interceptor that fakes the unified Extras
 * surface: browse the offered catalog (`GET /api/v1/marketplace/extras`), install
 * an Extra over the ONE install path (`POST /api/v1/extras` then
 * `PUT /api/v1/extras/defaults`), and reflect it in the effective default set
 * (`GET /api/v1/extras`). The fake keeps a mutable effective set so Install in
 * Storybook round-trips into the "installed" badge + the effective-set panel.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { MarketplaceFramework } from './MarketplaceFramework';
import type {
  MarketplaceBrowseResponse,
  ExtrasListResponse,
  ExtrasMutationResponse,
  ExtraDefaultsResponse,
} from '~/lib/api';

const CATALOG: MarketplaceBrowseResponse = {
  registry: '/srv/market',
  extras: [
    {
      name: 'figma-wireframing',
      title: 'Figma Wireframing',
      latestVersion: '1.2.0',
      publisherId: 'metacraft',
      description: 'Figma design bridge — turns wireframes into task context.',
      privileged: true,
      contentAddress: 'blake3:abcd',
      skills: ['skills/figma.md'],
      mcpServers: [{ name: 'figma', transport: 'http', url: 'https://mcp.figma.com' }],
      plugins: ['figma-plugin'],
      // The bundled workspace UI surface — landed under the SAME install path.
      uiPlugins: ['figma-panel'],
    },
    {
      name: 'repo-stats',
      title: 'Repository Stats',
      latestVersion: '1.1.0',
      publisherId: 'metacraft',
      description: 'Adds a repository health dashboard panel.',
      privileged: false,
      contentAddress: 'blake3:ef01',
      uiPlugins: ['repo-stats-panel'],
    },
  ],
};

/**
 * Options controlling the faked marketplace surface for one story. `browse` /
 * `effective` default to the fixtures; overrides force loading / empty states.
 */
interface MarketplaceFakeOptions {
  /** The browse catalog, or `'pending'` to keep the browse read in flight. */
  browse?: MarketplaceBrowseResponse | 'pending';
  /** The initial effective default set (names). */
  effectiveDefault?: string[];
}

/**
 * A `globalThis.fetch` interceptor faking the unified Extras REST surface. Keeps a
 * mutable effective set so Install round-trips. Endpoint order matters:
 * `/extras/defaults` must be matched before the broader `/extras`.
 */
function withMarketplaceApi(opts: MarketplaceFakeOptions = {}) {
  return (Story: () => any) => {
    const browse = opts.browse ?? CATALOG;
    const effective = new Set<string>(opts.effectiveDefault ?? []);
    const installed = new Set<string>(opts.effectiveDefault ?? []);

    const json = (data: unknown, status = 200) =>
      new Response(JSON.stringify(data), {
        status,
        headers: { 'Content-Type': 'application/json' },
      });

    const originalFetch = globalThis.fetch;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      const method = (init?.method ?? 'GET').toUpperCase();

      if (url.includes('/api/v1/marketplace/extras')) {
        if (browse === 'pending') {
          return new Promise<Response>(() => {});
        }
        return json(browse);
      }

      if (url.includes('/api/v1/config/reload')) {
        return json({ subsystems: {} });
      }

      if (url.includes('/api/v1/extras/defaults') && method === 'PUT') {
        const body = init?.body ? JSON.parse(String(init.body)) : {};
        for (const entry of body.add ?? []) {
          effective.add(entry.name);
        }
        return json({
          scope: body.scope ?? 'org',
          enabled: [...effective].map(name => ({ name, state: 'enabled' as const })),
        } satisfies ExtraDefaultsResponse);
      }

      if (url.includes('/api/v1/extras') && method === 'POST') {
        const body = init?.body ? JSON.parse(String(init.body)) : {};
        installed.add(body.name);
        return json({
          scope: 'user',
          reference: body.name,
          default: [...effective],
        } satisfies ExtrasMutationResponse);
      }

      if (url.includes('/api/v1/extras') && method === 'GET') {
        return json({
          default: [...effective],
          installed: [...installed],
          clamped: [],
        } satisfies ExtrasListResponse);
      }

      return originalFetch(input, init);
    }) as typeof fetch;

    return <Story />;
  };
}

export default {
  title: 'Components/Marketplace/MarketplaceFramework',
  component: MarketplaceFramework,
  parameters: {
    layout: 'fullscreen',
    backgrounds: {
      options: { dark: { name: 'dark', value: '#030712' } },
    },
  },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof MarketplaceFramework>;

type Story = StoryObj<typeof MarketplaceFramework>;

/**
 * Loaded catalog: two offered Extras (agent pieces + `[[ui_plugins]]`) with an
 * empty effective set, so both show the Install action. Installing round-trips
 * into the "installed" badge and the effective-set panel.
 */
export const Default: Story = {
  decorators: [withMarketplaceApi()],
};

/**
 * One Extra already installed: it renders the "installed" badge and appears in
 * the effective default set, while the other still offers Install.
 */
export const WithInstalled: Story = {
  decorators: [withMarketplaceApi({ effectiveDefault: ['figma-wireframing'] })],
};

/** Loading: the browse read is still in flight (loading copy). */
export const Loading: Story = {
  decorators: [withMarketplaceApi({ browse: 'pending' })],
};

/** Empty: the registry offers no Extras. */
export const Empty: Story = {
  decorators: [withMarketplaceApi({ browse: { registry: '/srv/market', extras: [] } })],
};
