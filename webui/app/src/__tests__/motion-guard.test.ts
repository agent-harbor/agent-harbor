/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Design-System.md, "Motion": the operator (2026-11-25), "The use of
 * animations should be controlled by a configuraton value everywhere". Every
 * duration goes through the motion tokens or the motion helper, so the
 * `ui.motion` switch and the `ui.motionSpeed` factor reach it. This test fails
 * when webui/app/src, webui/shared/src or the Desktop App's renderer windows
 * drawn on the WebUI's tokens (electron-app/src/renderer: the onboarding
 * wizard and the Health page; stories excluded: Storybook-only effects)
 * gains:
 *  - a `'smooth'` scroll behaviour anywhere but lib/motion.ts: script scrolls
 *    pass `behavior: scrollBehavior()`;
 *  - a numeric or arbitrary Tailwind duration (`duration-200`,
 *    `duration-[250ms]`, `[animation-duration:3s]`): use `duration-fast|base|slow`
 *    or a multiple of a token (`[animation-duration:calc(var(--motion-duration-cycle)*3)]`);
 *  - a raw `ms`/`s` duration in an inline `transition` / `animation` style;
 *  - a raw `ms`/`s` duration in CSS outside the motion tokens: allowed only in
 *    a `--motion-duration-*` definition and as `0s` in a
 *    `[data-motion='off']` rule (app.css, "Motion Tokens" and "Motion Off").
 * Comments are not scanned.
 */

import { readFileSync, readdirSync, statSync } from 'node:fs';
import { join, relative, resolve } from 'node:path';
import { describe, expect, it } from 'vitest';

const ROOTS = [
  resolve(process.cwd(), 'src'),
  resolve(process.cwd(), '../shared/src'),
  resolve(process.cwd(), '../../electron-app/src/renderer'),
];
const WEBUI = resolve(process.cwd(), '..');
/** The one module that may name the smooth behaviour. */
const HELPER = 'shared/src/lib/motion.ts';

function files(dir: string): string[] {
  const out: string[] = [];
  for (const name of readdirSync(dir)) {
    if (['node_modules', 'dist', '__tests__', 'stories'].includes(name)) continue;
    const path = join(dir, name);
    if (statSync(path).isDirectory()) out.push(...files(path));
    else if (
      /\.(tsx?|css)$/.test(name) &&
      !/\.(test|stories)\.tsx?$/.test(name) &&
      !/\.d\.ts$/.test(name)
    )
      out.push(path);
  }
  return out;
}

