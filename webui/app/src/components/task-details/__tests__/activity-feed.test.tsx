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
import { afterAll, afterEach, beforeAll, describe, expect, it, onTestFinished, vi } from 'vitest';

import type { Verbosity } from '@agent-harbor/webui-shared/lib/activity-presentation';

import { ActivityFeed } from '../ActivityFeed';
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
      <ActivityFeed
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

const topRows = (container: HTMLElement) =>
  [...container.querySelectorAll<HTMLElement>('.af-feed [data-feed-row]')].filter(
    row => !row.parentElement?.closest('[data-feed-row]'),
  );

describe('the activity feed renders the presentation rows in a GUI style', () => {
  afterEach(() => cleanup());

  it('Compact: the reads are one collapsed row; opening it shows them', async () => {
    const { container } = feed(session(), 1);
    await waitFor(() => expect(container.querySelector('[data-group-kinds="read"]')).toBeTruthy());
    const group = container.querySelector<HTMLElement>('[data-group-kinds="read"]')!;
    // The title names the files (FST-B-48); its tooltip, the most detailed form.
    expect(group.querySelector('[data-group-title]')?.getAttribute('title')).toBe(
      'Read a.rs, b.rs, c.rs',
    );
    expect(container.querySelectorAll('[data-row-kind="technical"]')).toHaveLength(0);
    fireEvent.click(group.querySelector<HTMLElement>('[data-af-disclosure]')!);
    await waitFor(() =>
      expect(group.querySelectorAll('.af-members [data-feed-row]')).toHaveLength(3),
    );
    // FST-B-39a: a group of N ≥ 2 opens to its N rows, each still one line.
    expect(group.querySelectorAll('.af-members [data-feed-row] .af-out')).toHaveLength(0);
  });

  it('Compact: a group of ONE call opens straight to its content, not to a row of one (FST-B-39a)', async () => {
    const { container } = feed(session(), 1);
    await waitFor(() =>
      expect(container.querySelector('[data-group-kinds="command"]')).toBeTruthy(),
    );
    const group = container.querySelector<HTMLElement>('[data-group-kinds="command"]')!;
    // The title ladder is unchanged: the group's line names the call.
    expect(group.querySelector('[data-group-title]')?.getAttribute('title')).toMatch(/cargo test/);
    expect(group.querySelector('.af-out')).toBeNull();
    fireEvent.click(group.querySelector<HTMLElement>('[data-af-disclosure]')!);
    // One step: the call's whole output, under the group's own line.
    await waitFor(() => expect(group.querySelector('.af-out')).toBeTruthy());
    expect(group.querySelector('.af-out')!.textContent).toContain('test 29 ... ok');
    expect(group.querySelector('.af-members')).toBeNull();
    expect(group.querySelectorAll('[data-feed-row]')).toHaveLength(0);
    expect(group.querySelectorAll('.af-line')).toHaveLength(1);
    // Its "less" closes the group itself.
    const less = [...group.querySelectorAll<HTMLElement>('.af-more')].find(
      button => button.textContent === 'less',
    )!;
    fireEvent.click(less);
    await waitFor(() => expect(group.querySelector('.af-out')).toBeNull());
    expect(group.getAttribute('data-af-level')).toBe('0');
  });

  it('Detailed: a long output is shortened with "… +N lines", which opens it', async () => {
    const { container } = feed(session(), 2);
    await waitFor(() => expect(container.querySelector('.af-more')).toBeTruthy());
    const more = container.querySelector<HTMLElement>('.af-more')!;
    expect(more.textContent).toMatch(/\+\d+ lines/);
    fireEvent.click(more);
    await waitFor(() =>
      expect(container.querySelector('.af-more[aria-expanded="true"]')?.textContent).toBe('less'),
    );
  });

  it('the hidden-events divider reveals the technical events it stands for', async () => {
    const { container } = feed(session(), 2);
    await waitFor(() => expect(container.querySelector('.af-divider-label')).toBeTruthy());
    const marker = container.querySelector<HTMLElement>('button.af-divider-label')!;
    expect(marker.textContent).toMatch(/1 hidden event/);
    fireEvent.click(marker);
    await waitFor(() =>
      expect(container.querySelectorAll('[data-row-kind="technical"]').length).toBeGreaterThan(0),
    );
  });

  it('Full shows the technical events as quiet rows; Executive a summary per turn', async () => {
    const full = feed(session(), 3);
    await waitFor(() =>
      expect(full.container.querySelectorAll('[data-row-kind="technical"]')).toHaveLength(2),
    );
    cleanup();
    const executive = feed(session(), 0);
    await waitFor(() => expect(executive.container.querySelector('[data-executive]')).toBeTruthy());
    expect(executive.container.querySelector('[data-executive]')?.textContent).toMatch(
      /read 3 files/i,
    );
  });
});

