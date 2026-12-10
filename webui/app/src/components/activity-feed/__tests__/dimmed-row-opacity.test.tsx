/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FEED-40: a row after a pending fork (`.af[data-dimmed]`) draws its text in
 * --text-muted at full strength; only marks fade. Any `opacity` below 1 on a
 * text's own element or on an ancestor inside the row multiplies into that
 * text and takes --text-muted under the 4.5:1 FEED-40 promises (0.75 of it is
 * 3.22:1 in the light theme). The contrast test in
 * webui/app/src/__tests__/theme-contrast.test.ts reads only the dimmed rule's
 * own declarations, so this test renders the parts that set an opacity of
 * their own (an answered question's unchosen choice, a low-priority plan
 * entry) inside a dimmed row with the feed's stylesheet loaded and checks the
 * opacity every text inherits.
 */

import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

import { cleanup, render } from '@solidjs/testing-library';
import { afterEach, beforeAll, describe, expect, it } from 'vitest';

import { PlanCard } from '@agent-harbor/webui-shared/components/task-details/cards/PlanCard';

const FEED_CSS = readFileSync(
  resolve(__dirname, '../../../../../shared/src/components/activity-feed/activity-feed.css'),
  'utf8',
);

/**
 * Tailwind's unprefixed opacity utilities: `opacity-75`, which PlanCard gives
 * a low-priority entry, and `opacity-70`, the phone-width fade a page card's
 * control box must not carry since it holds the timestamp (ActivityCard tones
 * down only its icon buttons, with `max-sm:`). The app's compiled Tailwind is
 * not available under jsdom, so they are declared here; utilities behind a
 * breakpoint (`sm:`, `max-sm:`) are media queries jsdom does not evaluate,
 * and theme-contrast.test.ts holds those icon buttons to 3:1. Tailwind v4 emits them
 * in its `utilities` layer, which loses to the feed's rules (in no layer).
 * jsdom's CSSOM drops `@layer` blocks and its cascade applies matching rules
 * in source order, so the stub is in no layer and comes before the feed's
 * stylesheet, which gives the same order of precedence.
 */
const TAILWIND_STUB = '.opacity-70 { opacity: 0.7; } .opacity-75 { opacity: 0.75; }';

/** The marks a dimmed row fades on purpose (activity-feed.css, FEED-40). */
const MARK = '.af-mark, .af-lead, .af-pipe-note-dot, [data-mark]';

/**
 * The product of the opacities from `el` up to and including `row`: what the
 * text of `el` is drawn at relative to its colour.
 */
function inheritedOpacity(el: Element, row: Element): number {
  let product = 1;
  for (let node: Element | null = el; node; node = node.parentElement) {
    product *= Number(getComputedStyle(node).opacity || '1');
    if (node === row) break;
  }
  return product;
}

/** Every element in `row` with text of its own that is not part of a mark. */
function textElements(row: Element): Element[] {
  return [...row.querySelectorAll('*')].filter(
    el =>
      !el.closest(MARK) &&
      [...el.childNodes].some(n => n.nodeType === Node.TEXT_NODE && n.textContent?.trim()),
  );
}

describe('FEED-40: no text in a dimmed row is faded by an opacity', () => {
  beforeAll(() => {
    const style = document.createElement('style');
    style.textContent = `${TAILWIND_STUB}\n${FEED_CSS}`;
    document.head.append(style);
  });

  afterEach(() => cleanup());

  it('keeps an answered question’s unchosen choice and a low-priority plan entry at full strength', () => {
    const { container } = render(() => (
      <div data-activity-feed>
        <div class="af" data-dimmed data-testid="row">
          <div class="af-choices">
            <button type="button" class="af-choice" disabled>
              Unchosen option
            </button>
            <button type="button" class="af-choice" data-chosen disabled>
              Chosen option
            </button>
          </div>
          <PlanCard
            timestamp="10:00"
            entries={[
              { content: 'Low-priority entry', status: 'pending', priority: 'low' },
              { content: 'High-priority entry', status: 'pending', priority: 'high' },
            ]}
          />
        </div>
      </div>
    ));
    const row = container.querySelector('[data-testid="row"]');
    if (!row) throw new Error('the dimmed row did not render');

    const texts = textElements(row);
    // The probe reaches the parts under test, not only the parts beside them.
    expect(texts.map(el => el.textContent?.trim())).toEqual(
      expect.arrayContaining(['Unchosen option', 'Low-priority entry']),
    );
    const faded = texts
      .map(el => ({ text: el.textContent?.trim(), opacity: inheritedOpacity(el, row) }))
      .filter(t => t.opacity < 1);
    expect(faded).toEqual([]);
  });

  it('still fades a disabled choice outside a dimmed row (control)', () => {
    const { container } = render(() => (
      <div data-activity-feed>
        <div class="af" data-testid="row">
          <button type="button" class="af-choice" disabled>
            Unchosen option
          </button>
        </div>
      </div>
    ));
    const choice = container.querySelector('.af-choice');
    if (!choice) throw new Error('the choice did not render');
    expect(getComputedStyle(choice).opacity).toBe('0.75');
  });
});
