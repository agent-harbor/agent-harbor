/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Unit tests of the public telemetry badge settings view model
 * (Public-Telemetry-Badges M5). The inputs are settings documents in the
 * exact wire shape the server serves (`__fixtures__/telemetry-badge.ts`) and
 * real `ApiClientError`s built from RFC 7807 problem responses, so nothing is
 * stood in for: the view model is a pure function of those documents.
 */

import { describe, expect, it } from 'vitest';

import { ApiClientError } from '@agent-harbor/rest-client';
import { enabledBadgeFixture, neverSavedBadgeFixture } from './__fixtures__/telemetry-badge.js';
import {
  badgePreviewPath,
  buildEmbedSnippet,
  describeBadgeError,
  draftFromConfig,
  draftToConfig,
  escapeXmlAttribute,
  organizationRows,
  savedBadgePreviews,
  savedEmbedSnippet,
  toggleHiddenOrg,
  VISIBILITY_CATEGORIES,
  withVisibility,
} from './telemetry-badge-vm.js';

const problem = (status: number, detail: string) =>
  new Response(JSON.stringify({ type: 'about:blank', title: 'Problem', status, detail }), {
    status,
    headers: { 'Content-Type': 'application/problem+json' },
  });

describe('buildEmbedSnippet', () => {
  it('prints the README <picture> snippet byte-for-byte as the CLI does', () => {
    const snippet = buildEmbedSnippet('https://harbor.example.com', 'zah');
    expect(snippet).toBe(
      '<picture>\n' +
        '  <source media="(prefers-color-scheme: dark)" srcset="https://harbor.example.com/badges/users/zah/telemetry.svg?theme=dark" />\n' +
        '  <source media="(prefers-color-scheme: light)" srcset="https://harbor.example.com/badges/users/zah/telemetry.svg?theme=light" />\n' +
        '  <img alt="Agent Harbor telemetry for @zah" src="https://harbor.example.com/badges/users/zah/telemetry.svg" />\n' +
        '</picture>',
    );
    expect(snippet.endsWith('\n')).toBe(false);
  });

  it('XML-escapes & < > " in every attribute value', () => {
    expect(escapeXmlAttribute('a&b<c>d"e')).toBe('a&amp;b&lt;c&gt;d&quot;e');
    const snippet = buildEmbedSnippet('https://h.example/a&b"<x>', 'q"r');
    const lines = snippet.split('\n');
    const url = 'https://h.example/a&amp;b&quot;&lt;x&gt;/badges/users/q&quot;r/telemetry.svg';
    expect(lines[1]).toBe(
      `  <source media="(prefers-color-scheme: dark)" srcset="${url}?theme=dark" />`,
    );
    expect(lines[2]).toBe(
      `  <source media="(prefers-color-scheme: light)" srcset="${url}?theme=light" />`,
    );
    expect(lines[3]).toBe(`  <img alt="Agent Harbor telemetry for @q&quot;r" src="${url}" />`);
  });
});

describe('savedEmbedSnippet', () => {
  it('names the server public origin when the response carries one', () => {
    const snippet = savedEmbedSnippet(enabledBadgeFixture(), 'http://127.0.0.1:3000');
    expect(snippet).toContain('srcset="https://harbor.example.com/badges/users/zah/telemetry.svg');
    expect(snippet).not.toContain('127.0.0.1');
  });

  it('falls back to the WebUI origin when public_origin is null or absent', () => {
    const nullOrigin = { ...enabledBadgeFixture(), public_origin: null };
    expect(savedEmbedSnippet(nullOrigin, 'http://localhost:3000')).toBe(
      buildEmbedSnippet('http://localhost:3000', 'zah'),
    );
    const { public_origin: _dropped, ...olderServer } = enabledBadgeFixture();
    expect(savedEmbedSnippet(olderServer, 'http://localhost:3000')).toBe(
      buildEmbedSnippet('http://localhost:3000', 'zah'),
    );
  });

  it('is null while the saved configuration has no handle', () => {
    expect(savedEmbedSnippet(neverSavedBadgeFixture(), 'http://localhost:3000')).toBeNull();
  });

  it('is built from the saved handle even while the badge is disabled', () => {
    const disabled = { ...enabledBadgeFixture(), enabled: false };
    expect(savedEmbedSnippet(disabled, 'http://x')).toContain('@zah');
  });
});

