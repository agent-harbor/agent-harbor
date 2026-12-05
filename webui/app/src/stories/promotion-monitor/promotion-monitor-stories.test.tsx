/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * "promotion-monitor stories render the plugin's own output" (PMON-P1,
 * milestones/2026-11-04-Promotion-Monitor.milestones.org).
 *
 * Each story is rendered as Storybook renders it (the story's `render`, else
 * the meta's component, with the story's args) and its DOM is compared with
 * the plugin's renderers for the same state: the web panel's box holds exactly
 * `renderWeb(state)` (on the panel stories and on the Analytics screen), the
 * TUI terminal receives exactly `renderTui(state, box)`, and the inbox cards
 * carry exactly the titles of `inboxItems(state)`
 * after the host model. A story that drew its own table or text would differ.
 *
 * Each test writes its observations to its own log file under the system temp
 * directory and prints the path only when it fails.
 */

import { appendFileSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { cleanup, render, waitFor } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { MetaProvider } from '@solidjs/meta';
import type { JSX } from 'solid-js';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { renderWeb } from '../../../../../js-libs/plugin-host/plugins/promotion-monitor/render-web.mjs';
import { renderTui } from '../../../../../js-libs/plugin-host/plugins/promotion-monitor/render-tui.mjs';
import {
  inboxItems,
  type PromotionInboxItem,
} from '../../../../../js-libs/plugin-host/plugins/promotion-monitor/inbox-items.mjs';
import { withFilter } from '../../../../../js-libs/plugin-host/plugins/promotion-monitor/panel-state.mjs';
import * as panelStories from './PromotionPanel.stories';
import * as inContextStories from './PromotionInContext.stories';
import * as tuiStories from './PromotionTui.stories';
import * as inboxStories from './PromotionInbox.stories';
import { frameData } from '../tui/AnsiScreen';
import { hostCards } from '~/stand-ins/plugins';
import type { PanelState } from './fixtures';

// Rendering 83- and 166-row panels under jsdom takes seconds on a loaded host.
vi.setConfig({ testTimeout: 60_000 });

// xterm.js needs a canvas; the terminal is replaced by a recorder of what the
// story writes into it, which is what the comparison needs.
const written: string[] = [];
vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    open(): void {}
    options: Record<string, unknown> = {};
    write(data: string, done?: () => void): void {
      written.push(data);
      done?.();
    }
    reset(): void {}
    resize(): void {}
    dispose(): void {}
  },
}));

// ---- per-test log file ------------------------------------------------------

let logPath = '';
let failed = false;

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-webui-promotion-monitor-stories-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
  );
  appendFileSync(logPath, '');
  failed = false;
  context.onTestFailed(() => {
    failed = true;
  });
  written.length = 0;
});

afterEach(() => {
  cleanup();
  if (failed) console.error(`test log: ${logPath} (${statSync(logPath).size} bytes)`);
});

// ---- rendering a story as Storybook does -------------------------------------

interface StoryLike<A> {
  name?: string;
  args?: Partial<A>;
  render?: (args: A, context: unknown) => JSX.Element;
}
interface MetaLike<A> {
  component?: (props: A) => JSX.Element;
  args?: Partial<A>;
  render?: (args: A, context: unknown) => JSX.Element;
}

/** Every story a module exports, by export name. */
function storiesOf<A>(mod: Record<string, unknown>): [string, StoryLike<A>][] {
  return Object.entries(mod).filter(([k]) => k !== 'default') as [string, StoryLike<A>][];
}

/** Mount one story: its own `render`, else the meta's, else the meta's component. */
function mountStory<A>(
  meta: MetaLike<A>,
  story: StoryLike<A>,
): { args: A; container: HTMLElement } {
  const args = { ...meta.args, ...story.args } as A;
  const draw = story.render ?? meta.render ?? ((a: A) => meta.component!(a));
  // The router and head a page story's app frame expects (Storybook's global
  // decorators supply them there).
  const history = createMemoryHistory();
  history.set({ value: '/analytics' });
  const { container } = render(() => (
    <MetaProvider>
      <MemoryRouter history={history}>
        <Route path="*" component={() => draw(args, {})} />
      </MemoryRouter>
    </MetaProvider>
  ));
  return { args, container };
}

/** HTML as the DOM serialises it, so both sides of a comparison read the same. */
function normalise(html: string): string {
  const t = document.createElement('template');
  t.innerHTML = html;
  return t.innerHTML;
}

// ---- the stories -------------------------------------------------------------

