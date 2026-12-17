/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CFM-P1 "cloud-fit stories render the plugin's own output"
 * (milestones/2026-12-15-Workspace-Cloud-Fit-Panel.milestones.org).
 *
 * Each story is rendered as Storybook renders it, and its DOM is compared with
 * the plugin's renderers for the same state: the web panel's box holds
 * exactly `renderWeb(state)` and spans the grid row (or not, for the one-cell
 * story); a click in the box re-renders through the plugin's `reduceEvent`;
 * the TUI terminal receives exactly `renderTui(state, box)`; the inbox cards
 * carry exactly `inboxItems(state)`'s titles in the host's urgency order. A
 * story that drew its own table or text would differ.
 *
 * Mocks: xterm.js needs a canvas jsdom does not have, so the terminal is
 * replaced by a recorder of what the story writes into it, which is what the
 * comparison needs.
 */

import { cleanup, render, waitFor } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { MetaProvider } from '@solidjs/meta';
import type { JSX } from 'solid-js';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { renderWeb } from '../../../../../js-libs/plugin-host/plugins/cloud-fit-monitor/render-web.mjs';
import { renderTui } from '../../../../../js-libs/plugin-host/plugins/cloud-fit-monitor/render-tui.mjs';
import { inboxItems } from '../../../../../js-libs/plugin-host/plugins/cloud-fit-monitor/inbox-items.mjs';
import {
  reduceEvent,
  visibleRows,
} from '../../../../../js-libs/plugin-host/plugins/cloud-fit-monitor/panel-state.mjs';
import * as panelStories from './CloudFitPanel.stories';
import * as tuiStories from './CloudFitTui.stories';
import * as inboxStories from './CloudFitInbox.stories';
import { frameData } from '../tui/AnsiScreen';
import type { PanelState } from './fixtures';

vi.setConfig({ testTimeout: 60_000 });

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

beforeEach(() => {
  written.length = 0;
});
afterEach(() => cleanup());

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

function storiesOf<A>(mod: Record<string, unknown>): [string, StoryLike<A>][] {
  return Object.entries(mod).filter(([k]) => k !== 'default') as [string, StoryLike<A>][];
}

