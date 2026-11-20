/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * "span row panel spans the grid row" (PMON-M2,
 * milestones/2026-11-04-Promotion-Monitor.milestones.org; PF-AREQ1 in
 * specs/Plugin-Framework.md).
 *
 * The REAL `LivePluginPanels` is mounted with an `EventSource` stub, and web
 * frames are delivered to it as the server's SSE relay sends them (the
 * `plugin.panel.web.frame` event, its JSON payload in `data`). The client
 * runtime puts each frame's box in the `PluginPanelGrid`; a frame with
 * `span: "row"` stretches its box over the grid row (`grid-column: 1 / -1`), a
 * frame without `span` or with a value this minor does not understand leaves its
 * box in one cell, and the latest frame decides, so a later frame without `span`
 * returns a spanned box to one cell. jsdom does no layout, so the test reads the
 * box's declared `grid-column`, which is what the browser lays the grid out from.
 *
 * Each test writes its observations to its own log file under the system temp
 * directory and prints the path only when it fails.
 */

import { appendFileSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { cleanup, render } from '@solidjs/testing-library';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import LivePluginPanels from '../LivePluginPanels';

// ---- per-test log file ------------------------------------------------------

let logPath = '';
let failed = false;

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

// ---- an EventSource stub the test can push SSE events through ----------------

type Listener = (ev: MessageEvent) => void;

/** The stream the component opened; jsdom provides no `EventSource`. */
let stream: FakeEventSource | undefined;

function opened(source: FakeEventSource): void {
  stream = source;
}

class FakeEventSource {
  private readonly listeners = new Map<string, Listener[]>();
  constructor(readonly url: string) {
    opened(this);
  }
  addEventListener(name: string, listener: Listener): void {
    this.listeners.set(name, [...(this.listeners.get(name) ?? []), listener]);
  }
  close(): void {}
  /** Deliver one SSE event, as the browser does for `event: <name>`. */
  emit(name: string, data: unknown): void {
    const text = JSON.stringify(data);
    log(`sse ${name}: ${text}`);
    for (const l of this.listeners.get(name) ?? []) l(new MessageEvent(name, { data: text }));
  }
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-webui-panel-span-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
  );
  appendFileSync(logPath, '');
  failed = false;
  context.onTestFailed(() => {
    failed = true;
  });
  stream = undefined;
  (globalThis as unknown as { EventSource: unknown }).EventSource =
    FakeEventSource as unknown as typeof EventSource;
});

afterEach(() => {
  cleanup();
  if (failed) console.error(`test log: ${logPath} (${statSync(logPath).size} bytes)`);
});

/** The SSE event name of plugin web frames (`ah_plugin_protocol::relay::WEB_FRAME_EVENT`). */
const WEB_FRAME_EVENT = 'plugin.panel.web.frame';

/** Mount the panel container and return its grid and a frame sender. */
function mountPanels(): {
  grid: HTMLElement;
  send: (contributionId: string, extra?: Record<string, unknown>) => void;
  box: (contributionId: string) => HTMLElement;
} {
  const { container } = render(() => (
    <LivePluginPanels
      framesUrl="/api/v1/plugin/frames"
      eventsUrl="/api/v1/plugin/events"
      scopes={[{ tier: 'global', label: 'Global' }]}
    />
  ));
  const grid = container.querySelector<HTMLElement>('[data-testid="plugin-panel-container"]');
  expect(grid, 'the plugin-panel grid').not.toBeNull();
  expect(stream, 'LivePluginPanels opened its frame stream').toBeDefined();
  let n = 0;
  return {
    grid: grid!,
    send: (contributionId, extra = {}) => {
      n += 1;
      stream!.emit(WEB_FRAME_EVENT, {
        contributionId,
        html: `<div class="frame">frame ${n}</div>`,
        morph: 'outer',
        ...extra,
      });
    },
    box: contributionId => {
      const box = grid!.querySelector<HTMLElement>(
        `:scope > .ah-plugin-box[data-ah-contribution="${contributionId}"]`,
      );
      expect(box, `the box of ${contributionId}, a grid item`).not.toBeNull();
      log(`${contributionId}: style="${box!.getAttribute('style') ?? ''}"`);
      return box!;
    },
  };
}

describe('span row panel spans the grid row', () => {
  it('a frame with span "row" spans its box over the row; one without span stays in one cell', () => {
    const { send, box } = mountPanels();
    send('promotion-monitor:promotions', { span: 'row' });
    send('hello-panel:hello');

    expect(box('promotion-monitor:promotions').style.gridColumn).toBe('1 / -1');
    expect(box('promotion-monitor:promotions').textContent).toBe('frame 1');
    expect(box('hello-panel:hello').style.gridColumn).toBe('');
    expect(box('hello-panel:hello').textContent).toBe('frame 2');
  });

  it('a span this minor does not understand leaves the box in one cell', () => {
    const { send, box } = mountPanels();
    send('p:column', { span: 'column' });
    send('p:number', { span: 2 });
    send('p:null', { span: null });

    for (const cid of ['p:column', 'p:number', 'p:null']) {
      expect(box(cid).style.gridColumn, cid).toBe('');
      // The frame itself is applied, not dropped with its unknown field.
      expect(box(cid).querySelector('.frame'), cid).not.toBeNull();
    }
  });

  it('the latest frame decides: a later frame without span returns the box to one cell', () => {
    const { send, box } = mountPanels();
    send('promotion-monitor:promotions', { span: 'row' });
    expect(box('promotion-monitor:promotions').style.gridColumn).toBe('1 / -1');

    send('promotion-monitor:promotions');
    expect(box('promotion-monitor:promotions').style.gridColumn).toBe('');
    expect(box('promotion-monitor:promotions').textContent).toBe('frame 2');

    send('promotion-monitor:promotions', { span: 'row' });
    expect(box('promotion-monitor:promotions').style.gridColumn).toBe('1 / -1');
    send('promotion-monitor:promotions', { span: 'column' });
    expect(box('promotion-monitor:promotions').style.gridColumn).toBe('');
  });
});
