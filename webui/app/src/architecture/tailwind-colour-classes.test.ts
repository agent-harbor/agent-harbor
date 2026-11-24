/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Every colour utility the WebUI's markup names generates CSS with the app's
 * theme (`app.css`). Tailwind 4 drops a class it cannot resolve without a
 * word: `text-muted`, `text-secondary`, `text-primary` and `text-heading`
 * were used ~2,800 times while the theme defined only `text-text-*`, and the
 * text fell back to its inherited colour. This compiles each candidate the
 * way the build does and fails on one that yields nothing.
 *
 * @vitest-environment node
 */

import { readdirSync, readFileSync, statSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join, resolve } from 'node:path';

import { compile } from 'tailwindcss';
import { describe, expect, it } from 'vitest';

const APP_SRC = resolve(__dirname, '..');
const SHARED_SRC = resolve(__dirname, '../../../shared/src');

/** A colour utility as markup writes it: `text-muted`, `bg-brand/20`, `border-bdr-subtle`. */
const CANDIDATE =
  /(?<=^|["'`\s])(?:text|bg|border|ring|divide|placeholder|outline|from|to|via|decoration|accent|caret)-[a-z][a-z0-9-]*(?:\/[0-9]+)?(?=$|["'`\s])/g;

/**
 * Words the pattern also matches that are not classes: SVG attributes, CSS
 * properties, test ids and prose in strings, and a class prefix a template
 * completes.
 */
const NOT_CLASSES = new Set([
  'bg-surface-',
  'border-bottom',
  'border-box',
  'border-color',
  'border-left',
  'border-radius',
  'border-right',
  'border-style',
  'ring-offset',
  'text-anchor',
  'text-based',
  'text-block',
  'text-cursor',
  'text-editing',
  'text-field',
  'text-high',
  'text-only-model',
  'text-view',
]);

function sourceFiles(dir: string): string[] {
  const files: string[] = [];
  for (const name of readdirSync(dir)) {
    if (name === 'node_modules' || name === '__tests__' || name === '__fixtures__') continue;
    const path = join(dir, name);
    if (statSync(path).isDirectory()) files.push(...sourceFiles(path));
    else if (/\.tsx?$/.test(name) && !/\.(test|spec)\.tsx?$/.test(name)) files.push(path);
  }
  return files;
}

function candidates(): Map<string, string> {
  const found = new Map<string, string>();
  for (const file of [...sourceFiles(APP_SRC), ...sourceFiles(SHARED_SRC)]) {
    for (const match of readFileSync(file, 'utf8').matchAll(CANDIDATE)) {
      if (!found.has(match[0])) found.set(match[0], file);
    }
  }
  return found;
}

/**
 * Resolves the stylesheet `@import`s as the build does: `tailwindcss` to the
 * package's own stylesheet, a relative path from the importing file, a
 * package path through Node's resolution.
 */
async function loadStylesheet(id: string, base: string) {
  const require = createRequire(join(base, 'noop.js'));
  const path = id.startsWith('.')
    ? resolve(base, id)
    : require.resolve(id === 'tailwindcss' ? 'tailwindcss/index.css' : id);
  return { path, base: dirname(path), content: readFileSync(path, 'utf8') };
}

/** The app's theme compiled with Tailwind itself. */
function compileTheme(css: string) {
  return compile(css, { base: APP_SRC, loadStylesheet });
}

/** The class's selector as Tailwind writes it (`/` and other specials escaped). */
function selector(candidate: string): string {
  return `.${candidate.replace(/[/:.[\]()%#,]/g, m => `\\${m}`)}`;
}

describe('tailwind colour utilities', () => {
  it('every colour class in the markup generates CSS with the theme', async () => {
    const css = readFileSync(join(APP_SRC, 'app.css'), 'utf8');
    const compiler = await compileTheme(css);
    const unknown: string[] = [];
    for (const [candidate, file] of candidates()) {
      if (NOT_CLASSES.has(candidate)) continue;
      if (!compiler.build([candidate]).includes(selector(candidate))) {
        unknown.push(`${candidate} (${file.slice(APP_SRC.length - 3)})`);
      }
    }
    expect(unknown).toEqual([]);
  }, 60_000);

  it('the short text colour names resolve to their theme tokens', async () => {
    const css = readFileSync(join(APP_SRC, 'app.css'), 'utf8');
    const compiler = await compileTheme(css);
    for (const name of ['primary', 'secondary', 'muted', 'heading']) {
      expect(compiler.build([`text-${name}`])).toContain(`color: var(--color-${name})`);
      expect(css).toContain(`--color-${name}: var(--text-${name});`);
    }
  });
});