describe('tdp_areq7 fork points in Executive', () => {
  afterEach(() => cleanup());

  it('an expanded turn has no fork points between its inner events: only between top-level rows', async () => {
    const { container } = render(() => (
      <div style={{ height: '600px' }}>
        <ActivityFeed
          sessionId="s-1"
          sessionStatus="completed"
          initialEvents={session()}
          initialEventsOwnerSessionId="s-1"
          subscribeToSessionEvents={() => () => {}}
          verbosity={0}
          onBranch={() => {}}
        />
      </div>
    ));
    const expand = await waitFor(() => {
      const button = container.querySelector<HTMLButtonElement>('[data-executive-expand]');
      expect(button).toBeTruthy();
      return button!;
    });
    fireEvent.click(expand);
    const entries = await waitFor(() => {
      const list = container.querySelector<HTMLElement>('.af-exec-entries');
      expect(list?.querySelectorAll('[data-feed-row]').length).toBeGreaterThan(1);
      return list!;
    });
    expect(entries.querySelectorAll('[data-testid="branch-insertion-point"]')).toHaveLength(0);
    // The top-level rows still offer theirs.
    expect(
      container.querySelectorAll('[data-testid="branch-insertion-point"]').length,
    ).toBeGreaterThan(0);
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
    const rendered = topRows(container).length;
    expect(rendered).toBeGreaterThan(0);
    expect(rendered).toBeLessThan(80);
    cleanup();

    // A seek to the 2,000th call: its row is rendered and outlined.
    const moment = START + 1000 * 2000;
    const seeked = feed(events, 2, moment);
    await waitFor(() => {
      const outlined = seeked.container.querySelector<HTMLElement>('[data-seek]');
      expect(outlined?.textContent).toContain('echo 1999');
      expect(
        seeked.container.querySelector('[data-row-count]')?.getAttribute('data-seek-row'),
      ).toBe(outlined?.getAttribute('data-row-id'));
    });
    expect(topRows(seeked.container).length).toBeLessThan(80);
  });

  it('expanding_a_three_thousand_call_group_keeps_the_dom_bounded', async () => {
    // FST-B-55: 3,000 consecutive tool calls with no prose, Compact: one group.
    const events: unknown[] = [{ type: 'user_input', content: 'Go', timestamp: START }];
    for (let i = 0; i < 3000; i++) {
      events.push(
        ...call(`c${i}`, 'Bash', { command: `echo ${i}` }, START + 1000 * (i + 1), `${i}`),
      );
    }
    const { container } = feed(events as SessionEvent[], 1);
    const group = await waitFor(() => {
      const found = container.querySelector<HTMLElement>('[data-group-kinds="command"]');
      expect(found).toBeTruthy();
      return found!;
    });
    // Control: collapsed, the group is one row and holds none of its members.
    expect(topRows(container).filter(row => row.hasAttribute('data-group-kinds'))).toHaveLength(1);
    expect(group.querySelectorAll('[data-feed-row]')).toHaveLength(0);

    const disclosure = group.querySelector<HTMLElement>('[data-af-disclosure]')!;
    disclosure.focus();
    fireEvent.click(disclosure);
    await waitFor(() =>
      expect(group.querySelectorAll('.af-members [data-feed-row]').length).toBeGreaterThan(0),
    );
    // Only the members near the viewport: the top-level window's bound.
    expect(group.querySelectorAll('.af-members [data-feed-row]').length).toBeLessThan(80);
    // The members stay inside their parent row, which keeps focus.
    expect(topRows(container).filter(row => row.hasAttribute('data-group-kinds'))).toHaveLength(1);
    expect(document.activeElement).toBe(disclosure);
    expect(group.querySelector('.af-members [data-feed-row]')?.textContent).toContain('echo 0');

    // Scrolled far into the group, the members there render, still bounded.
    const scroller = container.querySelector<HTMLElement>(
      '[data-testid="activity-timeline-scroll-container"]',
    )!;
    scroller.scrollTop = 40_000;
    fireEvent.scroll(scroller);
    await waitFor(() =>
      expect(group.querySelector('.af-members [data-feed-row]')?.textContent).not.toContain(
        'echo 0',
      ),
    );
    expect(group.querySelectorAll('.af-members [data-feed-row]').length).toBeLessThan(80);
  });

  it("an expanded group's window follows where its members sit in the scroller", async () => {
    // FST-B-55: the members' window is measured from the list's own top in
    // the scrolled content, so it composes with what is above the list. jsdom
    // lays nothing out: the scroller is 600 px tall at the viewport's top, and
    // the members' list starts 1,000 px into the scrolled content.
    const LIST_TOP = 1000;
    const events: unknown[] = [{ type: 'user_input', content: 'Go', timestamp: START }];
    for (let i = 0; i < 3000; i++) {
      events.push(
        ...call(`c${i}`, 'Bash', { command: `echo ${i}` }, START + 1000 * (i + 1), `${i}`),
      );
    }
    const { container } = feed(events as SessionEvent[], 1);
    const scroller = container.querySelector<HTMLElement>(
      '[data-testid="activity-timeline-scroll-container"]',
    )!;
    Object.defineProperty(scroller, 'clientHeight', { configurable: true, value: 600 });
    const zero = new DOMRect(0, 0, 0, 0);
    vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (
      this: Element,
    ) {
      if (this === scroller) return new DOMRect(0, 0, 800, 600);
      if (this.hasAttribute('data-child-window')) {
        return new DOMRect(0, LIST_TOP - scroller.scrollTop, 800, 3000 * 28);
      }
      return zero;
    });
    try {
      const group = await waitFor(() => {
        const found = container.querySelector<HTMLElement>('[data-group-kinds="command"]');
        expect(found).toBeTruthy();
        return found!;
      });
      fireEvent.click(group.querySelector<HTMLElement>('[data-af-disclosure]')!);
      const list = await waitFor(() => {
        const found = group.querySelector<HTMLElement>('[data-child-window]');
        expect(found).toBeTruthy();
        return found!;
      });
      expect(Number(list.getAttribute('data-child-count'))).toBe(3000);

      scroller.scrollTop = 40_000;
      fireEvent.scroll(scroller);
      // 39,000 px into the list, less the 300 px overscan, at 28 px a member.
      const start = Math.floor((40_000 - LIST_TOP - 300) / 28);
      await waitFor(() =>
        expect(list.getAttribute('data-child-window')?.split('-')[0]).toBe(String(start)),
      );
      expect(list.querySelector('[data-feed-row]')?.textContent).toContain(`echo ${start}`);
    } finally {
      vi.restoreAllMocks();
    }
  });

  it("an unfolded Executive turn's entries are windowed too (FST-B-55)", async () => {
    // One turn: 2,000 calls broken by a thought every 10, about 400 Compact entries.
    // The scroll listeners the feed's scroller holds: a windowed list adds one.
    let scrollListeners = 0;
    const isScroller = (target: unknown, type: string) =>
      type === 'scroll' &&
      target instanceof Element &&
      target.getAttribute('data-testid') === 'activity-timeline-scroll-container';
    const add = EventTarget.prototype.addEventListener;
    const remove = EventTarget.prototype.removeEventListener;
    vi.spyOn(EventTarget.prototype, 'addEventListener').mockImplementation(function (
      this: EventTarget,
      ...args: Parameters<EventTarget['addEventListener']>
    ) {
      if (isScroller(this, args[0])) scrollListeners += 1;
      add.apply(this, args);
    });
    vi.spyOn(EventTarget.prototype, 'removeEventListener').mockImplementation(function (
      this: EventTarget,
      ...args: Parameters<EventTarget['removeEventListener']>
    ) {
      if (isScroller(this, args[0])) scrollListeners -= 1;
      remove.apply(this, args);
    });
    onTestFinished(() => {
      vi.restoreAllMocks();
    });
    const { container } = feed(longSession(2000), 0);
    const expand = await waitFor(() => {
      const button = container.querySelector<HTMLButtonElement>('[data-executive-expand]');
      expect(button).toBeTruthy();
      return button!;
    });
    // Folded, the turn builds none of its entries and listens to no scroll.
    expect(container.querySelector('.af-exec-entries')).toBeNull();
    const folded = scrollListeners;
    fireEvent.click(expand);
    const entries = await waitFor(() => {
      const list = container.querySelector<HTMLElement>('.af-exec-entries');
      expect(list?.querySelectorAll('[data-feed-row]').length).toBeGreaterThan(0);
      return list!;
    });
    const rendered = [...entries.querySelectorAll<HTMLElement>('[data-feed-row]')].filter(
      row => row.parentElement?.closest('[data-feed-row]') === entries.closest('[data-feed-row]'),
    );
    expect(rendered.length).toBeGreaterThan(0);
    expect(rendered.length).toBeLessThan(80);
    // Over the threshold: the bound comes from the window, not from a short list.
    expect(
      Number(entries.querySelector('[data-child-window]')?.getAttribute('data-child-count')),
    ).toBeGreaterThan(150);
    expect(scrollListeners).toBe(folded + 1);
    // Folded again, its entries and their listener are gone.
    fireEvent.click(expand);
    await waitFor(() => expect(container.querySelector('.af-exec-entries')).toBeNull());
    expect(scrollListeners).toBe(folded);
  });

  it("a seek's end returns to following the bottom, and the same moment seeks again", async () => {
    const events = longSession(300);
    const [moment, setMoment] = createSignal<number | undefined>();
    const { container, queryByTestId } = render(() => (
      <div style={{ height: '600px' }}>
        <ActivityFeed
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
    await waitFor(() => expect(container.querySelector('[data-feed-row]')).toBeTruthy());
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
      expect(container.querySelector('[data-seek]')?.textContent).toContain('echo 99');
    });
  });
});