describe('preview paths', () => {
  it('are relative, carry theme, the saved default window and the revision', () => {
    expect(savedBadgePreviews(enabledBadgeFixture())).toEqual({
      dark: '/badges/users/zah/telemetry.svg?theme=dark&window=30d&v=3',
      light: '/badges/users/zah/telemetry.svg?theme=light&window=30d&v=3',
    });
  });

  it('are absent while the saved badge is disabled or has no handle', () => {
    expect(savedBadgePreviews({ ...enabledBadgeFixture(), enabled: false })).toBeNull();
    expect(savedBadgePreviews({ ...enabledBadgeFixture(), handle: null })).toBeNull();
    expect(savedBadgePreviews(neverSavedBadgeFixture())).toBeNull();
  });

  it('encode the handle as one path segment', () => {
    expect(badgePreviewPath('a/b', 'dark', '7d', 1)).toBe(
      '/badges/users/a%2Fb/telemetry.svg?theme=dark&window=7d&v=1',
    );
  });
});

describe('draft', () => {
  it('a never-saved answer becomes an all-off draft with an empty handle', () => {
    const draft = draftFromConfig(neverSavedBadgeFixture());
    expect(draft.enabled).toBe(false);
    expect(draft.handle).toBe('');
    expect(Object.values(draft.visibility).every(v => v === false)).toBe(true);
    expect(Object.keys(draft.visibility)).toHaveLength(VISIBILITY_CATEGORIES.length);
  });

  it('round-trips a saved configuration into the full PUT body', () => {
    const saved = enabledBadgeFixture();
    expect(draftToConfig(draftFromConfig(saved))).toEqual({
      enabled: true,
      handle: 'zah',
      default_window: '30d',
      default_theme: 'light',
      require_forge_verified_commits: true,
      visibility: saved.visibility,
      hidden_org_ids: ['org-hidden'],
    });
  });

  it('the PUT body never carries response-only fields', () => {
    const body = draftToConfig(draftFromConfig(enabledBadgeFixture()));
    expect(Object.keys(body).sort()).toEqual([
      'default_theme',
      'default_window',
      'enabled',
      'handle',
      'hidden_org_ids',
      'require_forge_verified_commits',
      'visibility',
    ]);
  });

  it('sends a blank handle as null and trims the rest', () => {
    const draft = draftFromConfig(neverSavedBadgeFixture());
    expect(draftToConfig({ ...draft, handle: '   ' }).handle).toBeNull();
    expect(draftToConfig({ ...draft, handle: '  Zah ' }).handle).toBe('Zah');
  });

  it('sends hidden organization ids sorted and without duplicates', () => {
    const draft = { ...draftFromConfig(neverSavedBadgeFixture()), hidden_org_ids: ['b', 'a', 'b'] };
    expect(draftToConfig(draft).hidden_org_ids).toEqual(['a', 'b']);
  });

  it('sets one category flag without touching the others', () => {
    const draft = withVisibility(
      draftFromConfig(neverSavedBadgeFixture()),
      'expose_deep_research',
      true,
    );
    expect(draft.visibility.expose_deep_research).toBe(true);
    expect(Object.values(draft.visibility).filter(Boolean)).toHaveLength(1);
  });

  it('lists the nine categories with the token split noted as dependent', () => {
    expect(VISIBILITY_CATEGORIES.map(c => c.label)).toEqual([
      'Project & repository counts',
      'LLM token totals',
      'Token cached/input/output split',
      'Agent families',
      'Autonomous sessions',
      'Anti-halting recoveries',
      'Deep research',
      'Git throughput',
      'Tracked code & tests',
    ]);
    const split = VISIBILITY_CATEGORIES.find(c => c.key === 'expose_token_breakdown');
    expect(split?.note).toMatch(/token totals/);
  });
});