/** The source with comments blanked out (lines kept, so line numbers hold). */
function withoutComments(source: string, css: boolean): string {
  const blank = (m: string) => m.replace(/[^\n]/g, ' ');
  const block = source.replace(/\/\*[\s\S]*?\*\//g, blank);
  return css
    ? block
    : block.replace(
        /(^|[^:'"`\\])\/\/[^\n]*/g,
        (m, lead: string) => lead + blank(m.slice(lead.length)),
      );
}

const RAW = /(?<![\w.-])\d*\.?\d+m?s(?![\w-])/;
const NUMERIC_DURATION_CLASS = /(?<![\w-])duration-(\d+|\[[^\]]*\])(?![\w-])/;
const ARBITRARY_DURATION = /\[(animation|transition)-duration:(?![^\]]*var\(--motion-)[^\]]*\]/;
const INLINE_STYLE = /(transition|animation(-duration)?)['"]?\s*:\s*[`'"][^`'"]*/;

/** A line of script with motion that bypasses the switch, or null. */
function scriptFinding(path: string, line: string): string | null {
  if (path !== HELPER && /(['"`])smooth\1/.test(line)) return "a raw 'smooth' scroll";
  const cls = line.match(NUMERIC_DURATION_CLASS);
  if (cls) return cls[0];
  const arbitrary = line.match(ARBITRARY_DURATION);
  if (arbitrary) return arbitrary[0];
  const style = line.match(INLINE_STYLE);
  if (style && RAW.test(style[0])) return style[0];
  return null;
}

/** The raw durations of a stylesheet outside the motion tokens. */
function cssFindings(source: string): { line: number; text: string }[] {
  const found: { line: number; text: string }[] = [];
  const css = withoutComments(source, true);
  // Each declaration with the selector of the rule it is in.
  const rule = /([^{}]*)\{([^{}]*)\}/g;
  for (const m of css.matchAll(rule)) {
    const selector = m[1]!.trim();
    const offMotion = /\[data-motion=['"]off['"]\]/.test(selector);
    const bodyStart = m.index! + m[1]!.length + 1;
    for (const d of m[2]!.matchAll(/([\w-]+)\s*:\s*([^;]*)/g)) {
      const [, property, value] = d;
      if (!RAW.test(value!)) continue;
      if (/^--motion-duration-/.test(property!)) continue;
      if (offMotion && /^0s(\s*!important)?$/.test(value!.trim())) continue;
      const at = bodyStart + d.index!;
      found.push({
        line: css.slice(0, at).split('\n').length,
        text: `${property}: ${value!.trim()}`,
      });
    }
  }
  return found;
}

describe('motion goes through the one switch (Design-System.md "Motion")', () => {
  const sources = ROOTS.flatMap(files);

  it('the scan sees the sources', () => {
    expect(sources.length).toBeGreaterThan(100);
    expect(sources.some(path => path.endsWith('app.css'))).toBe(true);
    expect(sources.some(path => path.endsWith('wizard.css'))).toBe(true);
  });

  it('no script scroll, Tailwind duration or inline style names its own motion', () => {
    const findings: string[] = [];
    for (const path of sources.filter(p => !p.endsWith('.css'))) {
      const name = relative(WEBUI, path);
      const lines = withoutComments(readFileSync(path, 'utf8'), false).split('\n');
      lines.forEach((line, i) => {
        const finding = scriptFinding(name, line);
        if (finding) findings.push(`${name}:${i + 1}: ${finding}`);
      });
    }
    expect(findings).toEqual([]);
  });

  it('no stylesheet names a raw duration outside the motion tokens', () => {
    const findings: string[] = [];
    for (const path of sources.filter(p => p.endsWith('.css'))) {
      const name = relative(WEBUI, path);
      for (const f of cssFindings(readFileSync(path, 'utf8')))
        findings.push(`${name}:${f.line}: ${f.text}`);
    }
    expect(findings).toEqual([]);
  });

  it('the rules catch what they are for', () => {
    expect(
      scriptFinding('app/src/x.tsx', "el.scrollIntoView({ behavior: 'smooth' })"),
    ).not.toBeNull();
    expect(scriptFinding(HELPER, "return on ? 'smooth' : 'auto';")).toBeNull();
    expect(scriptFinding('x', 'class="transition-all duration-300"')).toBe('duration-300');
    expect(scriptFinding('x', 'class="transition-all duration-slow"')).toBeNull();
    expect(scriptFinding('x', 'class="[animation-duration:3s]"')).not.toBeNull();
    expect(
      scriptFinding('x', 'class="[animation-duration:calc(var(--motion-duration-cycle)*3)]"'),
    ).toBeNull();
    expect(scriptFinding('x', "transition: 'width 150ms ease-out',")).not.toBeNull();
    expect(scriptFinding('x', "transition: 'width var(--motion-duration-fast)',")).toBeNull();
    expect(cssFindings('.a { transition: color 120ms; }')).toHaveLength(1);
    expect(cssFindings('.a { animation: x 1.4s infinite; }')).toHaveLength(1);
    expect(cssFindings('.a { transition: color var(--motion-duration-fast); }')).toEqual([]);
    expect(
      cssFindings(':root { --motion-duration-fast: calc(120ms * var(--motion-scale)); }'),
    ).toEqual([]);
    expect(
      cssFindings(":root[data-motion='off'] * { transition-duration: 0s !important; }"),
    ).toEqual([]);
    expect(cssFindings('/* 200ms */ .a { color: red; }')).toEqual([]);
  });
});
