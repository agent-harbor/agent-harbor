/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The LLM traffic page (`specs/LLM-Traffic-Visualizer.md` § "WebUI page"):
 * its view model and its rendering.
 *
 * The fixture is the wire model the server serves (the shape of the Rust
 * `ah-llm-traffic` crate's `TrafficList` / `ExchangeDetail`) for a mock-LLM
 * session: a main thread, a sub-agent it launched through `Task`, and a
 * telemetry post. No network and no mocks: the component renders from props.
 */

import { cleanup, fireEvent, render, screen, within } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type {
  LlmTrafficExchangeDetail,
  LlmTrafficExchangeSummary,
  LlmTrafficList,
} from '@agent-harbor/rest-client';
import { LlmTrafficView } from '~/components/llm-traffic/LlmTrafficView';
import {
  EMPTY_FILTER,
  exchangeChanged,
  conversationSections,
  formatClock,
  laneCells,
  readUrlState,
  timelineHref,
  upsertExchange,
  visibleExchanges,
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
    model: 'claude-sonnet-x',
    stream: true,
    usage: { inputTokens: 12, outputTokens: 4 },
    route: 'api.anthropic.com/v1/messages',
    threadId,
    messageCount: 1,
    toolResults: 0,
    preview: `preview ${id}`,
    requestBytes: 10,
    responseBytes: 10,
    redactions: 0,
    bodies: 'captured',
    ...extra,
  } as LlmTrafficExchangeSummary;
}

