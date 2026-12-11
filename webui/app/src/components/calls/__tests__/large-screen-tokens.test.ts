/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The classes large-screen mode may draw with (specs/WebUI-PRD.md
 * WCALL-AREQ9; ux-home's Storybook review of 2026-12-09):
 *
 * - text only in `--text-primary` (`text-primary`), so the theme test's 7:1
 *   pair (`theme-contrast.test.ts`, "large-screen mode") is the only one
 *   drawn: no secondary or muted text, no white on a coloured fill;
 * - on the page surface only (`bg-surface-page`; the Undo countdown's track
 *   and fill carry no text): no popup or status fills;
 * - no type below the 32 px body (1.667vw on a 1920 px wide viewport);
 * - the ring banner in the page's flow, never `fixed` or `absolute` over the
 *   call it rings across.
 *
 * It reads the components' source: the rule is about the classes written,
 * and jsdom computes no Tailwind styles. The layout itself is checked in a
 * browser by the RingBanner story's play function.
 *
 * @vitest-environment node
 */

import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

import { describe, expect, it } from 'vitest';

const DIR = resolve(__dirname, '../large-screen');
const FILES = ['LargeScreenCall.tsx', 'LargeVerdictCard.tsx', 'LargeRingBanner.tsx'];

/** Each class list in a file: `class="…"`, class template literals and class constants. */
function classLists(file: string): string[][] {
  const source = readFileSync(resolve(DIR, file), 'utf8');
  return [
    ...source.matchAll(/class="([^"]*)"/g),
    ...source.matchAll(/class=\{`([^`]*)`\}/g),
    ...source.matchAll(/^const \w+ =\s*'([^']*)';/gm),
  ].map(m =>
    m[1]!
      .replace(/\$\{[^}]*\}/g, ' ')
      .split(/\s+/)
      .filter(Boolean),
  );
}

/** Every class token in a file. */
const classTokens = (file: string) => classLists(file).flat();

/** The countdown's track and fill: no text on them. */
const TEXTLESS_FILLS = new Set(['bg-surface-hover', 'bg-brand']);

describe('large-screen mode classes (WCALL-AREQ9)', () => {
  for (const file of FILES) {
    it(`${file} draws text only in text-primary`, () => {
      const colours = classTokens(file).filter(
        token =>
          /^text-(?!\[|primary$|left$|right$|center$|xs$|sm$|base$|lg$|xl$|\dxl$)/.test(token) &&
          !token.startsWith('text-['),
      );
      expect(colours).toEqual([]);
    });

    it(`${file} draws on the page surface only`, () => {
      const fills = classTokens(file).filter(
        token => /^bg-/.test(token) && token !== 'bg-surface-page' && !TEXTLESS_FILLS.has(token),
      );
      expect(fills).toEqual([]);
    });

    it(`${file} sets no type below the 32 px body`, () => {
      const small = classTokens(file).filter(token => {
        const m = /^text-\[([\d.]+)vw\]$/.exec(token);
        return m !== null && Number(m[1]) < 1.667;
      });
      expect(small).toEqual([]);
    });
  }

  it('the ring banner is in the page flow, not laid over the call', () => {
    const positioned = classTokens('LargeRingBanner.tsx').filter(token =>
      /^(fixed|absolute|sticky|z-\d+|inset-|top-)/.test(token),
    );
    expect(positioned).toEqual([]);
  });

  it('the bar fill is the only brand fill, and it carries no text', () => {
    const brandFills = FILES.flatMap(classLists).filter(list => list.includes('bg-brand'));
    expect(brandFills).toHaveLength(1);
    expect(brandFills[0]).toContain('transition-[width]');
  });
});
