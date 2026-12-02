/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The keyboard focus ring is one Design System token (the operator's decision
 * of 2026-11-30, call-surfaces q5; Design-System.md, "Focus States"):
 * `--focus-ring-width`, 3 px, 6 px under `data-display="large"` (WCALL-AREQ10),
 * in `--border-active`. Markup draws it with the `focus-ring` utility (or
 * `focus-ring-after` / `focus-ring-within`), never with a raw
 * `focus-visible:ring-2`, `focus:ring-1` or `focus-visible:outline-2`: those
 * left about a hundred controls at 1 or 2 px in five colours, and a large
 * screen could not widen them. Component CSS reads the token the same way.
 *
 * Three checks: the markup names no raw focus ring class, the utilities
 * compile to the token, and no CSS focus rule names a raw width.
 *
 * @vitest-environment node
 */

import { readdirSync, readFileSync, statSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join, relative, resolve } from 'node:path';

import postcss from 'postcss';
import { compile } from 'tailwindcss';
import { describe, expect, it } from 'vitest';

const APP_SRC = resolve(__dirname, '..');
const SHARED_SRC = resolve(__dirname, '../../../shared/src');
const WEBUI = resolve(__dirname, '../../..');

/**
 * A focus-state ring or outline class: `focus-visible:ring-2`,
 * `focus:ring-brand`, `focus-visible:outline-2`, `focus-within:ring-1`,
 * `focus-visible:after:ring-2`, with any variants in front.
 */
const FOCUS_RING_CLASS =
  /(?<=^|["'`\s{])(?:[\w-]+(?:\[[^\]\s]*\])?:)*(?:focus|focus-visible|focus-within):(?:after:|before:)?(?:ring|outline)(?:-[^\s"'`}]+)?(?=$|["'`\s}])/g;

/**
 * What a focus-state class may still say: a reset that suppresses the browser's
 * own outline or the ring in a pressed state (`ring-0`, `outline-none`), and
 * the ring's geometry, which the utility honours (`ring-inset` for a control
 * flush against a clipping edge, `ring-offset-N` with its surface colour).
 */
const ALLOWED_SUFFIX = /:(?:ring-0|ring-inset|ring-offset-[\w-]+|outline-none|outline-hidden)$/;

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

function cssFiles(dir: string): string[] {
  const files: string[] = [];
  for (const name of readdirSync(dir)) {
    if (name === 'node_modules') continue;
    const path = join(dir, name);
    if (statSync(path).isDirectory()) files.push(...cssFiles(path));
    else if (name.endsWith('.css')) files.push(path);
  }
  return files;
}

async function loadStylesheet(id: string, base: string) {
  const require = createRequire(join(base, 'noop.js'));
  const path = id.startsWith('.')
    ? resolve(base, id)
    : require.resolve(id === 'tailwindcss' ? 'tailwindcss/index.css' : id);
  return { path, base: dirname(path), content: readFileSync(path, 'utf8') };
}

/**
 * CSS focus rules that keep their own edge, each a different state than the
 * focus ring (Design-System.md, "selection"): a menu row's keyboard highlight
 * is the hover fill with a 1 px brand outline, shared with the combobox's
 * `data-highlighted` row while DOM focus stays in its input.
 */
const OWN_EDGE_SELECTORS = [/\.popup-item/, /\.popup-row/];

describe('the focus ring token', () => {
  it('no component draws a focus ring with a raw ring or outline class', () => {
    const offenders: string[] = [];
    for (const file of [...sourceFiles(APP_SRC), ...sourceFiles(SHARED_SRC)]) {
      const lines = readFileSync(file, 'utf8').split('\n');
      lines.forEach((line, i) => {
        for (const match of line.matchAll(FOCUS_RING_CLASS)) {
          if (ALLOWED_SUFFIX.test(match[0])) continue;
          offenders.push(`${relative(WEBUI, file)}:${i + 1}: ${match[0]}`);
        }
      });
    }
    // Use `focus-ring` (or `focus-ring-after` / `focus-ring-within`):
    // --focus-ring-width in --border-active on :focus-visible.
    expect(offenders).toEqual([]);
  });

  it('the utilities draw --focus-ring-width in --border-active on keyboard focus', async () => {
    const css = readFileSync(join(APP_SRC, 'app.css'), 'utf8');
    expect(css).toMatch(/:root\s*{\s*--focus-ring-width:\s*3px;/);
    expect(css).toMatch(/\[data-display='large'\]\s*{\s*--focus-ring-width:\s*6px;/);
    /** The lines of CSS a candidate adds to the theme's own (a fresh compiler each). */
    const generated = async (candidate: string) => {
      const compiler = await compile(css, { base: APP_SRC, loadStylesheet });
      const base = new Set(compiler.build([]).split('\n'));
      return compiler
        .build([candidate])
        .split('\n')
        .filter(line => !base.has(line))
        .join('\n');
    };
    const ring = await generated('focus-ring');
    const after = await generated('focus-ring-after');
    const within = await generated('focus-ring-within');
    expect(ring).toMatch(/\.focus-ring\s*{\s*&:focus-visible|\.focus-ring:focus-visible/);
    expect(after).toMatch(/:focus-visible::after|&::after/);
    expect(within).toContain(':has(:focus-visible)');
    for (const built of [ring, after, within]) {
      expect(built).toContain('var(--focus-ring-width)');
      expect(built).toContain('var(--border-active)');
    }
  }, 60_000);

  it('no CSS focus rule names a raw ring width', () => {
    const offenders: string[] = [];
    for (const file of [...cssFiles(APP_SRC), ...cssFiles(SHARED_SRC)]) {
      postcss.parse(readFileSync(file, 'utf8')).walkRules(rule => {
        if (!/:focus(?:-visible|-within)?\b|:has\(:focus/.test(rule.selector)) return;
        if (OWN_EDGE_SELECTORS.some(own => own.test(rule.selector))) return;
        rule.walkDecls(/^(?:outline|outline-width|box-shadow)$/, decl => {
          if (decl.parent !== rule) return;
          // A width in px other than 0 must be the token.
          if (/(?<![\w.-])(?!0px)\d*\.?\d+px/.test(decl.value)) {
            offenders.push(
              `${relative(WEBUI, file)}:${decl.source?.start?.line}: ${rule.selector} { ${decl.prop}: ${decl.value} }`,
            );
          }
        });
      });
    }
    expect(offenders).toEqual([]);
  });
});
