/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';

const read = (path: string) => readFileSync(join(__dirname, path), 'utf8');
const css = read('../../../app.css');

/** The width of `ch` in the cards' 12 px text, as Chromium lays it out. */
const CH_PX = 6.67;
/** The grid's gap (0.5rem). */
const GAP_PX = 8;

const token = (name: string): number => {
  const match = new RegExp(`--${name}:\\s*(\\d+)ch;`).exec(css);
  expect(match, `--${name}`).not.toBeNull();
  return Number(match![1]);
};

/**
 * The columns `.prose-card-grid` lays out in a sidebar `width` px wide (its
 * content box): one below the split, else as many columns of at least the
 * minimum as fit (`repeat(auto-fit, minmax(min(100%, min), 1fr))`).
 */
function layout(width: number, minPx: number, splitPx: number) {
  const columns =
    width < splitPx ? 1 : Math.max(1, Math.floor((width + GAP_PX) / (minPx + GAP_PX)));
  const card = (width - (columns - 1) * GAP_PX) / columns;
  return { columns, card, used: columns * card + (columns - 1) * GAP_PX };
}

describe('the prose cards fill the sidebar in columns (the operator, 2026-11-19)', () => {
  it('the theme has the minimum card width and the split width as tokens, in ch', () => {
    expect(token('card-min')).toBeGreaterThanOrEqual(36);
    expect(token('card-min')).toBeLessThanOrEqual(44);
    expect(token('card-split')).toBeGreaterThan(token('card-min'));
    expect(css).toMatch(
      /\.prose-card-grid\s*\{[^}]*grid-template-columns:\s*repeat\(\s*auto-fit,\s*minmax\(min\(100%,\s*var\(--card-min\)\),\s*1fr\)\s*\)/,
    );
    // Nothing caps the text inside a card any more.
    expect(css).not.toMatch(/\.prose-measure|--measure-prose/);
  });

  it('the container query repeats --card-split in px', () => {
    const query =
      /@container \(width < (\d+)px\)\s*\{\s*\.prose-card-grid\s*\{\s*grid-template-columns:\s*minmax\(0, 1fr\)/.exec(
        css,
      );
    expect(query).not.toBeNull();
    expect(Number(query![1])).toBeCloseTo(token('card-split') * CH_PX, -1);
  });

  it.each([400, 700, 1000, 1400])(
    'at a %i px sidebar: no room left at the right, and the cards between min and twice min',
    sidebar => {
      // The sidebar's scroller pads its content by 8 px a side.
      const width = sidebar - 16;
      const minPx = token('card-min') * CH_PX;
      const { columns, card, used } = layout(width, minPx, token('card-split') * CH_PX);
      expect(used).toBeCloseTo(width, 5);
      if (columns > 1) {
        expect(card).toBeGreaterThanOrEqual(minPx);
        expect(card).toBeLessThan(2 * minPx + GAP_PX);
      }
      // About 40 to 80 characters a line in every case but the narrowest one column.
      if (columns > 1 || width >= minPx) expect(card / CH_PX).toBeLessThanOrEqual(82);
    },
  );

  it('the requirement, spec and implementation cards and the AREQ scope rows use it; tests and code do not', () => {
    const sidebar = read('../ChangesSidebar.tsx');
    // Spec changes, implementation details, the approval cards, the AREQ
    // scope rows and the undelivered groups: five grids.
    expect(sidebar.match(/class=\{PROSE_CARD_GRID\}/g)).toHaveLength(5);
    // The scope rows share the approval cards' grid, so the two grids'
    // columns and gutter line up (Design-System.md, "Borders", point 5).
    const scope = sidebar.slice(0, sidebar.indexOf('data-testid={`areq-scope-'));
    expect(scope.slice(scope.lastIndexOf('<ul '))).toContain('class={PROSE_CARD_GRID}');
    const tests = sidebar.slice(sidebar.indexOf('function TestsByMilestone'));
    expect(tests.slice(0, tests.indexOf('\nfunction ', 1))).not.toContain('PROSE_CARD_GRID');
    expect(sidebar + read('../AreqCard.tsx')).not.toContain('prose-measure');
  });

  it("a group's one wide card flows its prose into two columns of 45 to 75 ch (the operator, 2026-11-25)", () => {
    // "Two text columns": only for a grid's only card, two columns once two
    // 45ch columns fit, never more than 75ch each, paragraphs kept whole.
    const rule = /\.prose-card-grid > :only-child \.prose-columns \{([^}]*)\}/.exec(css);
    expect(rule).not.toBeNull();
    expect(rule![1]).toMatch(/columns:\s*2 45ch;/);
    expect(rule![1]).toMatch(/max-width:\s*calc\(150ch \+ var\(--spacing-gutter-page\)\)/);
    expect(css).toMatch(
      /\.prose-card-grid > :only-child \.prose-columns > \* \{\s*break-inside: avoid-column;/,
    );
    // 45ch at most twice in a column, so a column is 45..75ch wide.
    const max = (150 + 24 / CH_PX) / 2;
    expect(max).toBeLessThanOrEqual(77);
    const card = read('../AreqCard.tsx');
    expect(card).toMatch(/prose-columns space-y-1\.5/);
    expect(card).toMatch(/long\(\) \? 'prose-columns' : ''/);
  });
});
