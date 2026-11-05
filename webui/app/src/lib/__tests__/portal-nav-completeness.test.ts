// @vitest-environment node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Every portal page is reachable from the home screen
 * (specs/WebUI-PRD.md § "Portal navigation from the home screen",
 * Account-Limits-Dashboard AL47).
 *
 * The router builds its routes from the files under `src/routes/portal/`
 * (SolidStart file routing), so this test reads that directory, turns each
 * page file into the path the router serves, and requires each path to be an
 * entry of the nav registry that the home screen's portal menu offers, or an
 * entry of the justified exclusion list. A new portal route with neither
 * fails, and so does a registry entry or exclusion naming no route (a dead
 * link). Nothing is mocked: the files and the registry are the real ones.
 */

import { readdirSync, statSync } from 'node:fs';
import { join, relative, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

import { describe, expect, it } from 'vitest';

import {
  getAllPortalNavItems,
  getHomePortalNavItems,
  HOME_PORTAL_EXCLUDED_HREFS,
} from '~/lib/nav-registry';
import type { PlatformCapabilities } from '~/contexts/PlatformContext';

const PORTAL_ROUTES_DIR = fileURLToPath(new URL('../../routes/portal', import.meta.url));

/** Page modules: SolidStart serves `.tsx`, `.jsx`, `.ts` and `.js` route files. */
const PAGE_FILE = /\.(tsx|jsx|ts|js)$/;

function pageFiles(dir: string): string[] {
  return readdirSync(dir).flatMap(name => {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) {
      // Test folders hold no routes.
      return name === '__tests__' ? [] : pageFiles(path);
    }
    return PAGE_FILE.test(name) && !/\.(test|spec|stories)\./.test(name) ? [path] : [];
  });
}

/**
 * The URL path SolidStart serves for a route file under `routes/portal/`:
 * `index` names its folder, a `(group)` folder adds no segment, and a
 * `[param]` segment is kept as written so such a route cannot match a
 * registry `href` and must be excluded explicitly.
 */
function portalRoutePath(file: string): string {
  const segments = relative(PORTAL_ROUTES_DIR, file)
    .replace(PAGE_FILE, '')
    .split(sep)
    .filter(segment => !/^\(.*\)$/.test(segment));
  if (segments[segments.length - 1] === 'index') segments.pop();
  return ['/portal', ...segments].join('/');
}

const HOSTED_EVERYTHING: PlatformCapabilities = {
  mode: 'hosted',
  auth: true,
  billing: true,
  teams: true,
  managedExecutors: true,
  byoExecutors: true,
  orgAccess: true,
  pdfExport: true,
};

describe('portal navigation completeness (AL47)', () => {
  const routes = pageFiles(PORTAL_ROUTES_DIR).map(portalRoutePath).sort();
  const registry = getAllPortalNavItems().map(item => item.href);

  it('finds the portal routes', () => {
    // A guard against the directory walk silently finding nothing.
    expect(routes).toHaveLength(15);
    expect(routes).toContain('/portal');
    expect(routes).toContain('/portal/account-limits');
  });

  it('every portal route is in the home portal menu or in the justified exclusion list', () => {
    const unreachable = routes.filter(
      route => !registry.includes(route) && !HOME_PORTAL_EXCLUDED_HREFS.includes(route),
    );
    expect(unreachable).toEqual([]);
  });

  it('every registry entry and every exclusion names a portal route', () => {
    expect(registry.filter(href => !routes.includes(href))).toEqual([]);
    expect(HOME_PORTAL_EXCLUDED_HREFS.filter(href => !routes.includes(href))).toEqual([]);
    expect(new Set(registry).size).toBe(registry.length);
  });

  it('with every capability, the home menu offers every route not excluded', () => {
    expect(
      getHomePortalNavItems(HOSTED_EVERYTHING)
        .map(item => item.href)
        .sort(),
    ).toEqual(routes.filter(route => !HOME_PORTAL_EXCLUDED_HREFS.includes(route)));
  });

  it('maps route files to the paths the router serves', () => {
    const at = (...parts: string[]) => join(PORTAL_ROUTES_DIR, ...parts);
    expect(portalRoutePath(at('index.tsx'))).toBe('/portal');
    expect(portalRoutePath(at('usage.tsx'))).toBe('/portal/usage');
    expect(portalRoutePath(at('reports', 'index.tsx'))).toBe('/portal/reports');
    expect(portalRoutePath(at('(group)', 'x.tsx'))).toBe('/portal/x');
    expect(portalRoutePath(at('items', '[id].tsx'))).toBe('/portal/items/[id]');
  });
});
