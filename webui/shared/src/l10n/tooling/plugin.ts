// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The l10n Vite (and Vitest) plugin (specs/Localization.md § WebUI, § Message
 * API, § Catalog providers selected at build time, L10N-AREQ2..4):
 *
 * - rewrites `` t`…` `` and `tn(…)` in every source file of the namespace map
 *   (`webui/l10n/namespaces.json`) into `Msg` constructors, failing the build
 *   on a non-static tag, a non-identifier interpolation or a key collision;
 * - serves `virtual:ah-l10n/catalogs`, the compiled PO catalogs of the selected
 *   providers: `static` compiles every locale in, `assets` exports one lazy
 *   loader per locale and namespace, `source` compiles nothing (English);
 *   with them `reviews`, each offered locale's review status from its
 *   `_locale.toml` (the language picker labels `machine` "beta");
 * - serves `virtual:ah-l10n/msg`, the typed IDs generated from the English
 *   catalogs' `id:` entries, one function per message.
 *
 * Application code never names a provider: a surface changes provider by
 * changing this plugin's options.
 */

import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { join, relative, resolve, sep } from 'node:path';

import type { Plugin } from 'vite';

import { compilePo, parsePo } from './po';
import { KeyRegistry, type Literal, transformSource } from './transform';

export type Provider = 'static' | 'assets' | 'overrides' | 'source';

export type AhL10nOptions = {
  /** The repository root (where `webui/l10n/` lives). */
  root: string;
  /** The providers, in lookup order. Default `["static"]`. */
  providers?: Provider[];
  /** The module the rewritten calls import `__msg` from. */
  runtimeModule?: string;
  /** Tests only: mask applied to keys, to force a collision. */
  keyMask?: bigint;
};

type NamespaceMap = {
  namespaces: Record<string, string[]>;
  default: { namespace: string; root: string };
  excluded: string[];
};

const CATALOGS_ID = 'virtual:ah-l10n/catalogs';
const MSG_ID = 'virtual:ah-l10n/msg';
const CATALOG_PREFIX = 'virtual:ah-l10n/catalog/';

/** The namespace of a repository-relative path, or undefined outside the map. */
export function namespaceOf(map: NamespaceMap, path: string): string | undefined {
  const normalized = path.split(sep).join('/');
  const under = (prefix: string) =>
    normalized === prefix ||
    normalized.startsWith(`${prefix}/`) ||
    normalized.startsWith(`${prefix}.`);
  if (map.excluded.some(under)) return undefined;
  let best: { namespace: string; length: number } | undefined;
  for (const [namespace, prefixes] of Object.entries(map.namespaces)) {
    for (const prefix of prefixes) {
      if (under(prefix) && (best === undefined || prefix.length > best.length))
        best = { namespace, length: prefix.length };
    }
  }
  if (best) return best.namespace;
  return under(map.default.root) ? map.default.namespace : undefined;
}

/** `task-details-save-status-saved` in namespace `task-details` → `saveStatusSaved`. */
function camel(kebab: string): string {
  return kebab.replace(/[-.]([a-z0-9])/g, (_, c: string) => c.toUpperCase());
}

