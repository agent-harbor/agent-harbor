/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FST-B-55 (specs/Design-System/WebUI/activity-feed-gui.md): the virtual
 * list's bound holds for expanded rows too. The members of an expanded
 * Compact group (FST-B-18) and the entries of an unfolded Executive turn
 * (FST-B-19) are windowed with the top-level rows: expanding a group of
 * 3,000 calls puts only the members near the viewport in the DOM, inside
 * their parent row, and the expanded row's header keeps focus and its place.
 */

import { cleanup, fireEvent, render, waitFor } from '@solidjs/testing-library';
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest';

import type { Verbosity } from '@agent-harbor/webui-shared/lib/activity-presentation';

import { ActivityFeed } from '../../task-details/ActivityFeed';
import type { SessionEvent } from '~/lib/api';

const START = Date.UTC(2026, 11, 10, 10, 0, 0);

/**
 * The bound the top-level window keeps (activity-feed.test.tsx's
 * 5,000-event session renders fewer than this many top-level rows).
 */
const WINDOW_BOUND = 80;

function call(id: string, at: number) {
  return [
    {
      type: 'tool_use',
      tool_name: 'Bash',
      tool_args: { command: `echo ${id}` },
      tool_execution_id: id,
      timestamp: at,
    },
    {
      type: 'tool_result',
      tool_name: 'Bash',
      tool_output: id,
      tool_execution_id: id,
      status: 'completed',
      timestamp: at + 20,
    },
  ];
}

/** One prompt, then `count` consecutive tool calls with no prose between them. */
function callsOnly(count: number): SessionEvent[] {
  const events: unknown[] = [{ type: 'user_input', content: 'Go', timestamp: START }];
  for (let i = 0; i < count; i++) events.push(...call(`c${i}`, START + 1000 * (i + 1)));
  return events as SessionEvent[];
}

/** One prompt, then `count` tool calls, each run of ten after a thought: one long turn. */
function oneLongTurn(count: number): SessionEvent[] {
  const events: unknown[] = [{ type: 'user_input', content: 'Go', timestamp: START }];
  for (let i = 0; i < count; i++) {
    const at = START + 1000 * (i + 1);
    if (i % 10 === 0) events.push({ type: 'thought', thought: `Step ${i}`, timestamp: at - 1 });
    events.push(...call(`c${i}`, at));
  }
  events.push({ type: 'thought', thought: 'All done.', timestamp: START + 1000 * (count + 2) });
  return events as SessionEvent[];
}

function feed(events: SessionEvent[], verbosity: Verbosity) {
  return render(() => (
    <div style={{ height: '600px' }}>
      <ActivityFeed
        sessionId="s-1"
        sessionStatus="completed"
        initialEvents={events}
        initialEventsOwnerSessionId="s-1"
        subscribeToSessionEvents={() => () => {}}
        verbosity={verbosity}
      />
    </div>
  ));
}

const topRows = (container: HTMLElement) =>
  [...container.querySelectorAll<HTMLElement>('.af-feed [data-feed-row]')].filter(
    row => !row.parentElement?.closest('[data-feed-row]'),
  );

/** The rows a nested list renders itself (not the rows nested inside them). */
const ownRows = (list: HTMLElement) => {
  const parent = list.closest('[data-feed-row]');
  return [...list.querySelectorAll<HTMLElement>('[data-feed-row]')].filter(
    row => row.parentElement?.closest('[data-feed-row]') === parent,
  );
};

describe('fst_b_55 expanded rows are windowed with the top-level rows', () => {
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

  it.fails('expanding_a_three_thousand_call_group_keeps_the_dom_bounded', async () => {
    const { container } = feed(callsOnly(3000), 1);
    const group = await waitFor(() => {
      const row = container.querySelector<HTMLElement>('[data-group-kinds="command"]');
      expect(row).toBeTruthy();
      return row!;
    });
    // Control: collapsed, the 3,000 calls are one group row, and no member is
    // in the DOM.
    expect(topRows(container).filter(row => row.matches('[data-group-kinds]'))).toHaveLength(1);
    expect(group.querySelectorAll('.af-members [data-feed-row]')).toHaveLength(0);

    const header = group.querySelector<HTMLElement>('[data-af-disclosure]')!;
    header.focus();
    fireEvent.click(header);
    await waitFor(() =>
      expect(group.querySelectorAll('.af-members [data-feed-row]').length).toBeGreaterThan(0),
    );
    const members = group.querySelector<HTMLElement>('.af-members')!;
    // The members near the viewport are in the DOM, under the same bound as
    // the top-level window; the rest are spacers.
    expect(ownRows(members).length).toBeLessThan(WINDOW_BOUND);
    // They stay inside their parent row: still one top-level group row, and
    // its header kept focus.
    expect(topRows(container).filter(row => row.matches('[data-group-kinds]'))).toHaveLength(1);
    expect(members.closest('[data-feed-row]')).toBe(group);
    expect(document.activeElement).toBe(header);

    // Scrolled to the group's end: its last members render, still bounded.
    const scroller = container.querySelector<HTMLElement>(
      '[data-testid="activity-timeline-scroll-container"]',
    )!;
    scroller.scrollTop = 1_000_000;
    fireEvent.scroll(scroller);
    await waitFor(() => expect(members.textContent).toContain('echo c2999'));
    expect(ownRows(members).length).toBeLessThan(WINDOW_BOUND);
    expect(members.textContent).not.toMatch(/echo c0(?!\d)/);
  });

  it.fails('an unfolded Executive turn of thousands of entries keeps the DOM bounded', async () => {
    const { container } = feed(oneLongTurn(3000), 0);
    const expand = await waitFor(() => {
      const button = container.querySelector<HTMLButtonElement>('[data-executive-expand]');
      expect(button).toBeTruthy();
      return button!;
    });
    expect(container.querySelector('.af-exec-entries')).toBeNull();
    expand.focus();
    fireEvent.click(expand);
    const entries = await waitFor(() => {
      const list = container.querySelector<HTMLElement>('.af-exec-entries');
      expect(list?.querySelectorAll('[data-feed-row]').length).toBeGreaterThan(0);
      return list!;
    });
    // The turn holds hundreds of Compact entries (a thought and a group per
    // ten calls); only those near the viewport are rendered.
    expect(expand.textContent).toMatch(/\d{4} events/);
    expect(ownRows(entries).length).toBeLessThan(WINDOW_BOUND);
    expect(document.activeElement).toBe(expand);
  });
});
