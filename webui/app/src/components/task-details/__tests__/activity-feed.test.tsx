/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The GUI feed over the presentation rows (specs/Activity-Feed-Presentation.md)
 * and its virtual list (TDP-AREQ7, TDP-AREQ25): the coalesced group expands in
 * place, a hidden run is reached from the row menu, a clamped output shows all,
 * a 5,000-event session renders a bounded number of rows, and a seek lands on
 * the first row at or after the moment.
 */

import { cleanup, fireEvent, render, waitFor } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest';

import type { Verbosity } from '@agent-harbor/webui-shared/lib/activity-presentation';

import { ActivityTimeline } from '../ActivityTimeline';
import type { SessionEvent } from '~/lib/api';

const START = Date.UTC(2026, 10, 19, 10, 0, 0);

function call(id: string, tool: string, args: Record<string, unknown>, at: number, output = 'ok') {
  return [
    { type: 'tool_use', tool_name: tool, tool_args: args, tool_execution_id: id, timestamp: at },
    {
      type: 'tool_result',
      tool_name: tool,
      tool_output: output,
      tool_execution_id: id,
      status: 'completed',
      timestamp: at + 20,
    },
  ];
}

function session(): SessionEvent[] {
  return [
    { type: 'log', level: 'info', message: 'native session metadata', timestamp: START },
    { type: 'user_input', content: 'Read the project', timestamp: START + 1000 },
    ...call('r1', 'Read', { file_path: '/w/src/a.rs' }, START + 2000),
    ...call('r2', 'Read', { file_path: '/w/src/b.rs' }, START + 3000),
    ...call('r3', 'Read', { file_path: '/w/src/c.rs' }, START + 4000),
    { type: 'llm_usage', model: 'm', timestamp: START + 4500 },
    {
      type: 'thought',
      thought: 'All read.',
      timestamp: START + 5000,
    },
    ...call(
      'b1',
      'Bash',
      { command: 'cargo test' },
      START + 6000,
      Array.from({ length: 30 }, (_, i) => `test ${i} ... ok`).join('\n'),
    ),
  ] as unknown as SessionEvent[];
}

/** `count` tool calls, one second apart, each run broken by a message. */
function longSession(count: number): SessionEvent[] {
  const events: unknown[] = [{ type: 'user_input', content: 'Go', timestamp: START }];
  for (let i = 0; i < count; i++) {
    const at = START + 1000 * (i + 1);
    if (i % 10 === 0) events.push({ type: 'thought', thought: `Step ${i}`, timestamp: at - 1 });
    events.push(...call(`c${i}`, 'Bash', { command: `echo ${i}` }, at, `${i}`));
  }
  return events as SessionEvent[];
}

function feed(events: SessionEvent[], verbosity: Verbosity, focusTimestampMs?: number) {
  return render(() => (
    <div style={{ height: '600px' }}>
      <ActivityTimeline
        sessionId="s-1"
        sessionStatus="completed"
        initialEvents={events}
        initialEventsOwnerSessionId="s-1"
        subscribeToSessionEvents={() => () => {}}
        verbosity={verbosity}
        {...(focusTimestampMs !== undefined ? { focusTimestampMs } : {})}
      />
    </div>
  ));
}

const rows = (container: HTMLElement) =>
  [...container.querySelectorAll<HTMLElement>('[data-row-key]')].map(
    row => `${row.dataset['rowKind']}:${row.textContent?.replace(/\s+/g, ' ').trim().slice(0, 40)}`,
  );

