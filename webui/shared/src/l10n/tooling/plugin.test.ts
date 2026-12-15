// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The l10n Vite plugin's hooks against a fixture tree (specs/Localization.md
 * § WebUI, § Catalog providers selected at build time; L10N.T6
 * l10n_ts_provider_selection): namespace mapping, the transform hook, and the
 * catalogs and typed IDs each provider selection serves.
 */

import { mkdirSync, mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';

import { ahL10nPlugin, namespaceOf, type Provider } from './plugin';

function fixtureRoot(): string {
  const root = mkdtempSync(join(tmpdir(), 'ah-l10n-plugin-'));
  const tree = join(root, 'webui', 'l10n');
  mkdirSync(join(tree, 'en'), { recursive: true });
  mkdirSync(join(tree, 'de'), { recursive: true });
  writeFileSync(
    join(tree, 'namespaces.json'),
    JSON.stringify({
      namespaces: { fixture: ['webui/app/src/components/fixture'] },
      default: { namespace: 'app', root: 'webui/app/src' },
      excluded: ['webui/app/src/__tests__'],
    }),
  );
  writeFileSync(
    join(tree, 'en', 'fixture.po'),
    'msgctxt "id:fixture-save-status-saved"\nmsgid "Saved"\nmsgstr ""\n\nmsgctxt "id:fixture-greeting"\nmsgid "Hello, {$user}!"\nmsgstr ""\n',
  );
  writeFileSync(
    join(tree, 'de', 'fixture.po'),
    'msgid "Save draft"\nmsgstr "Entwurf speichern"\n\nmsgctxt "id:fixture-save-status-saved"\nmsgid "Saved"\nmsgstr "Gespeichert"\n',
  );
  return root;
}

type Hook = (this: unknown, ...args: unknown[]) => unknown;
const call = (hook: unknown, ...args: unknown[]) => (hook as Hook).call({}, ...args);

async function catalogsModule(providers: Provider[]) {
  const plugin = ahL10nPlugin({ root: fixtureRoot(), providers });
  return call(plugin.load, '\0virtual:ah-l10n/catalogs') as string;
}

describe('l10n Vite plugin', () => {
  it('maps source files to namespaces by the longest prefix', () => {
    const map = {
      namespaces: {
        fixture: ['webui/app/src/components/fixture'],
        portal: ['webui/app/src/routes/portal.tsx'],
      },
      default: { namespace: 'app', root: 'webui/app/src' },
      excluded: ['webui/app/src/__tests__'],
    };
    expect(namespaceOf(map, 'webui/app/src/components/fixture/editor.tsx')).toBe('fixture');
    expect(namespaceOf(map, 'webui/app/src/routes/portal.tsx')).toBe('portal');
    expect(namespaceOf(map, 'webui/app/src/pages/other/index.tsx')).toBe('app');
    expect(namespaceOf(map, 'webui/app/src/__tests__/x.test.tsx')).toBeUndefined();
    expect(namespaceOf(map, 'electron-app/src/main.ts')).toBeUndefined();
  });

  it('rewrites t`…` in mapped files and leaves others alone', () => {
    const root = fixtureRoot();
    const plugin = ahL10nPlugin({ root });
    const out = call(
      plugin.transform,
      'const a = t`Save draft`;',
      join(root, 'webui/app/src/components/fixture/editor.tsx'),
    ) as {
      code: string;
    };
    expect(out.code).toContain('__ahL10nMsg("fixture", "t-5hhb7sf69eyhk", "Save draft", {})');
    // A real source map of the rewrite (fleet-review-2, M3), naming the file.
    const map = (out as unknown as { map: { sources: string[]; mappings: string } | null }).map;
    expect(map).not.toBeNull();
    expect(map!.sources[0]).toContain('editor.tsx');
    expect(map!.mappings.length).toBeGreaterThan(0);
    expect(out.code).toContain(
      'import { __msg as __ahL10nMsg } from "@agent-harbor/webui-shared/l10n";',
    );
    expect(
      call(plugin.transform, 'const a = t`Save draft`;', join(root, 'electron-app/src/main.ts')),
    ).toBeUndefined();
  });

  it('l10n_ts_provider_selection', async () => {
    const staticModule = await catalogsModule(['static']);
    expect(staticModule).toContain('"t-5hhb7sf69eyhk":"Entwurf speichern"');
    expect(staticModule).toContain('"fixture-save-status-saved":"Gespeichert"');

    const assetsModule = await catalogsModule(['assets']);
    expect(assetsModule).toContain(
      '"de": {"fixture": () => import("virtual:ah-l10n/catalog/de/fixture")',
    );
    expect(assetsModule).not.toContain('Entwurf speichern');

    const sourceModule = await catalogsModule(['source']);
    expect(sourceModule).toBe(
      'export const catalogs = {};\nexport const loaders = {};\nexport const reviews = {};\n',
    );

    // An asset module holds one locale's namespace only.
    const plugin = ahL10nPlugin({ root: fixtureRoot(), providers: ['assets'] });
    expect(call(plugin.load, '\0virtual:ah-l10n/catalog/de/fixture')).toContain(
      'Entwurf speichern',
    );
  });

  it("exports each offered locale's review status from its _locale.toml", async () => {
    const root = fixtureRoot();
    const tree = join(root, 'webui', 'l10n');
    for (const locale of ['bg', 'fr', 'ja']) mkdirSync(join(tree, locale));
    writeFileSync(
      join(tree, 'bg', '_locale.toml'),
      'review = "native"  # reviewed\nreviewers = ["x"]\n',
    );
    writeFileSync(join(tree, 'fr', '_locale.toml'), 'review = "machine"\n');
    // Not a recognized status: read as machine, so the picker says "beta".
    writeFileSync(join(tree, 'ja', '_locale.toml'), 'review = "nativ"\n');
    // de has no _locale.toml at all.
    for (const providers of [['static'], ['assets']] as Provider[][]) {
      const plugin = ahL10nPlugin({ root, providers });
      const module = call(plugin.load, '\0virtual:ah-l10n/catalogs') as string;
      const line = module.split('\n').find(l => l.startsWith('export const reviews = '));
      const reviews = JSON.parse(line!.slice('export const reviews = '.length, -1)) as object;
      // English is the source: never offered as a translation, never "beta".
      expect(reviews).toEqual({ bg: 'native', de: 'machine', fr: 'machine', ja: 'machine' });
      // Sorted, whatever order the directory lists them in: a deterministic build.
      expect(Object.keys(reviews)).toEqual(['bg', 'de', 'fr', 'ja']);
    }
  });

  it('generates the typed IDs from the English catalog', () => {
    const plugin = ahL10nPlugin({ root: fixtureRoot() });
    const module = call(plugin.load, '\0virtual:ah-l10n/msg') as string;
    expect(module).toContain('"fixture": {');
    expect(module).toContain(
      '"saveStatusSaved": (args = {}) => __msg("fixture", "fixture-save-status-saved", "Saved", args)',
    );
    expect(module).toContain(
      '"greeting": (args = {}) => __msg("fixture", "fixture-greeting", "Hello, {$user}!", args)',
    );
  });
});
