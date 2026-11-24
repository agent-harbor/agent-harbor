/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Design-System.md, "No left-edge accent bars": no card, row, callout or
 * selected item in the WebUI carries a coloured bar on its left edge (the
 * operator, 2026-11-24: "a very commonly used design technique by agents which
 * is turning into a cliché"). State, stage and selection are told by the
 * status or stage chip, a tinted fill, the card's hairline or brand edge, or
 * an icon. This test fails when a left-edge accent comes back in
 * webui/app/src or webui/shared/src (stories included):
 *  - a coloured left border (`border-l-<colour>`, or `border-l-2` with a
 *    colour on a box that has no other border; CSS `border-left` /
 *    `border-inline-start` in a colour);
 *  - an inset left shadow bar (`shadow-[inset_3px_0_0_…]`,
 *    `box-shadow: inset 2px 0 0 …`);
 *  - a thin coloured strip pinned to the left edge (`before:left-0
 *    before:w-[3px]`, an absolute `left-0 w-[3px] bg-…` span, a CSS
 *    `::before` / `::after` at `left: 0` a few px wide).
 * Allowed: neutral structural lines in the border tokens (`bdr`,
 * `bdr-subtle`, `bdr-interactive`, `--border-*`, the feed's `--af-guide` /
 * `--af-edge`): thread and tree guides, nested-content rails, column
 * dividers, and genuine quotes (markdown `blockquote`, a quoted selection).
 */

import { readFileSync, readdirSync, statSync } from 'node:fs';
import { join, relative, resolve } from 'node:path';
import { describe, expect, it } from 'vitest';

const ROOTS = [resolve(process.cwd(), 'src'), resolve(process.cwd(), '../shared/src')];
const WEBUI = resolve(process.cwd(), '..');

function files(dir: string): string[] {
  const out: string[] = [];
  for (const name of readdirSync(dir)) {
    if (name === 'node_modules' || name === 'dist' || name === '__tests__') continue;
    const path = join(dir, name);
    if (statSync(path).isDirectory()) out.push(...files(path));
    else if (/\.(tsx?|css)$/.test(name) && !/\.test\.tsx?$/.test(name) && !/\.d\.ts$/.test(name))
      out.push(path);
  }
  return out;
}

/** Neutral colours a left line may have: the border tokens, nothing else. */
const NEUTRAL_CLASS = /^(bdr|bdr-subtle|bdr-interactive|transparent)(\/[\w.[\]]+)?$/;
const NEUTRAL_CSS =
  /^(none|0|transparent|var\(--(border-[\w-]+|af-guide|af-edge)\))$|^\d*\.?\d+px (solid|dashed|dotted) (transparent|var\(--(border-[\w-]+|af-guide|af-edge)\))$/;

/** A line of Tailwind classes with a left-edge accent, or null. */
function classAccent(line: string): string | null {
  for (const m of line.matchAll(/(?<![\w:-])border-l-([a-z][\w-]*(?:\/[\w.[\]]+)?)/g)) {
    if (!NEUTRAL_CLASS.test(m[1]!)) return m[0];
  }
  // `border-l-2 border-brand`: a left-only border in a colour.
  if (
    /(?<![\w:-])border-l(-\d|-\[[^\]]+\])?(?![\w-])/.test(line) &&
    !/(?<![\w:-])border(-[xytrb]|-\d|-\[[^\]]+\])?(?=[\s"'`}])/.test(line)
  ) {
    const colour = line.match(
      /(?<![\w:-])border-(brand|status|lane|question|cmd|author|accent|primary|red|orange|amber|yellow|lime|green|emerald|teal|cyan|sky|blue|indigo|violet|purple|fuchsia|pink|rose)[\w/.[\]-]*/,
    );
    if (colour) return colour[0];
  }
  const inset = line.match(/shadow-\[inset_(?!0_)[\d.]+(px|rem)?_0_0[^\]]*\]/);
  if (inset) return inset[0];
  if (
    /before:left-0|after:left-0/.test(line) &&
    /(before|after):w-(\[[1-6]px\]|0\.5|1|1\.5)(?![\w.-])/.test(line)
  )
    return 'a ::before/::after strip at the left edge';
  if (
    /\babsolute\b/.test(line) &&
    /(?<![\w:-])left-0\b/.test(line) &&
    /(?<![\w:-])w-(\[[1-6]px\]|0\.5|1|px)(?![\w.-])/.test(line) &&
    /(?<![\w:-])bg-(?!bdr|surface|transparent)[a-z]/.test(line)
  )
    return 'an absolute coloured strip at the left edge';
  return null;
}

