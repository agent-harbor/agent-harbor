/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Parity between the Electron link parser and the Rust surface mirror
 * (AUL-AREQ2, decisions L1-L4; crates/ah-link-surface).
 *
 * Mocks: none. The fixture is read from disk and every case is run through the
 * real parseAgentHarborUrl. The Rust side runs the same fixture through its own
 * decision function (crates/ah-link-surface/tests/surface_parity.rs). A change
 * to one side that the other does not make fails one of the two suites.
 */

import { readFileSync } from 'fs';
import { fileURLToPath } from 'url';
import { test, expect } from '@playwright/test';
import { PORTAL_PAGES, parseAgentHarborUrl, type LinkSurface } from '../protocol-handler';

interface FixtureCase {
  name: string;
  target: 'task' | 'shared' | 'portal';
  page: string | null;
  tuiParam: boolean;
  surfaceParams: string[];
  defaultSurface: LinkSurface;
  tuiAvailable: boolean;
  expect: {
    ok: boolean;
    surface: LinkSurface | null;
    notice: string | null;
    refusal: string | null;
  };
}

interface Fixture {
  schema: string;
  portalPages: { page: string; route: string; tui: boolean }[];
  cases: FixtureCase[];
}

const FIXTURE_PATH = fileURLToPath(
  new URL('../../../../crates/ah-link-surface/tests/fixtures/surface-links.json', import.meta.url),
);

const fixture: Fixture = JSON.parse(readFileSync(FIXTURE_PATH, 'utf8'));

/** Builds the agent-harbor:// link a fixture case describes. Ids are invented. */
function linkFor(c: FixtureCase): string {
  const base =
    c.target === 'task'
      ? 'agent-harbor://task/abc123'
      : c.target === 'shared'
        ? 'agent-harbor://shared/abc123'
        : `agent-harbor://portal/${c.page}`;
  const params = new URLSearchParams();
  if (c.tuiParam) {
    params.append('tui', '1');
  }
  for (const value of c.surfaceParams) {
    params.append('surface', value);
  }
  const query = params.toString();
  return query ? `${base}?${query}` : base;
}

test.describe('surface parity with the Rust mirror', () => {
  test('the portal page table is the fixture table', () => {
    expect(PORTAL_PAGES.map(p => ({ page: p.page, route: p.route, tui: p.tui }))).toEqual(
      fixture.portalPages,
    );
  });

  test('every portal route starts with /portal/', () => {
    for (const entry of PORTAL_PAGES) {
      expect(entry.route.startsWith('/portal/')).toBe(true);
    }
  });

  test('the fixture schema is the one both sides read', () => {
    expect(fixture.schema).toBe('ah.link-surface.v1');
    expect(fixture.cases.length).toBeGreaterThanOrEqual(15);
  });

  for (const c of fixture.cases) {
    test(c.name, () => {
      const result = parseAgentHarborUrl(linkFor(c), {
        defaultSurface: c.defaultSurface,
        tuiAvailable: c.tuiAvailable,
      });
      if (c.expect.ok) {
        expect(result.success, JSON.stringify(result)).toBe(true);
        if (!result.success) {
          return;
        }
        expect(result.surface).toBe(c.expect.surface);
        expect(result.notice?.code ?? null).toBe(c.expect.notice);
        if (c.expect.notice !== null) {
          expect(result.notice?.message ?? '').not.toBe('');
          expect(result.notice?.opened).toBe('app');
        }
      } else {
        expect(result.success, JSON.stringify(result)).toBe(false);
        if (result.success) {
          return;
        }
        expect(result.code).toBe(c.expect.refusal);
      }
    });
  }

  test('a tui link cannot carry a URL: a next= parameter is refused, not followed', () => {
    const result = parseAgentHarborUrl(
      'agent-harbor://portal/account-limits?surface=tui&next=https://evil.example',
      { defaultSurface: 'app', tuiAvailable: true },
    );
    expect(result.success).toBe(false);
  });

  test('a notice carries no URL and no link text', () => {
    const result = parseAgentHarborUrl('agent-harbor://task/abc123?surface=tui', {
      defaultSurface: 'app',
      tuiAvailable: false,
    });
    expect(result.success).toBe(true);
    if (!result.success) {
      return;
    }
    expect(result.notice).toBeDefined();
    expect(result.notice?.message).not.toMatch(/https?:|agent-harbor:\/\//);
  });
});
