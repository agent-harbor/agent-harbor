/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The app stylesheet reaches Storybook's preview and the build whole. CSS
 * ignores an `@import` that follows any other statement, and Vite's
 * postcss-import only warns ("@import must precede all other statements")
 * and drops it: two `@source` lines between `@import 'tailwindcss'` and the
 * other imports made the activity feed, markdown and GUI-style sheets vanish
 * from the preview, so the TaskDetails stories rendered without them.
 *
 * Two checks: the order of `app.css`'s statements, and the CSS Vite produces
 * from it with the app's PostCSS config (the pipeline Storybook's preview runs),
 * which must carry a rule from every sheet `app.css` imports.
 *
 * @vitest-environment node
 */

import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';

import postcss, { type AtRule, type ChildNode } from 'postcss';
import { describe, expect, it } from 'vitest';

const APP_DIR = resolve(__dirname, '../..');
const APP_CSS = resolve(APP_DIR, 'src/app.css');

/** Statements CSS allows before an `@import`: `@charset` and a bodiless `@layer` list. */
function allowedBeforeImport(node: ChildNode): boolean {
  if (node.type === 'comment') return true;
  if (node.type !== 'atrule') return false;
  const rule = node as AtRule;
  if (rule.name === 'charset' || rule.name === 'import') return true;
  return rule.name === 'layer' && rule.nodes === undefined;
}

/** The local sheets `app.css` imports, with a selector or custom property each one defines. */
function localImports(css: string): { file: string; marker: string }[] {
  const imports: { file: string; marker: string }[] = [];
  postcss.parse(css).walkAtRules('import', rule => {
    const target = rule.params.replace(/^url\(|\)$/g, '').replace(/^['"]|['"]$/g, '');
    if (!target.startsWith('.')) return;
    const file = resolve(dirname(APP_CSS), target);
    let marker: string | undefined;
    postcss.parse(readFileSync(file, 'utf8')).walk(node => {
      if (marker) return;
      if (node.type === 'decl' && node.prop.startsWith('--')) marker = node.prop;
      if (node.type === 'rule') {
        const m = /[.#][A-Za-z][\w-]*/.exec(node.selector);
        if (m) marker = m[0];
      }
    });
    if (marker) imports.push({ file: target, marker });
  });
  return imports;
}

describe('app.css', () => {
  const css = readFileSync(APP_CSS, 'utf8');

  it('puts every @import before any other statement', () => {
    const misplaced: string[] = [];
    let other: ChildNode | undefined;
    for (const node of postcss.parse(css).nodes) {
      if (node.type === 'atrule' && node.name === 'import') {
        if (other) {
          misplaced.push(
            `line ${node.source?.start?.line}: @import ${node.params} follows ${
              other.type === 'atrule' ? `@${other.name}` : other.type
            } on line ${other.source?.start?.line}`,
          );
        }
      } else if (!allowedBeforeImport(node)) {
        other ??= node;
      }
    }
    expect(misplaced).toEqual([]);
  });

  it('reaches Vite’s output whole, every imported sheet included', async () => {
    const vite = await import('vite');
    const warnings: string[] = [];
    const logger = vite.createLogger('silent');
    logger.warn = msg => warnings.push(msg);
    logger.warnOnce = msg => warnings.push(msg);
    const config = await vite.resolveConfig(
      // No vite config file: the app's is SolidStart's app.config.ts; Storybook's
      // preview takes its CSS pipeline from postcss.config.mjs, found from the root.
      { root: APP_DIR, configFile: false, customLogger: logger },
      'serve',
    );
    const { code } = await vite.preprocessCSS(css, APP_CSS, config);
    expect(warnings.filter(w => /@import must precede/.test(w))).toEqual([]);
    const missing = localImports(css)
      .filter(({ marker }) => !code.includes(marker))
      .map(({ file, marker }) => `${file} (${marker})`);
    expect(missing).toEqual([]);
  }, 120_000);
});