describe('feed_51 Jump to latest', () => {
  afterEach(() => cleanup());

  it('is a small round button in the corner that counts the events since the reader scrolled up', async () => {
    let emit: ((event: SessionEvent) => void) | undefined;
    const { container, findByTestId, queryByTestId } = render(() => (
      <div style={{ height: '600px' }}>
        <ActivityFeed
          sessionId="s-1"
          sessionStatus="running"
          initialEvents={session()}
          initialEventsOwnerSessionId="s-1"
          subscribeToSessionEvents={(_id: string, handler: (event: SessionEvent) => void) => {
            emit = handler;
            return () => {};
          }}
          verbosity={2}
        />
      </div>
    ));
    await waitFor(() => expect(container.querySelector('[data-feed-row]')).toBeTruthy());
    expect(queryByTestId('jump-to-latest-button')).toBeNull();

    // A scroll up by the user: following stops, the button shows, nothing new yet.
    const scroller = await findByTestId('activity-timeline-scroll-container');
    fireEvent.wheel(scroller, { deltaY: -120 });
    const jump = await findByTestId('jump-to-latest-button');
    expect(jump.tagName).toBe('BUTTON');
    expect(jump.classList.contains('af-jump')).toBe(true);
    // No words in the button: the arrow, and the words are the tooltip and name.
    expect(jump.textContent).toBe('');
    expect(jump.getAttribute('title')).toBe('Jump to latest');
    expect(jump.getAttribute('aria-label')).toBe('Jump to latest');
    expect(queryByTestId('unseen-event-count')).toBeNull();

    // Events arrive while scrolled up: the badge counts them.
    for (let i = 0; i < 3; i++) {
      emit?.({
        type: 'thinking',
        sessionId: 's-1',
        thought: `Still working ${i}`,
        ts: new Date(START + 10_000 + i * 1000).toISOString(),
      } as SessionEvent);
    }
    await waitFor(() => expect(queryByTestId('unseen-event-count')?.textContent).toBe('3'));
    expect(jump.getAttribute('title')).toBe('Jump to latest (3 new)');
    expect(jump.getAttribute('aria-label')).toBe('Jump to latest (3 new)');

    // A click follows again: the button goes.
    fireEvent.click(jump);
    await waitFor(() => expect(queryByTestId('jump-to-latest-button')).toBeNull());
  });
});