describe('afp the GUI feed renders the presentation rows', () => {
  afterEach(() => cleanup());

  it('coalesces the reads and expands the group in place', async () => {
    const { container, getByTestId } = feed(session(), 1);
    await waitFor(() => expect(getByTestId('activity-group-header')).toBeTruthy());
    expect(getByTestId('activity-group-header').textContent).toContain('Read 3 files');
    expect(container.querySelectorAll('[data-row-kind="technical"]')).toHaveLength(0);
    // Expanding shows the three reads as rows of their own.
    fireEvent.click(getByTestId('activity-group-header'));
    await waitFor(() =>
      expect(container.querySelectorAll('[data-row-key^="event:"]').length).toBeGreaterThan(4),
    );
    expect(getByTestId('activity-group-header').getAttribute('aria-expanded')).toBe('true');
  });

  it('shortens a long output with "… +N lines (show all)"', async () => {
    const { getByTestId, queryByTestId } = feed(session(), 1);
    await waitFor(() => expect(getByTestId('activity-show-all')).toBeTruthy());
    expect(getByTestId('activity-show-all').textContent).toContain('+26 lines');
    fireEvent.click(getByTestId('activity-show-all'));
    await waitFor(() => expect(queryByTestId('activity-show-all')).toBeNull());
  });

  it('the row menu shows the hidden events here', async () => {
    const { container, getByTestId } = feed(session(), 1);
    await waitFor(() => expect(getByTestId('activity-group-header')).toBeTruthy());
    // The session's initial metadata is a marker; a click reveals it.
    const marker = getByTestId('activity-hidden-marker');
    expect(marker.textContent).toContain('1 hidden');
    fireEvent.click(marker);
    await waitFor(() =>
      expect(container.querySelectorAll('[data-row-kind="technical"]')).toHaveLength(1),
    );
    // The group's menu: the hidden run right after it (the llm_usage), and Expand.
    const group = getByTestId('activity-group-header').closest<HTMLElement>('[data-row-key]')!;
    fireEvent.contextMenu(group, { clientX: 10, clientY: 10 });
    await waitFor(() => expect(getByTestId('activity-row-menu')).toBeTruthy());
    expect(getByTestId('activity-row-menu-hidden').textContent).toBe('Show hidden events here (1)');
    expect(getByTestId('activity-row-menu-expand').textContent).toBe('Expand');
    fireEvent.click(getByTestId('activity-row-menu-hidden'));
    await waitFor(() =>
      expect(container.querySelectorAll('[data-row-kind="technical"]')).toHaveLength(2),
    );
  });

  it('level 3 shows the technical events as quiet rows; level 0 one line per turn', async () => {
    const everything = feed(session(), 3);
    await waitFor(() =>
      expect(everything.container.querySelectorAll('[data-row-kind="technical"]')).toHaveLength(2),
    );
    cleanup();
    const summary = feed(session(), 0);
    await waitFor(() =>
      expect(summary.container.querySelector('[data-row-kind="summary"]')).toBeTruthy(),
    );
    expect(rows(summary.container).some(row => /Worked .*read 3 files/.test(row))).toBe(true);
  });
});

describe('tdp_areq25 the virtualized feed', () => {
  // jsdom lays nothing out and keeps no scroll position: the scroll offset an
  // element is given is kept, as a browser keeps it.
  const scrolled = new WeakMap<Element, number>();
  const original = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');
  beforeAll(() => {
    Object.defineProperty(Element.prototype, 'scrollTop', {
      configurable: true,
      get(this: Element) {
        return scrolled.get(this) ?? 0;
      },
      set(this: Element, value: number) {
        scrolled.set(this, value);
      },
    });
  });
  afterAll(() => {
    if (original) Object.defineProperty(Element.prototype, 'scrollTop', original);
  });
  afterEach(() => cleanup());

  it('a 5,000-event session renders a bounded number of rows, and a seek lands on its row', async () => {
    const events = longSession(2500); // 5,001 events: the prompt, 2,500 calls, 250 thoughts
    expect(events.length).toBeGreaterThanOrEqual(5000);
    const { container } = feed(events, 2);
    await waitFor(() =>
      expect(
        Number(container.querySelector('[data-row-count]')?.getAttribute('data-row-count')),
      ).toBe(2751),
    );
    const rendered = container.querySelectorAll('[data-row-key]').length;
    expect(rendered).toBeGreaterThan(0);
    expect(rendered).toBeLessThan(80);
    cleanup();

    // A seek to the 2,000th call: its row is rendered and outlined.
    const moment = START + 1000 * 2000;
    const seeked = feed(events, 2, moment);
    await waitFor(() => {
      const outlined = seeked.container.querySelector<HTMLElement>('.outline-amber-400\\/80');
      expect(outlined?.textContent).toContain('echo 1999');
      expect(
        seeked.container.querySelector('[data-row-count]')?.getAttribute('data-seek-row'),
      ).toBe(outlined?.getAttribute('data-row-key'));
    });
    expect(seeked.container.querySelectorAll('[data-row-key]').length).toBeLessThan(80);
  });

  it("a seek's end returns to following the bottom, and the same moment seeks again", async () => {
    const events = longSession(300);
    const [moment, setMoment] = createSignal<number | undefined>();
    const { container, queryByTestId } = render(() => (
      <div style={{ height: '600px' }}>
        <ActivityTimeline
          sessionId="s-1"
          sessionStatus="completed"
          initialEvents={events}
          initialEventsOwnerSessionId="s-1"
          subscribeToSessionEvents={() => () => {}}
          verbosity={2}
          {...(moment() !== undefined ? { focusTimestampMs: moment()! } : {})}
        />
      </div>
    ));
    await waitFor(() => expect(container.querySelector('[data-row-key]')).toBeTruthy());
    expect(queryByTestId('jump-to-latest-button')).toBeNull();
    const at = START + 1000 * 100;
    setMoment(at);
    await waitFor(() => expect(queryByTestId('jump-to-latest-button')).toBeTruthy());
    // A preview left (or Back to live): following the bottom again.
    setMoment(undefined);
    await waitFor(() => expect(queryByTestId('jump-to-latest-button')).toBeNull());
    // The same moment again is a seek again.
    setMoment(at);
    await waitFor(() => {
      expect(queryByTestId('jump-to-latest-button')).toBeTruthy();
      expect(container.querySelector('.outline-amber-400\\/80')?.textContent).toContain('echo 99');
    });
  });
});