/** CSS left-edge accents: one message per offending declaration. */
function cssAccents(css: string): string[] {
  const found: string[] = [];
  const text = css.replace(/\/\*[\s\S]*?\*\//g, '');
  for (const m of text.matchAll(
    /(border-left(?:-color)?|border-inline-start(?:-color)?)\s*:\s*([^;]+);/g,
  )) {
    const value = m[2]!.trim();
    if (!NEUTRAL_CSS.test(value)) found.push(`${m[1]}: ${value}`);
  }
  for (const m of text.matchAll(/box-shadow\s*:\s*([^;]+);/g)) {
    if (/inset\s+(?!0[\s,])[\d.]+(px|rem)\s+0(px)?\s+0(px)?\s/.test(m[1]!))
      found.push(`box-shadow: ${m[1]!.trim()}`);
  }
  for (const m of text.matchAll(/([^{}]*::?(?:before|after)[^{}]*)\{([^{}]*)\}/g)) {
    const body = m[2]!;
    const left = /(^|[;\s])(left|inset-inline-start)\s*:\s*0(px)?\s*;/.test(body);
    const thin = /(^|[;\s])width\s*:\s*[1-6](\.\d+)?px\s*;/.test(body);
    const tall = /(^|[;\s])(top\s*:\s*0|bottom\s*:\s*0|height\s*:\s*100%)/.test(body);
    if (left && thin && tall && /background(-color)?\s*:/.test(body))
      found.push(`a left-edge strip in ${m[1]!.trim()}`);
  }
  return found;
}

describe('no left-edge accent bars (Design-System.md)', () => {
  it('recognizes the patterns it guards against', () => {
    expect(classAccent(`classList={{ 'border-l-2 border-l-brand': x }}`)).toBe('border-l-brand');
    expect(classAccent(`'border-l-2 border-brand-primary bg-brand-primary/10'`)).toBe(
      'border-brand-primary',
    );
    expect(
      classAccent(`'border-brand bg-brand/[0.06] shadow-[inset_3px_0_0_var(--brand-primary)]'`),
    ).toMatch(/inset_3px/);
    expect(
      classAccent(
        `'before:absolute before:top-1.5 before:left-0 before:w-[3px] before:rounded-full'`,
      ),
    ).not.toBeNull();
    expect(
      classAccent(
        `<span class="absolute left-0 top-1 bottom-1 w-[3px] rounded-r bg-brand-primary" />`,
      ),
    ).not.toBeNull();
    expect(
      cssAccents(
        '.x { border-left: 2px solid color-mix(in oklch, var(--author-agent) 75%, transparent); }',
      ),
    ).toHaveLength(1);
    expect(cssAccents('.x { box-shadow: inset 2px 0 0 var(--brand-primary); }')).toHaveLength(1);
    expect(
      cssAccents(
        '.x::before { position: absolute; left: 0; top: 0; bottom: 0; width: 3px; background: var(--status-error); }',
      ),
    ).toHaveLength(1);
    // Allowed: neutral lines, full frames, rings.
    expect(classAccent('class="flex flex-col border-l border-bdr"')).toBeNull();
    expect(classAccent('class="border-l-2 border-bdr-subtle pl-3"')).toBeNull();
    expect(classAccent('class="rounded-r-md border border-l-0 border-brand"')).toBeNull();
    expect(classAccent(`'shadow-[inset_0_0_0_1px_var(--brand-primary)]'`)).toBeNull();
    expect(
      cssAccents(
        '.x { border-left: 2px solid var(--af-guide); box-shadow: inset 0 0 0 1px var(--af-edge); }',
      ),
    ).toEqual([]);
  });

  it('finds none in the app and shared sources', () => {
    const offenders: string[] = [];
    for (const root of ROOTS) {
      for (const path of files(root)) {
        const source = readFileSync(path, 'utf8');
        const where = relative(WEBUI, path);
        if (path.endsWith('.css')) {
          for (const hit of cssAccents(source)) offenders.push(`${where}: ${hit}`);
          continue;
        }
        source.split('\n').forEach((line, i) => {
          const hit = classAccent(line);
          if (hit) offenders.push(`${where}:${i + 1}: ${hit}`);
        });
      }
    }
    expect(offenders).toEqual([]);
  });
});