describe('organizations', () => {
  it('derives each status from the draft, opted-out first', () => {
    const saved = enabledBadgeFixture();
    const rows = organizationRows(saved.organizations, { hidden_org_ids: ['org-hidden'] });
    expect(rows).toEqual([
      {
        orgId: 'org-hidden',
        status: 'hidden',
        action: 'show',
        actionEnabled: true,
        formerMember: false,
      },
      {
        orgId: 'org-included',
        status: 'included',
        action: 'hide',
        actionEnabled: true,
        formerMember: false,
      },
      {
        orgId: 'org-opted-out',
        status: 'opted_out',
        action: 'show',
        actionEnabled: false,
        formerMember: false,
      },
    ]);
  });

  it('marks an organization the user left, keeping its status and action', () => {
    const rows = organizationRows(
      [
        {
          org_id: 'org-left',
          included: true,
          hidden: false,
          opted_out: false,
          former_member: true,
        },
        { org_id: 'org-current', included: true, hidden: false, opted_out: false },
      ],
      { hidden_org_ids: [] },
    );
    expect(rows).toEqual([
      {
        orgId: 'org-left',
        status: 'included',
        action: 'hide',
        actionEnabled: true,
        formerMember: true,
      },
      {
        orgId: 'org-current',
        status: 'included',
        action: 'hide',
        actionEnabled: true,
        formerMember: false,
      },
    ]);
  });

  it('an opted-out organization stays opted out even when the draft hides it', () => {
    const saved = enabledBadgeFixture();
    const rows = organizationRows(saved.organizations, { hidden_org_ids: ['org-opted-out'] });
    expect(rows.find(r => r.orgId === 'org-opted-out')?.status).toBe('opted_out');
  });

  it('toggling hides an included organization and shows a hidden one', () => {
    const saved = enabledBadgeFixture();
    const draft = draftFromConfig(saved);
    const hidden = toggleHiddenOrg(draft, saved.organizations, 'org-included');
    expect(hidden.hidden_org_ids).toEqual(['org-hidden', 'org-included']);
    const shown = toggleHiddenOrg(hidden, saved.organizations, 'org-hidden');
    expect(shown.hidden_org_ids).toEqual(['org-included']);
  });

  it('an opted-out organization can never be shown or hidden by the toggle', () => {
    const saved = enabledBadgeFixture();
    const draft = draftFromConfig(saved);
    expect(toggleHiddenOrg(draft, saved.organizations, 'org-opted-out')).toBe(draft);
  });
});

describe('describeBadgeError', () => {
  it('shows the server explanation of a 409 handle conflict', async () => {
    const error = await ApiClientError.fromResponse(
      problem(409, 'telemetry badge handle "zah" is taken'),
    );
    const view = describeBadgeError(error, 'save');
    expect(view.status).toBe(409);
    expect(view.message).toBe('telemetry badge handle "zah" is taken');
  });

  it('shows the server explanation of a 400 malformed handle', async () => {
    const detail =
      "handle must be 1 to 39 ASCII letters, digits, '-' or '_', starting with a letter or digit";
    const view = describeBadgeError(
      await ApiClientError.fromResponse(problem(400, detail)),
      'save',
    );
    expect(view.status).toBe(400);
    expect(view.message).toBe(detail);
  });

  it('reports a transport failure without a status', () => {
    const view = describeBadgeError(new TypeError('Failed to fetch'), 'load');
    expect(view.status).toBeNull();
    expect(view.message).toBe('Failed to fetch');
    expect(describeBadgeError(undefined, 'load').message).toBe('The server could not be reached.');
  });

  it('explains a missing endpoint on load', async () => {
    const view = describeBadgeError(await ApiClientError.fromResponse(problem(404, 'x')), 'load');
    expect(view.message).toBe('This server does not serve telemetry badges.');
  });
});