function mountStory<A>(
  meta: MetaLike<A>,
  story: StoryLike<A>,
): { args: A; container: HTMLElement } {
  const args = { ...meta.args, ...story.args } as A;
  const draw = story.render ?? meta.render ?? ((a: A) => meta.component!(a));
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

function normalise(html: string): string {
  const t = document.createElement('template');
  t.innerHTML = html;
  return t.innerHTML;
}

describe("cloud-fit stories render the plugin's own output", () => {
  type PanelArgs = { state: PanelState; span?: 'cell' | 'row' };
  const panels = storiesOf<PanelArgs>(panelStories);
  const tuis = storiesOf<{ state: PanelState; cols: number; rows: number }>(tuiStories);
  const inboxes = storiesOf<{ state: PanelState }>(inboxStories);

  function boxOf(container: HTMLElement): HTMLElement {
    const box = container.querySelector<HTMLElement>(
      '[data-testid="plugin-panel-container"] > .ah-plugin-box',
    );
    expect(box, 'the panel box of LivePluginPanels').not.toBeNull();
    return box!;
  }

  it('the stories exist: 12 web panels, 6 TUI bands, 2 inbox stories', () => {
    expect(panels).toHaveLength(12);
    expect(tuis).toHaveLength(6);
    expect(inboxes).toHaveLength(2);
  });

  it.each(panels)('web panel %s: the box holds renderWeb(state)', (key, story) => {
    const { args, container } = mountStory(panelStories.default, story);
    const box = boxOf(container);
    expect(box.getAttribute('data-ah-contribution')).toBe('cloud-fit-monitor:cloud-fit');
    expect(box.innerHTML).toBe(normalise(renderWeb(args.state)));
    // Not vacuous: one table row per visible repository.
    expect(box.querySelectorAll('tbody tr[data-repo]')).toHaveLength(
      visibleRows(args.state).length,
    );
    expect(box.style.gridColumn).toBe(key === 'OneCell' ? '' : '1 / -1');
  });

  it('a tier chip, the rental calculator and a sort header re-render through the plugin', async () => {
    const { args, container } = mountStory(panelStories.default, panelStories.Workspace);
    const box = boxOf(container);
    expect(box.querySelectorAll('tbody tr[data-repo]').length).toBeGreaterThan(0);
    // Default order: the fitting repositories come before the incomplete ones.
    const keys = [...box.querySelectorAll('tbody tr[data-repo]')].map(tr =>
      tr.getAttribute('data-repo'),
    );
    expect(keys).toEqual(visibleRows(args.state).map(r => r.key));
    expect(keys.indexOf('main:alpha-service')).toBeGreaterThanOrEqual(0);
    expect(keys.indexOf('main:alpha-service')).toBeLessThan(keys.indexOf('main:beta-lib'));
    box.querySelector<HTMLElement>('[data-ah-action="tier:cursor-cloud"]')!.click();
    let cursor = reduceEvent(args.state, { type: 'action', name: 'tier:cursor-cloud' })!;
    expect(box.innerHTML).toBe(normalise(renderWeb(cursor)));
    // The hardware line below the tier selector followed the click.
    expect(box.querySelector('.ahcf-tierspec')!.textContent).toBe(
      'Cursor Cloud 4 vCPU · 15.6 GiB RAM, no swap · 247 GiB disk · free at the 2026-12-15 probe',
    );
    // The rental calculator's inputs re-render through the plugin, as the panel sends them.
    // Cursor Cloud at 24 h/day: CX43 at its €16.49 cap plus a 106 GB volume (€5.51).
    const hours = box.querySelector<HTMLInputElement>('[data-ah-model="rent-hours"]')!;
    hours.value = '24';
    hours.dispatchEvent(new Event('input', { bubbles: true }));
    await waitFor(() =>
      expect(
        box.querySelector('[data-provider="Hetzner"] [data-rent="monthly"]')!.textContent,
      ).toBe('€22.00/mo'),
    );
    cursor = reduceEvent(cursor, { type: 'input', name: 'rent-hours', value: '24' })!;
    expect(box.innerHTML).toBe(normalise(renderWeb(cursor)));
    box.querySelector<HTMLElement>('[data-ah-action="sort:bundle"]')!.click();
    const sorted = reduceEvent(cursor, { type: 'action', name: 'sort:bundle' })!;
    expect(box.innerHTML).toBe(normalise(renderWeb(sorted)));
    expect(box.querySelector('tbody tr[data-repo]')!.getAttribute('data-repo')).toBe(
      'main:gamma-app',
    );
  });

  it('a develop-set checkbox re-renders the overlap and the tier verdict through the plugin', () => {
    const { args, container } = mountStory(panelStories.default, panelStories.DevelopSet);
    const box = boxOf(container);
    const sec = () => box.querySelector('section.ahcf-devset[data-devset="main:alpha-service"]')!;
    expect(sec().querySelector('[data-devset-verdict]')!.getAttribute('data-devset-verdict')).toBe(
      'fits-with-tuning',
    );
    box
      .querySelector<HTMLElement>('[data-ah-action="devset:main:alpha-service|main:gamma-app"]')!
      .click();
    const both = reduceEvent(args.state, {
      type: 'action',
      name: 'devset:main:alpha-service|main:gamma-app',
    })!;
    expect(box.innerHTML).toBe(normalise(renderWeb(both)));
    // beta-lib and gamma-app share a 1.46 GiB rust: counted once, and the set no longer fits.
    expect(sec().querySelector('[data-devset-verdict]')!.getAttribute('data-devset-verdict')).toBe(
      'does-not-fit',
    );
    expect(
      sec()
        .querySelector('[data-sibling="main:gamma-app"] [role="checkbox"]')!
        .getAttribute('aria-checked'),
    ).toBe('true');
  });

  it.each(tuis)('TUI band %s: the terminal receives renderTui(state, box)', async (_key, story) => {
    const { args, container } = mountStory(tuiStories.default, story);
    await waitFor(() => expect(written).toHaveLength(1), { timeout: 20_000 });
    const frame = renderTui(args.state, { cols: args.cols, rows: args.rows });
    expect(frame.length).toBeGreaterThan(0);
    expect(written[0]).toBe(frameData(frame));
    expect(container.querySelector('[data-testid="tui-band"]')!.getAttribute('data-cols')).toBe(
      String(args.cols),
    );
  });

  it.each(inboxes)('inbox %s: the cards carry the plugin items in urgency order', (_key, story) => {
    const { args, container } = mountStory(inboxStories.default, story);
    const items = inboxItems(args.state);
    expect(items.length).toBeGreaterThan(0);
    const rank: Record<string, number> = { critical: 3, high: 2, normal: 1, low: 0 };
    const hostOrder = items
      .map((item, i) => ({ item, i }))
      .sort((a, b) => rank[b.item.urgency]! - rank[a.item.urgency]! || a.i - b.i)
      .map(({ item }) => item.title);
    const titles = [...container.querySelectorAll('[data-testid="plugin-inbox-title"]')].map(
      el => el.textContent,
    );
    expect(titles).toEqual(hostOrder);
  });
});