export function ahL10nPlugin(options: AhL10nOptions): Plugin {
  const providers = options.providers ?? ['static'];
  const tree = join(options.root, 'webui', 'l10n');
  const mapPath = join(tree, 'namespaces.json');
  if (!existsSync(mapPath)) {
    // A build source without webui/l10n (a hermetic copy that left it out)
    // would otherwise fail with a bare ENOENT from deep inside config loading.
    throw new Error(
      `ah-l10n: ${mapPath} is missing; the WebUI build needs the webui/l10n tree (specs/Localization.md § Namespaces)`,
    );
  }
  const map = JSON.parse(readFileSync(mapPath, 'utf8')) as NamespaceMap;
  const runtime = options.runtimeModule ?? '@agent-harbor/webui-shared/l10n';
  let registry = new KeyRegistry(options.keyMask);
  /** Every literal the build rewrote, by namespace, for extraction. */
  const literals = new Map<string, Literal[]>();

  const locales = (): string[] =>
    existsSync(tree)
      ? readdirSync(tree, { withFileTypes: true })
          .filter(d => d.isDirectory() && d.name !== 'templates')
          .map(d => d.name)
          .sort()
      : [];
  const poPath = (locale: string, namespace: string) => join(tree, locale, `${namespace}.po`);
  const compiled = (locale: string, namespace: string): Record<string, string> => {
    const path = poPath(locale, namespace);
    return existsSync(path) ? compilePo(parsePo(readFileSync(path, 'utf8'), path)) : {};
  };
  const translatedLocales = () => locales().filter(l => l !== 'en');
  /**
   * `<locale>/_locale.toml`'s `review` (specs/Localization.md § Translation
   * status and review). Anything but `native` reads as `machine`, so a
   * missing or malformed file errs towards the "beta" label.
   */
  const review = (locale: string): 'machine' | 'native' => {
    const path = join(tree, locale, '_locale.toml');
    if (!existsSync(path)) return 'machine';
    const match = /^\s*review\s*=\s*"(machine|native)"\s*(?:#.*)?$/m.exec(
      readFileSync(path, 'utf8'),
    );
    return match?.[1] === 'native' ? 'native' : 'machine';
  };
  const reviewsExport = (offered: string[]) =>
    `export const reviews = ${JSON.stringify(Object.fromEntries(offered.map(l => [l, review(l)])))};\n`;

  return {
    name: 'ah-l10n',
    enforce: 'pre',
    buildStart() {
      registry = new KeyRegistry(options.keyMask);
      literals.clear();
    },
    resolveId(id) {
      if (id === CATALOGS_ID || id === MSG_ID || id.startsWith(CATALOG_PREFIX)) return `\0${id}`;
      return undefined;
    },
    load(id) {
      if (!id.startsWith('\0virtual:ah-l10n/')) return undefined;
      const virtualId = id.slice(1);
      if (virtualId === CATALOGS_ID) {
        const namespaces = Object.keys(map.namespaces).concat(map.default.namespace);
        if (!providers.includes('static') && !providers.includes('assets')) {
          return `export const catalogs = {};\nexport const loaders = {};\n${reviewsExport([])}`;
        }
        if (providers.includes('static')) {
          const catalogs: Record<string, Record<string, Record<string, string>>> = {};
          for (const locale of translatedLocales()) {
            catalogs[locale] = {};
            for (const namespace of namespaces)
              catalogs[locale][namespace] = compiled(locale, namespace);
          }
          return `export const catalogs = ${JSON.stringify(catalogs)};\nexport const loaders = {};\n${reviewsExport(translatedLocales())}`;
        }
        const loaders = translatedLocales()
          .map(
            locale =>
              `${JSON.stringify(locale)}: {${namespaces
                .map(
                  ns =>
                    `${JSON.stringify(ns)}: () => import(${JSON.stringify(`${CATALOG_PREFIX}${locale}/${ns}`)})`,
                )
                .join(', ')}}`,
          )
          .join(',\n  ');
        return `export const catalogs = {};\nexport const loaders = {\n  ${loaders}\n};\n${reviewsExport(translatedLocales())}`;
      }
      if (virtualId.startsWith(CATALOG_PREFIX)) {
        const [locale = '', namespace = ''] = virtualId.slice(CATALOG_PREFIX.length).split('/');
        return `export default ${JSON.stringify(compiled(locale, namespace))};\n`;
      }
      if (virtualId === MSG_ID) {
        const lines = [`import { __msg } from ${JSON.stringify(runtime)};`, 'export const msg = {'];
        for (const namespace of Object.keys(map.namespaces).concat(map.default.namespace)) {
          const path = poPath('en', namespace);
          if (!existsSync(path)) continue;
          const typed = parsePo(readFileSync(path, 'utf8'), path).filter(e =>
            e.ctx?.startsWith('id:'),
          );
          if (typed.length === 0) continue;
          lines.push(`  ${JSON.stringify(camel(namespace))}: {`);
          for (const entry of typed) {
            const id = entry.ctx!.slice(3);
            const name = camel(
              id.startsWith(`${namespace}-`) ? id.slice(namespace.length + 1) : id,
            );
            lines.push(
              `    ${JSON.stringify(name)}: (args = {}) => __msg(${JSON.stringify(namespace)}, ${JSON.stringify(id)}, ${JSON.stringify(entry.id)}, args),`,
            );
          }
          lines.push('  },');
        }
        lines.push('};');
        return `${lines.join('\n')}\n`;
      }
      return undefined;
    },
    transform(code, id) {
      const file = id.split('?')[0] ?? id;
      if (!/\.[cm]?[jt]sx?$/.test(file) || file.includes('/node_modules/')) return undefined;
      if (!/\bt`|\bt\(|\btn\(/.test(code)) return undefined;
      const namespace = namespaceOf(map, relative(resolve(options.root), file));
      if (namespace === undefined) return undefined;
      const result = transformSource(code, file, namespace, registry);
      if (result.literals.length === 0) return undefined;
      literals.set(namespace, [...(literals.get(namespace) ?? []), ...result.literals]);
      // A real source map of the rewritten file, so stack traces and breakpoints
      // still point at the source (fleet-review-2, M3).
      result.magic.prepend(`import { __msg as __ahL10nMsg } from ${JSON.stringify(runtime)};\n`);
      return {
        code: result.magic.toString(),
        map: result.magic.generateMap({ hires: true, source: file, includeContent: true }),
      };
    },
    api: { literals },
  };
}
