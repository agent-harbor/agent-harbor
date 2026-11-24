/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Production never reaches a stand-in (specs/WebUI-Testing-Architecture.md,
 * WTA-AREQ10: only Storybook's setup and its stand-in services are
 * Storybook-specific). Walking the imports of every route, directly and through
 * every module it reaches, finds no stand-in service, fixture or story module:
 * production shows what the server answers or its designed error state, never
 * fixture data. And no story lives under `routes/`, where the file router would
 * serve it as a page.
 *
 * The walk reads source text with the TypeScript compiler API's import scanner
 * (`preProcessFile`, imports and dynamic imports) and resolves the app's own
 * specifiers: relative paths, `~/` and `@agent-harbor/webui-shared`.
 */

import { existsSync, readdirSync, readFileSync, statSync } from 'node:fs';
import { dirname, join, relative, resolve, sep } from 'node:path';
import * as ts from 'typescript';
import { describe, expect, it } from 'vitest';

const SRC = join(__dirname, '..');
const SHARED_SRC = resolve(SRC, '../../shared/src');

const rel = (path: string) => relative(resolve(SRC, '../..'), path).split(sep).join('/');

function files(dir: string, accept: (path: string) => boolean): string[] {
  const out: string[] = [];
  if (!existsSync(dir)) return out;
  for (const name of readdirSync(dir)) {
    const path = join(dir, name);
    if (name === 'node_modules') continue;
    if (statSync(path).isDirectory()) out.push(...files(path, accept));
    else if (accept(path)) out.push(path);
  }
  return out;
}

const isStory = (path: string) => /\.stories\.[jt]sx?$/.test(path);
const isTest = (path: string) =>
  /\.(test|spec)\.[jt]sx?$/.test(path) || path.split(sep).includes('__tests__');

/**
 * A stand-in, fixture or story module: what Storybook and the tests inject in
 * place of a service, and nothing production may import.
 */
export function isStandInModule(path: string): boolean {
  const p = path.split(sep).join('/');
  return (
    /\/src\/stories\//.test(p) ||
    /\/src\/stand-ins?\//.test(p) ||
    /\/src\/test\//.test(p) ||
    /\/__fixtures__\//.test(p) ||
    /\/[^/]*stand-in[^/]*$/.test(p) ||
    /\/[^/]*mock-services[^/]*$/.test(p) ||
    /\/[^/]*-mock\.[jt]sx?$/.test(p) ||
    /\/fixture-api\.[jt]sx?$/.test(p) ||
    isStory(p)
  );
}

const EXTENSIONS = ['', '.ts', '.tsx', '/index.ts', '/index.tsx'];

function resolveSpecifier(specifier: string, from: string): string | undefined {
  const bare = specifier.replace(/\?.*$/, '');
  let base: string;
  if (bare.startsWith('.')) base = resolve(dirname(from), bare);
  else if (bare.startsWith('~/')) base = join(SRC, bare.slice(2));
  else if (bare === '@agent-harbor/webui-shared') base = join(SHARED_SRC, 'index');
  else if (bare.startsWith('@agent-harbor/webui-shared/'))
    base = join(SHARED_SRC, bare.slice('@agent-harbor/webui-shared/'.length));
  else return undefined;
  const stem = base.replace(/\.js$/, '');
  for (const ext of EXTENSIONS) {
    const candidate = stem + ext;
    if (/\.[jt]sx?$/.test(candidate) && existsSync(candidate) && statSync(candidate).isFile())
      return candidate;
  }
  return undefined;
}

function importsOf(path: string): string[] {
  const info = ts.preProcessFile(readFileSync(path, 'utf8'), true, true);
  return info.importedFiles
    .map(ref => resolveSpecifier(ref.fileName, path))
    .filter((p): p is string => p !== undefined);
}

/** Each stand-in module reached from `roots`, with the import chain that reaches it. */
function standInsReached(roots: string[]): Map<string, string[]> {
  const via = new Map<string, string | undefined>();
  const queue = [...roots];
  for (const root of roots) via.set(root, undefined);
  const found = new Map<string, string[]>();
  while (queue.length > 0) {
    const file = queue.shift()!;
    if (isStandInModule(file)) {
      const chain: string[] = [];
      for (let at: string | undefined = file; at; at = via.get(at)) chain.unshift(rel(at));
      found.set(rel(file), chain);
      continue;
    }
    for (const dep of importsOf(file)) {
      if (via.has(dep)) continue;
      via.set(dep, file);
      queue.push(dep);
    }
  }
  return found;
}

const routes = files(join(SRC, 'routes'), p => /\.[jt]sx?$/.test(p) && !isTest(p));
const entries = ['entry-client.tsx', 'entry-server.tsx', 'entry-client-csr.tsx', 'app.tsx']
  .map(name => join(SRC, name))
  .filter(existsSync);

describe('stand-in modules (fixtures)', () => {
  it('names the stand-in, fixture and story modules', () => {
    for (const path of [
      '/r/webui/app/src/stand-ins/task-details.ts',
      '/r/webui/app/src/stand-ins/inbox.tsx',
      '/r/webui/app/src/stories/fixtures/feedback.ts',
      '/r/webui/app/src/stories/MockProviders.tsx',
      '/r/webui/app/src/components/sidebar/stand-in.ts',
      '/r/webui/app/src/components/changes-sidebar/changes-mock.ts',
      '/r/webui/app/src/pages/home/fixture-api.ts',
      '/r/webui/app/src/test/fixtures/org-chart.ts',
      '/r/webui/shared/src/viewmodel/__fixtures__/usage-summary.ts',
      '/r/webui/app/src/routes/(app)/arena.stories.tsx',
    ])
      expect(isStandInModule(path), path).toBe(true);
    for (const path of [
      '/r/webui/app/src/components/sidebar/live-services.ts',
      '/r/webui/app/src/pages/home/rest-api.ts',
      '/r/webui/app/src/components/changes-sidebar/changes-client.ts',
    ])
      expect(isStandInModule(path), path).toBe(false);
  });
});

describe('production never reaches a stand-in (repository scan)', () => {
  it('the scan sees the routes and follows their imports', () => {
    expect(routes.map(rel)).toContain('app/src/routes/(app)/index.tsx');
    // The walk reaches modules several imports away from a route.
    const reached = new Set<string>();
    const queue = [join(SRC, 'routes/(app)/index.tsx')];
    while (queue.length > 0) {
      const file = queue.shift()!;
      if (reached.has(file)) continue;
      reached.add(file);
      queue.push(...importsOf(file));
    }
    expect([...reached].map(rel)).toContain('app/src/pages/home/rest-api.ts');
  });

  it('no story lives under routes/', () => {
    expect(routes.filter(isStory).map(rel)).toEqual([]);
  });

  it('no route or entry reaches a stand-in, fixture or story module', () => {
    const found = standInsReached([...entries, ...routes.filter(p => !isStory(p))]);
    expect(Object.fromEntries(found)).toEqual({});
  });
});
