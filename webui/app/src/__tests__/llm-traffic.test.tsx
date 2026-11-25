/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The LLM view (`specs/LLM-Traffic-Visualizer.md` § "WebUI redesign: the
 * LLM view", LTV-AREQ1..8): its view model over services that answer
 * from the wire model, and its rendering, keyboard included.
 *
 * The fixture is the wire model the server serves (the shape of the Rust
 * `ah-llm-traffic` crate's `TrafficList` / `ExchangeDetail`) for a mock-LLM
 * session: a main thread, a sub-agent it launched through `Task` (whose call
 * was overloaded), and a telemetry post. No network: the services answer from
 * the fixture.
 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type {
  LlmTrafficExchangeDetail,
  LlmTrafficExchangeSummary,
  LlmTrafficList,
} from '@agent-harbor/rest-client';
import type {
  LlmTrafficServices,
  LlmTrafficStreamHandlers,
} from '~/components/llm-traffic/llm-traffic-services';
import { LlmTrafficPanel } from '~/components/llm-traffic/LlmTrafficPanel';
import { curlOf } from '~/components/llm-traffic/traffic-copy';
import {
  createLlmTrafficPageVM,
  createMemoryTrafficStateStore,
  DetailCache,
  type LlmTrafficPageVM,
} from '~/viewmodel/llm-traffic-page-vm';
import {
  exchangeChanged,
  laneCells,
  readUrlState,
  upsertExchange,
  writeUrlState,
} from '~/viewmodel/llm-traffic-vm';

const T0 = 1_762_246_800_000;

function summary(
  id: string,
  seq: number,
  start: number,
  threadId: string,
  extra: { [K in keyof LlmTrafficExchangeSummary]?: LlmTrafficExchangeSummary[K] | undefined } = {},
): LlmTrafficExchangeSummary {
  return {
    id,
    seq,
    eventCursor: seq,
    startedAtMs: T0 + start,
    respondedAtMs: T0 + start + 80,
    endedAtMs: T0 + start + 300,
    durationMs: 300,
    timingPrecision: 'ms',
    transport: 'http',
    method: 'POST',
    host: 'api.anthropic.com',
    path: '/v1/messages',
    status: 200,
    state: 'complete',
    inference: true,
    api: 'anthropic-messages',
    model: 'claude-sonnet-4-5',
    stream: true,
    usage: { inputTokens: 12, cacheReadTokens: 900, outputTokens: 4 },
    route: 'api.anthropic.com/v1/messages',
    threadId,
    messageCount: 1,
    toolResults: 0,
    preview: `preview ${id}`,
    requestBytes: 10,
    responseBytes: 10,
    redactions: 0,
    bodies: 'captured',
    costUsd: 0.004,
    ...extra,
  } as LlmTrafficExchangeSummary;
}

function fixture(): LlmTrafficList {
  return {
    sessionId: 'sess',
    captured: true,
    exchanges: [
      summary('x-m2', 4, 900, 't-main', {
        preview: 'Parser fixed.',
        messageCount: 3,
        toolResults: 1,
        promptDelta: { previousId: 'x-m1', addedFromMessage: 2, changedPrefix: false },
      }),
      summary('x-m1', 2, 0, 't-main', { toolCalls: [{ id: 'toolu_1', name: 'Task' }] }),
      summary('x-s1', 3, 400, 't-sub', {
        model: 'claude-haiku-4-5',
        state: 'error',
        status: 529,
        preview: 'overloaded_error',
      }),
      summary('x-tel', 1, 50, 'other', { inference: false, model: undefined, api: 'other' }),
    ],
    threads: [
      {
        id: 't-main',
        label: 'main',
        kind: 'main',
        lane: 0,
        firstSeq: 2,
        lastSeq: 4,
        exchangeCount: 2,
        forkExact: false,
      },
      {
        id: 't-sub',
        label: 'sub-agent 1',
        kind: 'subagent',
        lane: 1,
        firstSeq: 3,
        lastSeq: 3,
        exchangeCount: 1,
        forkFrom: 'x-m1',
        joinAt: 'x-m2',
        forkExact: true,
      },
      {
        id: 'other',
        label: 'other',
        kind: 'other',
        lane: 2,
        firstSeq: 1,
        lastSeq: 1,
        exchangeCount: 1,
        forkExact: false,
      },
    ],
    links: {},
  };
}

const SSE = [
  'event: message_start\ndata: {"type":"message_start"}',
  'event: ping\ndata: {"type":"ping"}',
  'event: content_block_delta\ndata: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Parser "}}',
  'event: content_block_delta\ndata: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"fixed."}}',
  '',
].join('\n\n');

function detailOf(id: string): LlmTrafficExchangeDetail {
  const list = fixture();
  return {
    summary: list.exchanges.find(e => e.id === id) ?? summary(id, 9, 2000, 't-main'),
    request: {
      headers: [
        ['content-type', 'application/json'],
        ['authorization', '[REDACTED:credential-header]'],
      ],
      body: '{"model":"claude-sonnet-4-5","max_tokens":64,"messages":[{"role":"user","content":"Fix the parser"}]}',
    },
    response: { headers: [['content-type', 'text/event-stream']], body: SSE },
    conversation: {
      system: [{ kind: 'text', text: 'You are the main agent.' }],
      tools: [{ name: 'Task', description: 'launch a sub-agent\nmore' }],
      messages: [
        { role: 'user', blocks: [{ kind: 'text', text: 'Fix the parser' }] },
        {
          role: 'assistant',
          blocks: [
            { kind: 'tool_use', toolId: 'toolu_1', toolName: 'Task', input: '{"prompt":"search"}' },
          ],
        },
        {
          role: 'user',
          blocks: [{ kind: 'tool_result', toolId: 'toolu_1', text: 'found it in parser.rs' }],
        },
      ],
      params: { max_tokens: 64 },
    },
    responseContent: {
      blocks: [{ kind: 'text', text: 'Parser fixed.' }],
      stopReason: 'end_turn',
      eventCount: 4,
    },
  };
}

interface Harness {
  services: LlmTrafficServices;
  reads: string[];
  stream?: LlmTrafficStreamHandlers;
}

function services(
  list = fixture(),
  options: { listFails?: boolean; detailFails?: boolean } = {},
): Harness {
  const harness: Harness = {
    reads: [],
    services: {
      getLlmTrafficAvailability: async () => ({
        state: 'bodies',
        reason: 'read',
        detail: '',
        sources: [],
      }),
      getLlmTraffic: async (_session, filter) => {
        if (options.listFails) throw new Error('the server answered 503');
        if (!filter?.q) return list;
        return { ...list, exchanges: list.exchanges.filter(e => e.id === 'x-m1') };
      },
      getLlmTrafficExchange: async (_session, id) => {
        harness.reads.push(id);
        if (options.detailFails) throw new Error('the server answered 500');
        return detailOf(id);
      },
      exportUrl: (_session, format) => `/export.${format}`,
      openStream: (_session, handlers) => {
        harness.stream = handlers;
        return () => undefined;
      },
    },
  };
  return harness;
}

function mount(harness: Harness, initial: { query?: string; selected?: string } = {}) {
  let vm!: LlmTrafficPageVM;
  const onGui = vi.fn();
  const onTui = vi.fn();
  render(() => {
    const store = createMemoryTrafficStateStore();
    store.write({ query: initial.query ?? '', selected: initial.selected });
    vm = createLlmTrafficPageVM(harness.services, () => 'sess', store);
    return <LlmTrafficPanel vm={vm} onGui={onGui} onTui={onTui} utc />;
  });
  return { vm: () => vm, onGui, onTui };
}

const rowIds = () =>
  screen.queryAllByTestId('llm-traffic-row').map(row => row.getAttribute('data-exchange-id'));
const selectedRow = () =>
  screen
    .getAllByTestId('llm-traffic-row')
    .find(row => row.getAttribute('aria-selected') === 'true');
const press = (key: string, target: Element = screen.getByTestId('llm-traffic-view')) =>
  fireEvent.keyDown(target, { key });

afterEach(() => cleanup());

describe('llm traffic wire functions', () => {
  it('refetches a detail only when the exchange gained content or changed state', () => {
    const before = fixture().exchanges[0]!;
    expect(exchangeChanged(undefined, before)).toBe(true);
    expect(exchangeChanged(before, { ...before })).toBe(false);
    expect(exchangeChanged(before, { ...before, responseBytes: before.responseBytes + 1 })).toBe(
      true,
    );
    expect(exchangeChanged(before, { ...before, state: 'incomplete' })).toBe(true);
  });

  it('draws the fork, the sub-agent rail and the join', () => {
    const list = fixture();
    const visible = list.exchanges
      .filter(e => e.inference)
      .sort((a, b) => a.startedAtMs! - b.startedAtMs!);
    expect(laneCells(visible, list.threads).map(row => row.map(cell => cell.glyph))).toEqual([
      ['dot', 'fork'],
      ['rail', 'dot'],
      ['dot', 'join'],
    ]);
  });

  it('upserts live exchanges in time order', () => {
    let list = fixture();
    list = upsertExchange(list, summary('x-new', 5, 1200, 't-main'));
    expect(list.exchanges.map(e => e.id)).toEqual(['x-m1', 'x-tel', 'x-s1', 'x-m2', 'x-new']);
  });

  it('keeps the query and the exchange in the URL, reading the old filter links', () => {
    const state = { query: '#main !error prompt:>50k', selected: 'x-m1' };
    expect(readUrlState(writeUrlState(state))).toEqual(state);
    expect(readUrlState({ errors: '1', all: '1', model: 'claude-x' })).toEqual({
      query: 'model:claude-x state:error,incomplete kind:inference,other',
      selected: undefined,
    });
  });

  it('copies a call as cURL with its credential headers as placeholders', () => {
    const curl = curlOf(detailOf('x-m1'));
    expect(curl).toContain("curl -X POST 'https://api.anthropic.com/v1/messages'");
    expect(curl).toContain("-H 'authorization: <authorization>'");
    expect(curl).not.toContain('REDACTED');
  });

  it('keeps the most recently used details', async () => {
    const cache = new DetailCache(2);
    const load = (id: string) => () => Promise.resolve(detailOf(id));
    await cache.get('x-m1', load('x-m1'));
    await cache.get('x-m2', load('x-m2'));
    await cache.get('x-m1', load('x-m1'));
    await cache.get('x-s1', load('x-s1'));
    expect(cache.keys()).toEqual(['x-m1', 'x-s1']);
  });
});

describe('the LLM view', () => {
  it('lists the inference exchanges with lanes, columns and the totals footer', async () => {
    mount(services());
    await waitFor(() => expect(rowIds()).toEqual(['x-m1', 'x-s1', 'x-m2']));
    const gutters = screen
      .getAllByTestId('llm-traffic-row')
      .map(row => row.querySelector('svg')!.getAttribute('data-lanes'));
    expect(gutters).toEqual(['dot,fork', 'rail,dot', 'dot,join']);
    // The thread shows when it changes or is not main: no "main main main".
    const rows = screen.getAllByTestId('llm-traffic-row');
    expect(rows[0]!.textContent).toContain('main');
    expect(rows[1]!.textContent).toContain('sub 1');
    // The thread shows again where it changes back to main.
    expect(rows[2]!.textContent).toContain('main');
    expect(rows[1]!.getAttribute('data-state')).toBe('error');
    expect(rows[1]!.className).toContain('bg-status-error/10');
    expect(screen.getByTestId('llm-traffic-footer').textContent).toBe(
      '3 of 3 · 2.7k prompt (99% cached) · 12 out · $0.012 · 0.9s in calls',
    );
    // The newest is selected; the detail opens on its Turn tab.
    expect(selectedRow()!.getAttribute('data-exchange-id')).toBe('x-m2');
    await waitFor(() => expect(screen.getByTestId('turn-tab')).toBeTruthy());
  });

  it('shows what the turn added, the response, and the tool links', async () => {
    mount(services(), { selected: 'x-m2' });
    const turn = await screen.findByTestId('turn-tab');
    expect(turn.textContent).toContain('Added since');
    expect(turn.textContent).toContain('found it in parser.rs');
    expect(turn.textContent).not.toContain('Fix the parser');
    expect(turn.textContent).toContain('Parser fixed.');
    expect(within(turn).getByTestId('tool-link').textContent).toBe('↖ call in #2');
    expect(turn.textContent).toContain('Added since #2');
  });

  it('collapses the system prompt and tools in Conversation, and pairs a call with its result', async () => {
    mount(services(), { selected: 'x-m2' });
    await screen.findByTestId('turn-tab');
    fireEvent.click(screen.getByRole('tab', { name: 'Conversation' }));
    const tab = screen.getByTestId('conversation-tab');
    const system = within(tab).getByTestId('conversation-system');
    expect(system.textContent).toContain('System prompt · 23 chars');
    expect(system.textContent).not.toContain('You are the main agent.');
    fireEvent.click(within(system).getByRole('button'));
    expect(system.textContent).toContain('You are the main agent.');
    const call = tab.querySelector('[data-kind="tool_use"]')!;
    expect(call.textContent).toContain('found it in parser.rs');
  });

  it('shows the body as a tree, the redacted headers, and the stream as events', async () => {
    mount(services(), { selected: 'x-m2' });
    await screen.findByTestId('turn-tab');
    fireEvent.click(screen.getByRole('tab', { name: 'Request' }));
    const request = screen.getByTestId('request-viewer');
    expect(within(request).getByTestId('json-tree').textContent).toContain('max_tokens');
    fireEvent.click(within(request).getByRole('button', { name: /Headers \(2\)/ }));
    expect(request.textContent).toContain('[REDACTED:credential-header]');
    fireEvent.input(within(request).getByTestId('request-find'), { target: { value: 'parser' } });
    expect(within(request).getByTestId('request-find-count').textContent).toBe('1 match');
    fireEvent.click(screen.getByRole('tab', { name: 'Response' }));
    const response = screen.getByTestId('response-viewer');
    fireEvent.click(within(response).getByRole('radio', { name: 'Events' }));
    const events = within(response).getByTestId('sse-events');
    expect(events.textContent).toContain('content_block_delta ×2');
    expect(events.textContent).toContain('Parser fixed.');
    const rows = [...events.querySelectorAll('[role="row"]')].map(row => row.textContent);
    expect(rows.some(text => text?.includes('ping'))).toBe(false);
  });

  it('filters with the language, the chips and Clear filter', async () => {
    const { vm } = mount(services());
    await waitFor(() => expect(rowIds()).toHaveLength(3));
    fireEvent.click(screen.getByTestId('llm-traffic-chip-error'));
    expect(vm().query()).toBe('!error');
    await waitFor(() => expect(rowIds()).toEqual(['x-s1']));
    expect(screen.getByTestId('llm-traffic-footer').textContent).toMatch(/^1 of 3/);
    vm().setQuery('@haiku -!error');
    await waitFor(() =>
      expect(screen.getByTestId('llm-traffic-empty').textContent).toContain('No exchange matches'),
    );
    fireEvent.click(screen.getByTestId('llm-traffic-clear-filter'));
    await waitFor(() => expect(rowIds()).toHaveLength(3));
    fireEvent.click(screen.getByTestId('llm-traffic-chip-kindother'));
    await waitFor(() => expect(rowIds()).toEqual(['x-tel']));
  });

  it('selects a row from a click on any of its cells, the lane gutter included', async () => {
    mount(services());
    await waitFor(() => expect(rowIds()).toHaveLength(3));
    const row = () =>
      screen.getAllByTestId('llm-traffic-row').find(r => r.dataset['exchangeId'] === 'x-m1')!;
    expect(row().className).toContain('cursor-pointer');
    expect(row().className).toContain('hover:bg-surface-hover');
    // Every element of the row, re-read each time (a re-render replaces some).
    const parts = () => [
      row().querySelector('svg')!,
      ...row().querySelectorAll('[role="cell"] *, [role="cell"]'),
    ];
    const count = parts().length;
    expect(count).toBeGreaterThan(8);
    for (let i = 0; i < count; i++) {
      // Away from x-m1, then a click on this part of it.
      fireEvent.click(
        screen.getAllByTestId('llm-traffic-row').find(r => r.dataset['exchangeId'] === 'x-m2')!,
      );
      expect(selectedRow()!.getAttribute('data-exchange-id')).toBe('x-m2');
      const part = parts()[i];
      if (!part) continue;
      fireEvent.click(part);
      expect(selectedRow()!.getAttribute('data-exchange-id')).toBe('x-m1');
    }
    await waitFor(() => expect(screen.getByTestId('detail-header').textContent).toContain('#2'));
  });

  it('has no GUI or TUI buttons in the detail header; the row menu and g / T reach those moments', async () => {
    const { onGui, onTui } = mount(services(), { selected: 'x-s1' });
    const header = await screen.findByTestId('detail-header');
    expect(within(header).queryByText('GUI')).toBeNull();
    expect(within(header).queryByText('TUI')).toBeNull();
    expect(screen.queryByTestId('detail-gui')).toBeNull();
    const row = screen
      .getAllByTestId('llm-traffic-row')
      .find(r => r.dataset['exchangeId'] === 'x-m1')!;
    fireEvent.contextMenu(row, { clientX: 40, clientY: 50 });
    // The right click selects the row and opens its menu.
    expect(selectedRow()!.getAttribute('data-exchange-id')).toBe('x-m1');
    const menu = screen.getByTestId('llm-traffic-row-menu');
    expect(within(menu).getByTestId('llm-traffic-row-menu-gui').textContent).toContain(
      'Show in GUI feed',
    );
    fireEvent.click(within(menu).getByTestId('llm-traffic-row-menu-gui'));
    expect(onGui).toHaveBeenCalledWith(T0);
    expect(screen.queryByTestId('llm-traffic-row-menu')).toBeNull();
    // The menu key opens the selected row's menu.
    press('ContextMenu');
    fireEvent.click(screen.getByTestId('llm-traffic-row-menu-tui'));
    expect(onTui).toHaveBeenCalledWith(T0);
  });

  it("steps through the thread with the header's arrows, a disabled one looking disabled", async () => {
    mount(services(), { selected: 'x-m1' });
    await screen.findByTestId('turn-tab');
    const previous = screen.getByTestId('detail-previous') as HTMLButtonElement;
    const next = screen.getByTestId('detail-next') as HTMLButtonElement;
    // x-m1 opens the main thread: no previous.
    expect(previous.disabled).toBe(true);
    // The shared button's disabled look (`.btn:disabled`).
    expect(previous.className).toContain('btn');
    expect(previous.title).toBe('The first exchange of the thread');
    expect(next.disabled).toBe(false);
    // ▶ goes to the thread's next exchange (#4), past the sub-agent's #3.
    expect(next.title).toContain('#4');
    fireEvent.click(next);
    expect(selectedRow()!.getAttribute('data-exchange-id')).toBe('x-m2');
    await waitFor(() =>
      expect((screen.getByTestId('detail-next') as HTMLButtonElement).disabled).toBe(true),
    );
    fireEvent.click(screen.getByTestId('detail-previous'));
    expect(selectedRow()!.getAttribute('data-exchange-id')).toBe('x-m1');
  });

  it('draws the prompt cache: stacked bars, the savings, the Cost section, the cached prefix', async () => {
    const list = fixture();
    const priced = list.exchanges.find(e => e.id === 'x-m2')!;
    priced.usage = { inputTokens: 12, cacheReadTokens: 900, cacheWriteTokens: 88, outputTokens: 4 };
    priced.costBreakdown = {
      uncachedInput: { tokens: 12, usdPerMtok: 3, usd: 0.000036 },
      cacheRead: { tokens: 900, usdPerMtok: 0.3, usd: 0.00027 },
      cacheWrite: { tokens: 88, usdPerMtok: 3.75, usd: 0.00033 },
      output: { tokens: 4, usdPerMtok: 15, usd: 0.00006 },
      withoutCacheUsd: 0.003,
    };
    priced.costUsd = 0.000696;
    const harness = services(list);
    harness.services.getLlmTrafficExchange = async (_session, id) => ({
      ...detailOf(id),
      summary: list.exchanges.find(e => e.id === id)!,
    });
    mount(harness, { selected: 'x-m2' });
    await screen.findByTestId('turn-tab');
    const row = screen
      .getAllByTestId('llm-traffic-row')
      .find(r => r.dataset['exchangeId'] === 'x-m2')!;
    const bar = within(row).getByTestId('cache-bar');
    expect(
      [...bar.querySelectorAll('[data-cache]')].map(p => p.getAttribute('data-cache')),
    ).toEqual(['read', 'write', 'uncached']);
    expect(bar.getAttribute('title')).toContain('Cache read 900 (90%) · <$0.001');
    expect(bar.getAttribute('title')).toContain('Cache write 88 (9%)');
    expect(screen.getByTestId('llm-traffic-footer').textContent).toContain('saved $0.002');
    fireEvent.click(screen.getByRole('tab', { name: 'Timing' }));
    const cost = screen.getByTestId('cost-table');
    const read = cost.querySelector('[data-cost="cacheRead"]')!;
    expect(read.textContent).toContain('900');
    expect(read.textContent).toContain('$0.30/M');
    expect(cost.querySelector('[data-cost="cacheWrite"]')!.textContent).toContain('$3.75/M');
    expect(screen.getByTestId('cost-saved').textContent).toContain('The cache saved $0.002');
    fireEvent.click(screen.getByRole('tab', { name: 'Conversation' }));
    const divider = screen.getByTestId('conversation-cached-divider');
    expect(divider.textContent).toContain('cached above (≈ 900 tokens)');
  });

  it('sorts by a column header', async () => {
    mount(services());
    await waitFor(() => expect(rowIds()).toHaveLength(3));
    const header = document.querySelector('[data-column="seq"]') as HTMLElement;
    fireEvent.click(header);
    fireEvent.click(header);
    expect(rowIds()).toEqual(['x-m2', 'x-s1', 'x-m1']);
  });

  it('is driven from the keyboard', async () => {
    const { onGui, onTui } = mount(services());
    await waitFor(() => expect(selectedRow()?.getAttribute('data-exchange-id')).toBe('x-m2'));
    press('k');
    expect(selectedRow()!.getAttribute('data-exchange-id')).toBe('x-s1');
    press('ArrowUp');
    expect(selectedRow()!.getAttribute('data-exchange-id')).toBe('x-m1');
    press('J');
    expect(selectedRow()!.getAttribute('data-exchange-id')).toBe('x-m2');
    press('K');
    expect(selectedRow()!.getAttribute('data-exchange-id')).toBe('x-m1');
    press('n');
    expect(selectedRow()!.getAttribute('data-exchange-id')).toBe('x-s1');
    press('j');
    press('N');
    expect(selectedRow()!.getAttribute('data-exchange-id')).toBe('x-s1');
    await screen.findByTestId('turn-tab');
    press('5');
    expect(screen.getByRole('tab', { name: 'Timing' }).getAttribute('aria-selected')).toBe('true');
    press('1');
    expect(screen.getByRole('tab', { name: 'Turn' }).getAttribute('aria-selected')).toBe('true');
    press('g');
    expect(onGui).toHaveBeenCalledWith(T0 + 400);
    press('T');
    expect(onTui).toHaveBeenCalledWith(T0 + 400);
    press('e');
    await waitFor(() => expect(rowIds()).toEqual(['x-s1']));
    press('e');
    await waitFor(() => expect(rowIds()).toHaveLength(3));
    press('t');
    await waitFor(() => expect(rowIds()).toEqual(['x-m1', 'x-m2']));
    press('t');
    press('t');
    await waitFor(() => expect(rowIds()).toHaveLength(3));
    press('/');
    expect(document.activeElement).toBe(screen.getByTestId('llm-traffic-filter-input'));
    // Keys typed in the filter are text, not commands.
    press('j', document.activeElement!);
    press('Escape', document.activeElement!);
    expect(document.activeElement).not.toBe(screen.getByTestId('llm-traffic-filter-input'));
    press('c');
    expect(screen.getByTestId('detail-copy-menu')).toBeTruthy();
    press('Escape', screen.getByTestId('detail-copy-menu'));
    press('z');
    expect(screen.getByTestId('detail-strip').textContent).toContain('of 3');
    expect(screen.queryByTestId('llm-traffic-list')).toBeNull();
    press('j');
    await waitFor(() => expect(screen.getByTestId('detail-strip').textContent).toContain('#4'));
    press('z');
    expect(screen.getByTestId('llm-traffic-list')).toBeTruthy();
  });

  it('prefetches the neighbours and reads a cached detail once', async () => {
    const harness = services();
    mount(harness, { selected: 'x-s1' });
    await screen.findByTestId('turn-tab');
    await waitFor(() => expect(new Set(harness.reads)).toEqual(new Set(['x-s1', 'x-m1', 'x-m2'])));
    press('j');
    press('k');
    await screen.findByTestId('turn-tab');
    expect(harness.reads.filter(id => id === 'x-s1')).toHaveLength(1);
  });

  it('shows skeleton rows, then a load error with Retry', async () => {
    const harness = services(fixture(), { listFails: true });
    mount(harness);
    expect(screen.getByTestId('llm-traffic-skeleton')).toBeTruthy();
    const error = await screen.findByTestId('llm-traffic-load-error');
    expect(error.textContent).toContain('the server answered 503');
    expect(within(error).getByRole('button', { name: 'Retry' })).toBeTruthy();
  });

  it('shows a detail error with the exchange and Retry, never a raw object', async () => {
    const harness = services(fixture(), { detailFails: true });
    mount(harness, { selected: 'x-m1' });
    const error = await screen.findByTestId('detail-error');
    expect(error.textContent).toContain('the server answered 500');
    expect(error.textContent).not.toContain('[object');
    fireEvent.click(within(error).getByRole('button', { name: 'Retry' }));
    await waitFor(() =>
      expect(harness.reads.filter(id => id === 'x-m1').length).toBeGreaterThan(1),
    );
  });

  it('follows a live session, and counts the new exchanges when not following', async () => {
    const harness = services();
    const { vm } = mount(harness);
    await waitFor(() => expect(rowIds()).toHaveLength(3));
    harness.stream!.onLive(true);
    harness.stream!.onExchange(summary('x-m3', 5, 1500, 't-main'));
    await waitFor(() => expect(selectedRow()!.getAttribute('data-exchange-id')).toBe('x-m3'));
    expect(screen.getByTestId('llm-traffic-follow').textContent).toContain('following');
    press('k');
    expect(vm().follow()).toBe(false);
    harness.stream!.onExchange(summary('x-m4', 6, 1800, 't-main'));
    const pill = await screen.findByTestId('llm-traffic-new-pill');
    expect(pill.textContent).toBe('1 new ↓');
    fireEvent.click(pill);
    await waitFor(() => expect(selectedRow()!.getAttribute('data-exchange-id')).toBe('x-m4'));
  });
});