describe("promotion-monitor stories render the plugin's own output", () => {
  type PanelArgs = { state: PanelState; span?: 'cell' | 'row' };
  const panels = storiesOf<PanelArgs>(panelStories);
  const inContext = storiesOf<Partial<PanelArgs>>(inContextStories);
  const tuis = storiesOf<{ state: PanelState; cols: number; rows: number }>(tuiStories);
  const inboxes = storiesOf<{ state: PanelState; kinds?: string[]; redQuietHours?: number }>(
    inboxStories,
  );

  /** The box holds the plugin's frame for the story's state, placed as the story says. */
  function expectBoxHoldsFrame(key: string, container: HTMLElement, args: PanelArgs): HTMLElement {
    const box = container.querySelector<HTMLElement>(
      '[data-testid="plugin-panel-container"] > .ah-plugin-box',
    );
    expect(box, 'the panel box of LivePluginPanels').not.toBeNull();
    expect(box!.getAttribute('data-ah-contribution')).toBe('promotion-monitor:promotions');
    const expected = normalise(renderWeb(args.state));
    log(`${key}: ${expected.length} bytes, ${args.state.rows.length} rows`);
    expect(box!.innerHTML).toBe(expected);
    // Not vacuous: the box shows one table row per visible repository.
    const visible = args.state.filter
      ? args.state.rows.filter(r => (r.phase ?? r.unclassified) === args.state.filter)
      : args.state.rows;
    expect(box!.querySelectorAll('tbody tr[data-repo]')).toHaveLength(visible.length);
    // A full-row story stretches the box over the grid row; a one-cell story does not.
    expect(box!.style.gridColumn).toBe(args.span === 'row' ? '1 / -1' : '');
    return box!;
  }

  it('the stories exist: 10 web panels, 3 on the Analytics screen, 7 TUI bands, 7 inbox stories', () => {
    expect(panels).toHaveLength(10);
    expect(inContext).toHaveLength(3);
    expect(tuis.map(([k]) => k)).toHaveLength(7);
    expect(inboxes.map(([k]) => k)).toHaveLength(7);
  });

  it.each(panels)('web panel %s: the box holds renderWeb(state)', (key, story) => {
    const { args, container } = mountStory(panelStories.default, story);
    const box = expectBoxHoldsFrame(key, container, args);
    expect(args.span ?? 'cell').toBe(key === 'RealOneCell' ? 'cell' : 'row');
    // The rows are the plugin's table, wherever there are rows to show.
    expect(box.querySelector('table.ahpm-table') !== null).toBe(args.state.rows.length > 0);
  });

  it('the real snapshot story has 83 rows, and a phase chip re-renders through the plugin', () => {
    const { args, container } = mountStory(panelStories.default, panelStories.RealSnapshot);
    const box = container.querySelector('.ah-plugin-box')!;
    expect(box.querySelectorAll('tbody tr')).toHaveLength(83);
    const chip = box.querySelector<HTMLElement>('[data-ah-action="filter:pr-red"]')!;
    chip.click();
    expect(box.innerHTML).toBe(normalise(renderWeb(withFilter(args.state, 'pr-red'))));
    expect(box.querySelectorAll('tbody tr')).toHaveLength(10);
  });

  it.each(inContext)(
    'on the Analytics screen %s: the real tiles, and the box holds the frame',
    async (key, story) => {
      const { args, container } = mountStory<Partial<PanelArgs>>(inContextStories.default, story);
      // The page reads its rollup through the ViewModel's services, then draws.
      await waitFor(() =>
        expect(container.querySelector('[data-testid="analytics-screen"]')).not.toBeNull(),
      );
      expect(container.querySelector('[data-testid="analytics-halts-total"]')!.textContent).toBe(
        '23',
      );
      if (args.state) {
        await waitFor(() => expect(container.querySelector('.ah-plugin-box')).not.toBeNull());
        expectBoxHoldsFrame(key, container, args as PanelArgs);
      } else {
        expect(container.querySelector('.ah-plugin-box')).toBeNull();
      }
    },
  );

  it.each(tuis)('TUI band %s: the terminal receives renderTui(state, box)', async (key, story) => {
    const { args, container } = mountStory(tuiStories.default, story);
    // The story imports xterm (and its stylesheet) on mount; give a loaded host time.
    await waitFor(() => expect(written).toHaveLength(1), { timeout: 20_000 });
    const frame = renderTui(args.state, { cols: args.cols, rows: args.rows });
    log(`${key} (${args.cols}x${args.rows}):\n${frame}`);
    expect(written[0]).toBe(frameData(frame));
    expect(frame.length).toBeGreaterThan(0);
    const band = container.querySelector('[data-testid="tui-band"]')!;
    expect(band.getAttribute('data-cols')).toBe(String(args.cols));
  });

  it.each(inboxes)('inbox %s: the cards carry the plugin items', (key, story) => {
    const { args, container } = mountStory(inboxStories.default, story);
    const all = inboxItems(
      args.state,
      args.redQuietHours === undefined ? {} : { redQuietHours: args.redQuietHours },
    );
    const items: PromotionInboxItem[] = args.kinds
      ? all.filter(i => args.kinds!.includes(i.kind))
      : all;
    const cards = hostCards(items);
    const titles = [...container.querySelectorAll('[data-testid="plugin-inbox-title"]')].map(
      el => el.textContent,
    );
    log(`${key}: ${titles.join(' | ')}`);
    expect(cards.length).toBeGreaterThan(0);
    expect(titles).toEqual(cards.map(c => c.title));
    // The story's card mapping is not its own oracle: the host model's order
    // (urgency descending, stable; js-libs/plugin-host/tests/
    // promotion-monitor-render.test.ts checks it against the real InboxModel)
    // computed here independently of hostCards.
    const rank: Record<string, number> = { critical: 3, high: 2, normal: 1, low: 0 };
    const hostOrder = items
      .map((item, i) => ({ item, i }))
      .sort((a, b) => rank[b.item.urgency]! - rank[a.item.urgency]! || a.i - b.i)
      .map(({ item }) => item.title);
    expect(titles).toEqual(hostOrder);
    const sources = [...container.querySelectorAll('[data-testid="plugin-inbox-card"]')].map(el =>
      el.getAttribute('data-plugin-inbox-source'),
    );
    expect(new Set(sources)).toEqual(new Set(['promotion-monitor']));
  });
});
