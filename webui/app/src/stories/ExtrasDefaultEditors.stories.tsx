/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the per-scope Extras default editors (EX17 / EX16).
 *
 * `ExtrasDefaultEditors` (a panel of the Settings route) reads a scope's enabled
 * set (`GET /api/v1/extras/defaults?scope=…`) and edits it
 * (`PUT /api/v1/extras/defaults`) via the shared `apiClient`. Following the webui
 * story convention, these stories install a `globalThis.fetch` interceptor that
 * fakes that surface per scope, so the scope picker (`org` / `team` / `workspace`
 * / `repo`) switches the fetched set live, and a `state = disabled` entry renders
 * its EX16 remediation card in place of the normal enabled row.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { ExtrasDefaultEditors } from '../routes/(app)/settings';
import type { ExtraDefaultsResponse, ExtraOptionsScope } from '~/lib/api';

// A rich `org` scope: one healthy enabled Extra (with an option override) plus a
// disabled Extra (EX16) whose admin removal left a pinned remediation card.
const ORG_DEFAULTS: ExtraDefaultsResponse = {
  scope: 'org',
  enabled: [
    {
      name: 'spec-review',
      title: 'Spec Review',
      state: 'enabled',
      affectsSessions: true,
      options: { threshold: '0.3' },
    },
    {
      name: 'figma-wireframing',
      title: 'Figma Wireframing',
      state: 'disabled',
      affectsSessions: true,
      disabledReason: 'The Figma Extra was removed from the offered catalog by an admin.',
      remediation:
        'Ask an org admin to re-add `figma-wireframing` to the marketplace, then re-enable it here.',
    },
  ],
  effective: [
    { name: 'spec-review', title: 'Spec Review', state: 'enabled' },
    { name: 'repo-guard', title: 'Repo Guard', state: 'enabled' },
  ],
};

// A leaf `repo` scope with a single healthy enabled Extra and no disabled cards.
const REPO_DEFAULTS: ExtraDefaultsResponse = {
  scope: 'repo',
  enabled: [{ name: 'repo-guard', title: 'Repo Guard', state: 'enabled' }],
  effective: [{ name: 'repo-guard', title: 'Repo Guard', state: 'enabled' }],
};

/** Per-scope fake responses; unlisted scopes resolve to an empty enabled set. */
type ScopeDefaults = Partial<Record<ExtraOptionsScope, ExtraDefaultsResponse>>;

const DEFAULT_SCOPE_DATA: ScopeDefaults = {
  org: ORG_DEFAULTS,
  repo: REPO_DEFAULTS,
};

/**
 * A `globalThis.fetch` interceptor faking the `/api/v1/extras/defaults` surface.
 * `GET` returns the per-scope set (empty when the scope is not seeded); `PUT`
 * mutates the seeded scope's enabled set so add/remove round-trip in Storybook.
 */
function withExtrasDefaultsApi(scopeData: ScopeDefaults = DEFAULT_SCOPE_DATA) {
  return (Story: () => any) => {
    // Clone so a story's mutations don't leak into the shared fixtures.
    const data: ScopeDefaults = structuredClone(scopeData);

    const json = (payload: unknown) =>
      new Response(JSON.stringify(payload), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });

    const readScope = (scope: ExtraOptionsScope): ExtraDefaultsResponse =>
      data[scope] ?? { scope, enabled: [] };

    const originalFetch = globalThis.fetch;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      const method = (init?.method ?? 'GET').toUpperCase();

      if (url.includes('/api/v1/extras/defaults')) {
        if (method === 'PUT') {
          const body = init?.body ? JSON.parse(String(init.body)) : {};
          const scope = (body.scope ?? 'org') as ExtraOptionsScope;
          const current = readScope(scope);
          const enabled = current.enabled.filter(e => !(body.remove ?? []).includes(e.name));
          for (const entry of body.add ?? []) {
            enabled.push({
              name: entry.name,
              title: entry.name,
              state: 'enabled',
              affectsSessions: true,
              ...(entry.options ? { options: entry.options } : {}),
            });
          }
          data[scope] = { ...current, scope, enabled };
          return json(data[scope]);
        }
        // GET — resolve the scope from the query string.
        const scope = (new URL(url, 'http://x').searchParams.get('scope') ??
          'org') as ExtraOptionsScope;
        return json(readScope(scope));
      }

      return originalFetch(input, init);
    }) as typeof fetch;

    return (
      <div class="min-h-screen bg-surface-page p-6 text-primary">
        <Story />
      </div>
    );
  };
}

export default {
  title: 'Components/Settings/ExtrasDefaultEditors',
  component: ExtrasDefaultEditors,
  parameters: {
    layout: 'fullscreen',
    backgrounds: { options: { dark: { name: 'dark', value: '#030712' } } },
  },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof ExtrasDefaultEditors>;

type Story = StoryObj<typeof ExtrasDefaultEditors>;

/**
 * Default `org` scope: a healthy enabled Extra with an option override alongside a
 * disabled Extra (EX16) rendering its remediation card. Switching the scope picker
 * to `repo` swaps to that scope's set; empty scopes show the empty-state copy.
 */
export const Default: Story = {
  decorators: [withExtrasDefaultsApi()],
};

/** A scope with no enabled Extras at any tier — the empty-state across scopes. */
export const Empty: Story = {
  decorators: [withExtrasDefaultsApi({})],
};

/** A disabled Extra (EX16) whose remediation was authored as a markdown file. */
export const DisabledRemediation: Story = {
  decorators: [
    withExtrasDefaultsApi({
      org: {
        scope: 'org',
        enabled: [
          {
            name: 'figma-wireframing',
            title: 'Figma Wireframing',
            state: 'disabled',
            affectsSessions: true,
            disabledReason: 'Removed from the offered catalog.',
            remediationFile: 'remediation/figma.md',
            remediationMarkdown:
              '## Figma Wireframing disabled\n\nThe Extra was removed by an admin. Re-add it from the Marketplace to restore the workspace panel.',
          },
        ],
      },
    }),
  ],
};