function fixture(): LlmTrafficList {
  return {
    sessionId: 'sess',
    captured: true,
    exchanges: [
      summary('x-m2', 4, 900, 't-main', { preview: 'Parser fixed.' }),
      summary('x-m1', 2, 0, 't-main', { toolCalls: [{ id: 'toolu_1', name: 'Task' }] }),
      summary('x-s1', 3, 400, 't-sub', { model: 'claude-haiku-x', state: 'error', status: 529 }),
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

function detailOf(id: string): LlmTrafficExchangeDetail {
  const list = fixture();
  return {
    summary: list.exchanges.find(e => e.id === id)!,
    request: {
      headers: [
        ['content-type', 'application/json'],
        ['authorization', '[REDACTED:credential-header]'],
      ],
      body: '{"model":"claude-sonnet-x","max_tokens":64}',
    },
    response: { headers: [['content-type', 'text/event-stream']], body: 'data: {}\n\n' },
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
        { role: 'user', blocks: [{ kind: 'tool_result', toolId: 'toolu_1', text: 'found it' }] },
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

describe('llm traffic view model', () => {
  it('orders by start time and hides non-inference traffic by default', () => {
    const data = { list: fixture(), qMatches: null };
    expect(visibleExchanges(data, EMPTY_FILTER).map(e => e.id)).toEqual(['x-m1', 'x-s1', 'x-m2']);
    expect(visibleExchanges(data, { ...EMPTY_FILTER, all: true }).map(e => e.id)).toEqual([
      'x-m1',
      'x-tel',
      'x-s1',
      'x-m2',
    ]);
    expect(visibleExchanges(data, { ...EMPTY_FILTER, errors: true }).map(e => e.id)).toEqual([
      'x-s1',
    ]);
    expect(
      visibleExchanges(data, { ...EMPTY_FILTER, model: 'claude-haiku-x' }).map(e => e.id),
    ).toEqual(['x-s1']);
    expect(visibleExchanges(data, { ...EMPTY_FILTER, thread: 't-main' }).map(e => e.id)).toEqual([
      'x-m1',
      'x-m2',
    ]);
    // The server's body search wins over the local summary match.
    const known = new Set(['x-m1', 'x-s1', 'x-m2', 'x-tel']);
    const searched = { list: fixture(), qMatches: { matched: new Set(['x-m2']), searched: known } };
    expect(visibleExchanges(searched, { ...EMPTY_FILTER, q: 'anything' }).map(e => e.id)).toEqual([
      'x-m2',
    ]);
    // Before the server answers, the summary is searched.
    expect(visibleExchanges(data, { ...EMPTY_FILTER, q: 'PARSER' }).map(e => e.id)).toEqual([
      'x-m2',
    ]);
    // A live exchange that arrived after the search is matched on its summary.
    const later = upsertExchange(
      fixture(),
      summary('x-late', 9, 2000, 't-main', { preview: 'anything new' }),
    );
    const afterSearch = { list: later, qMatches: { matched: new Set(['x-m2']), searched: known } };
    expect(
      visibleExchanges(afterSearch, { ...EMPTY_FILTER, q: 'anything' }).map(e => e.id),
    ).toEqual(['x-m2', 'x-late']);
  });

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
    const visible = visibleExchanges({ list, qMatches: null }, EMPTY_FILTER);
    const glyphs = laneCells(visible, list.threads).map(row => row.map(cell => cell.glyph));
    expect(glyphs).toEqual([
      ['dot', 'fork'],
      ['rail', 'dot'],
      ['dot', 'join'],
    ]);
  });

  it('upserts live exchanges in time order', () => {
    let list = fixture();
    list = upsertExchange(list, summary('x-new', 5, 1200, 't-main'));
    list = upsertExchange(list, {
      ...list.exchanges.find(e => e.id === 'x-m1')!,
      preview: 'updated',
    });
    expect(list.exchanges.map(e => e.id)).toEqual(['x-m1', 'x-tel', 'x-s1', 'x-m2', 'x-new']);
    expect(list.exchanges[0]!.preview).toBe('updated');
  });

  it('builds collapsible sections and round-trips the URL state', () => {
    const sections = conversationSections(detailOf('x-m2'));
    expect(sections.map(s => [s.key, s.collapsedByDefault])).toEqual([
      ['system', true],
      ['tools', true],
      ['earlier', true],
      ['m1b0', false],
      ['m2b0', false],
      ['r0', false],
    ]);
    expect(sections[1]!.body).toBe('Task — launch a sub-agent');
    expect(sections[3]!.body).toContain('"prompt": "search"');

    const state = {
      filter: { ...EMPTY_FILTER, q: 'grep', errors: true, thread: 't-sub' },
      selected: 'x-s1',
    };
    const query = writeUrlState(state);
    expect(query).toMatchObject({
      q: 'grep',
      errors: '1',
      thread: 't-sub',
      x: 'x-s1',
      all: undefined,
    });
    expect(readUrlState(query)).toEqual(state);
    expect(readUrlState({ state: 'bogus' }).filter.state).toBe('');
    expect(timelineHref('a b', fixture().exchanges[0]!)).toBe(`/tasks/a%20b?at=${T0 + 900}`);
    expect(formatClock(T0 + 900, true)).toBe('09:00:00.900');
  });
});

describe('LlmTrafficView', () => {
  afterEach(() => cleanup());

  function renderView(overrides: Partial<Parameters<typeof LlmTrafficView>[0]> = {}) {
    const onFilter = vi.fn();
    const onSelect = vi.fn();
    render(() => (
      <LlmTrafficView
        sessionId="sess"
        data={{ list: fixture(), qMatches: null }}
        filter={EMPTY_FILTER}
        selectedId="x-m2"
        detail={detailOf('x-m2')}
        live
        utc
        harUrl="/api/v1/sessions/sess/llm-traffic/export?format=har"
        jsonlUrl="/api/v1/sessions/sess/llm-traffic/export?format=jsonl"
        onFilter={onFilter}
        onSelect={onSelect}
        {...overrides}
      />
    ));
    return { onFilter, onSelect };
  }

  it('lists the exchanges with their lanes and threads', () => {
    const { onSelect } = renderView();
    const list = screen.getByRole('list', { name: 'Exchanges' });
    const rows = within(list).getAllByRole('button');
    expect(rows).toHaveLength(3);
    expect(rows[0]).toHaveTextContent('09:00:00.000');
    expect(rows[0]).toHaveTextContent('main');
    expect(rows[0]).toHaveTextContent('Task');
    expect(rows[1]).toHaveTextContent('sub-agent 1');
    expect(rows[1]).toHaveTextContent('529 error');
    expect(rows[2]).toHaveAttribute('aria-current', 'true');
    expect(rows[0]!.querySelector('svg')).toHaveAttribute('data-lanes', 'dot,fork');
    expect(rows[2]!.querySelector('svg')).toHaveAttribute('data-lanes', 'dot,join');
    fireEvent.click(rows[1]!);
    expect(onSelect).toHaveBeenCalledWith('x-s1');
    expect(screen.getByText('3/4 exchanges · 3 threads')).toBeInTheDocument();
    expect(screen.getByText('live')).toBeInTheDocument();
  });

  it('collapses the system prompt and tools, and expands them on click', () => {
    renderView();
    const detail = screen.getByLabelText('Exchange detail');
    expect(within(detail).queryByText('You are the main agent.')).toBeNull();
    const system = within(detail).getByRole('button', { name: /System prompt/ });
    expect(system).toHaveAttribute('aria-expanded', 'false');
    fireEvent.click(system);
    expect(system).toHaveAttribute('aria-expanded', 'true');
    expect(within(detail).getByText('You are the main agent.')).toBeInTheDocument();
    expect(within(detail).getByText('Parser fixed.')).toBeInTheDocument();
    const call = within(detail).getByRole('button', { name: /tool call Task/ });
    expect(call).toHaveAttribute('aria-expanded', 'true');
    expect(within(detail).getByRole('link', { name: 'Show in session timeline' })).toHaveAttribute(
      'href',
      `/tasks/sess?at=${T0 + 900}`,
    );
  });

  it('shows the redacted headers and the raw bodies in their tabs', () => {
    renderView();
    fireEvent.click(screen.getByRole('tab', { name: 'Request' }));
    expect(screen.getByText('[REDACTED:credential-header]')).toBeInTheDocument();
    expect(screen.getByTestId('request-body')).toHaveTextContent('"max_tokens": 64');
    fireEvent.click(screen.getByRole('tab', { name: 'Timing' }));
    const detail = screen.getByLabelText('Exchange detail');
    expect(within(detail).getByText('300 ms')).toBeInTheDocument();
    expect(
      within(detail).getByText('api.anthropic.com/v1/messages', { exact: false }),
    ).toBeInTheDocument();
  });

  it('reports filter changes and notes a session without captured bodies', () => {
    const list = { ...fixture(), captured: false };
    const { onFilter } = renderView({ data: { list, qMatches: null } });
    expect(screen.getByRole('note')).toHaveTextContent('record-llm-traffic-in-ahr');
    fireEvent.click(screen.getByLabelText('Errors only'));
    expect(onFilter).toHaveBeenCalledWith({ ...EMPTY_FILTER, errors: true });
    fireEvent.input(screen.getByLabelText('Search requests and responses'), {
      target: { value: 'grep' },
    });
    expect(onFilter).toHaveBeenLastCalledWith({ ...EMPTY_FILTER, q: 'grep' });
    expect(screen.getByRole('link', { name: 'HAR' })).toHaveAttribute(
      'href',
      '/api/v1/sessions/sess/llm-traffic/export?format=har',
    );
  });
});

describe('the session timeline moment (`/tasks/{id}?at=<ms>`)', () => {
  it('focuses the first card at or after the moment, at second resolution', async () => {
    const { cardIndexAtMoment } = await import(
      '@agent-harbor/webui-shared/components/task-details/ActivityTimeline'
    );
    const cards = [T0 - 2000, T0, T0 + 1000, T0 + 5000].map(ms => ({ timestamp: new Date(ms) }));
    expect(cardIndexAtMoment(cards, T0 + 900)).toBe(1);
    expect(cardIndexAtMoment(cards, T0 + 1000)).toBe(2);
    expect(cardIndexAtMoment(cards, T0 - 10_000)).toBe(0);
    expect(cardIndexAtMoment(cards, T0 + 9000)).toBeUndefined();
    expect(cardIndexAtMoment([], T0)).toBeUndefined();
  });
});

describe('LlmTrafficView terminal tab', () => {
  afterEach(() => cleanup());

  it('shows the terminal as it was when the exchange started', async () => {
    const loadTerminal = vi.fn((atMs: number) =>
      Promise.resolve({ anchorByte: 10, cols: 80, rows: 2, grid: ['$ cargo test', `at ${atMs}`] }),
    );
    render(() => (
      <LlmTrafficView
        sessionId="sess"
        data={{ list: fixture(), qMatches: null }}
        filter={EMPTY_FILTER}
        selectedId="x-m2"
        detail={detailOf('x-m2')}
        live={false}
        utc
        harUrl=""
        jsonlUrl=""
        onFilter={() => {}}
        onSelect={() => {}}
        loadTerminal={loadTerminal}
      />
    ));
    fireEvent.click(screen.getByRole('tab', { name: 'Terminal' }));
    expect(await screen.findByText('$ cargo test', { exact: false })).toBeInTheDocument();
    expect(loadTerminal).toHaveBeenCalledWith(T0 + 900);
    expect(screen.getByTestId('terminal-moment')).toHaveTextContent('Terminal at 09:00:00.900');
    expect(screen.getByTestId('terminal-grid')).toHaveTextContent(`at ${T0 + 900}`);
  });

  it('says why when the recording cannot be read', async () => {
    render(() => (
      <LlmTrafficView
        sessionId="sess"
        data={{ list: fixture(), qMatches: null }}
        filter={EMPTY_FILTER}
        selectedId="x-m2"
        detail={detailOf('x-m2')}
        live={false}
        utc
        harUrl=""
        jsonlUrl=""
        onFilter={() => {}}
        onSelect={() => {}}
        loadTerminal={() => Promise.reject(new Error('the server does not hold this recording'))}
      />
    ));
    fireEvent.click(screen.getByRole('tab', { name: 'Terminal' }));
    expect(await screen.findByText(/does not hold this recording/)).toBeInTheDocument();
  });
});
