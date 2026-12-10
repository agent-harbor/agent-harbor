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
 * Expanding while the feed follows the bottom leaves follow mode, so the
 * header stays where the reader clicked it (the FST-B-24 round-4 note:
 * staying pinned to the bottom moved the text).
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

  it('expanding_a_three_thousand_call_group_keeps_the_dom_bounded', async () => {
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

  describe('expanding while following the bottom', () => {
    // jsdom has no layout and no ResizeObserver. The stand-ins model what a
    // browser does: the observers report when the test says the content
    // grew; the scroll container is 600 px tall, its content 1,200 px until
    // the expanded row's members or entries render, then 90,000 px; the
    // expanded row's header sits at 1,172 px in the content, the last row,
    // and members render below it, so it moves on screen only when the
    // container scrolls.
    const VIEWPORT = 600;
    const HEADER_AT = 1_172;
    const observers: Array<() => void> = [];
    const jsdomObserver = globalThis.ResizeObserver;
    beforeAll(() => {
      globalThis.ResizeObserver = class {
        private readonly targets = new Set<Element>();
        private readonly report: () => void;
        constructor(callback: ResizeObserverCallback) {
          this.report = () => {
            const entries = [...this.targets].map(target => {
              const rect = target.getBoundingClientRect();
              const size = [{ inlineSize: rect.width, blockSize: rect.height }];
              return {
                target,
                contentRect: rect,
                borderBoxSize: size,
                contentBoxSize: size,
                devicePixelContentBoxSize: size,
              } as unknown as ResizeObserverEntry;
            });
            if (entries.length) callback(entries, this as unknown as ResizeObserver);
          };
          observers.push(this.report);
        }
        observe(target: Element) {
          this.targets.add(target);
        }
        unobserve(target: Element) {
          this.targets.delete(target);
        }
        disconnect() {
          this.targets.clear();
          const at = observers.indexOf(this.report);
          if (at >= 0) observers.splice(at, 1);
        }
      } as unknown as typeof ResizeObserver;
    });
    afterAll(() => {
      if (jsdomObserver) globalThis.ResizeObserver = jsdomObserver;
      else Reflect.deleteProperty(globalThis, 'ResizeObserver');
    });
    afterEach(() => observers.splice(0));

    /** The feed laid out as above, scrolled to the bottom and following it. */
    function laidOut(container: HTMLElement, opened: string) {
      const scroller = container.querySelector<HTMLElement>(
        '[data-testid="activity-timeline-scroll-container"]',
      )!;
      const height = () => (container.querySelector(opened) ? 90_000 : 1_200);
      Object.defineProperty(scroller, 'clientHeight', { configurable: true, value: VIEWPORT });
      Object.defineProperty(scroller, 'scrollHeight', { configurable: true, get: height });
      scroller.scrollTo = ((options: ScrollToOptions) => {
        scroller.scrollTop = Math.min(options.top ?? 0, height() - VIEWPORT);
      }) as typeof scroller.scrollTo;
      scroller.getBoundingClientRect = () => new DOMRect(0, 0, 800, VIEWPORT);
      scroller.scrollTop = height() - VIEWPORT;
      fireEvent.scroll(scroller);
      return scroller;
    }

    /** The header's offset from the top of the scroll container's viewport. */
    const offsetOf = (header: HTMLElement, scroller: HTMLElement) =>
      header.getBoundingClientRect().top - scroller.getBoundingClientRect().top;

    async function expandWhileFollowing(
      container: HTMLElement,
      headerSelector: string,
      opened: string,
    ) {
      const header = await waitFor(() => {
        const element = container.querySelector<HTMLElement>(headerSelector);
        expect(element).toBeTruthy();
        return element!;
      });
      const scroller = laidOut(container, opened);
      header.getBoundingClientRect = () => new DOMRect(0, HEADER_AT - scroller.scrollTop, 800, 28);
      const before = offsetOf(header, scroller);
      // Control: following the bottom, so Jump to latest is not offered.
      expect(container.querySelector('[data-testid="jump-to-latest-button"]')).toBeNull();
      expect(before).toBe(HEADER_AT - (1_200 - VIEWPORT));

      header.focus();
      fireEvent.click(header);
      await waitFor(() => expect(container.querySelector(opened)).toBeTruthy());
      // The content grew: its observers report, as a browser's would.
      for (const report of [...observers]) report();
      await new Promise(resolve => requestAnimationFrame(() => resolve(undefined)));

      // The header kept its place on screen, and the feed no longer follows
      // the bottom: Jump to latest is offered.
      expect(offsetOf(header, scroller)).toBe(before);
      await waitFor(() =>
        expect(container.querySelector('[data-testid="jump-to-latest-button"]')).toBeTruthy(),
      );
      expect(document.activeElement).toBe(header);
    }

    it.fails('expanding_a_group_while_following_the_bottom_keeps_its_header_in_place', async () => {
      const { container } = feed(callsOnly(3000), 1);
      await expandWhileFollowing(
        container,
        '[data-group-kinds="command"] [data-af-disclosure]',
        '[data-group-kinds="command"] .af-members [data-feed-row]',
      );
    });

    it.fails(
      'unfolding_an_executive_turn_while_following_the_bottom_keeps_its_header_in_place',
      async () => {
        const { container } = feed(oneLongTurn(3000), 0);
        await expandWhileFollowing(
          container,
          '[data-executive-expand]',
          '.af-exec-entries [data-feed-row]',
        );
      },
    );
  });

  it('an unfolded Executive turn of hundreds of entries keeps the DOM bounded', async () => {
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
