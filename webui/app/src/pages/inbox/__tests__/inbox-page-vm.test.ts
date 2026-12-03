/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The inbox page's ViewModel (specs/WebUI-PRD.md, WINBOX-AREQ1): the order is
 * the server's, the page reads every 60 s while visible and never while
 * hidden, and a read never moves the cards or the focus until the reader
 * applies it.
 *
 * Mock justification: the page's services are the stand-in ones
 * (`stand-ins/inbox.tsx`), whose read answers fixed lists; the REST call is
 * covered by js-libs/rest-client. Time is vitest's fake clock, so the cadence
 * is measured, not slept.
 */

import { createRoot, createSignal } from 'solid-js';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { InboxItem, InboxResponse } from '@agent-harbor/rest-client';

import { createStandInWorkspaceSidebarServices } from '../../../stand-ins/sidebar';
import { createFixtureHomeApi } from '../../../stand-ins/home';
import {
  createStandInInboxPageServices,
  storyInboxPageItems,
  type StandInInboxPageOptions,
} from '../../../stand-ins/inbox';
import {
  INBOX_PAGE_BACKOFF_MAX_MS,
  INBOX_PAGE_REFRESH_MS,
  createInboxPageVM,
  pendingLabel,
  reconcileInbox,
  type InboxPageVM,
} from '../inbox-page-vm';
import type { InboxPageServices } from '../services';

const items = storyInboxPageItems(6);
const [a, b, c, d] = items as [InboxItem, InboxItem, InboxItem, InboxItem];

let dispose: (() => void) | undefined;

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date('2026-12-03T12:00:00Z'));
});

afterEach(() => {
  dispose?.();
  dispose = undefined;
  vi.useRealTimers();
});

/** The VM over `services`, its `?item=` kept the way the route's router would. */
function mount(
  overrides: Partial<StandInInboxPageOptions> & { services?: InboxPageServices } = {},
  initialItem?: string,
) {
  const [item, setItem] = createSignal<string | undefined>(initialItem);
  const visits: string[] = [];
  const navigate = (path: string) => {
    visits.push(path);
    const url = new URL(path, 'http://test.local');
    if (url.pathname === '/inbox') setItem(url.searchParams.get('item') ?? undefined);
  };
  // The stand-in's read counter; a test's own services count their reads themselves.
  const services = (overrides.services ??
    createStandInInboxPageServices({
      sidebar: createStandInWorkspaceSidebarServices({
        tree: createFixtureHomeApi(),
        navigate,
        pollMs: 0,
      }),
      navigate,
      ...overrides,
    })) as ReturnType<typeof createStandInInboxPageServices>;
  let vm!: InboxPageVM;
  createRoot(release => {
    dispose = release;
    vm = createInboxPageVM(services, { item, sidebars: { left: false, right: false } });
  });
  return { vm, services, item, visits };
}

/** Let the read in flight answer. */
const settle = () => vi.advanceTimersByTimeAsync(0);

const ids = (vm: InboxPageVM) => vm.keys();
const sessionIds = (list: readonly InboxItem[]) => list.map(item => item.session.id);

describe('inbox page view model', () => {
  it('winbox_areq1_the_cards_follow_the_servers_order', async () => {
    // The server's `position` is the order, whatever order the array is in.
    const response: InboxResponse = {
      items: [
        { ...c, position: 3 },
        { ...a, position: 1 },
        { ...b, position: 2 },
      ],
      generatedAt: new Date().toISOString(),
    };
    const services = createStandInInboxPageServices({
      sidebar: createStandInWorkspaceSidebarServices({ tree: createFixtureHomeApi(), pollMs: 0 }),
    });
    services.readInbox = () => Promise.resolve(response);
    const { vm } = mount({ services });
    await settle();
    expect(ids(vm)).toEqual(sessionIds([a, b, c]));
    expect(vm.loaded()).toBe(true);
  });

  it('winbox_areq1_reads_once_a_minute_while_visible', async () => {
    const { services } = mount();
    await settle();
    expect(services.reads).toBe(1);
    await vi.advanceTimersByTimeAsync(INBOX_PAGE_REFRESH_MS - 1_000);
    expect(services.reads).toBe(1);
    await vi.advanceTimersByTimeAsync(1_000);
    expect(services.reads).toBe(2);
    await vi.advanceTimersByTimeAsync(INBOX_PAGE_REFRESH_MS);
    expect(services.reads).toBe(3);
  });

  it('winbox_areq1_reads_nothing_while_the_tab_is_hidden_and_reads_on_return', async () => {
    let hidden = false;
    const { services } = mount({ isHidden: () => hidden });
    await settle();
    expect(services.reads).toBe(1);
    hidden = true;
    await vi.advanceTimersByTimeAsync(5 * INBOX_PAGE_REFRESH_MS);
    expect(services.reads).toBe(1);
    hidden = false;
    document.dispatchEvent(new Event('visibilitychange'));
    await settle();
    expect(services.reads).toBe(2);
  });

  it('winbox_areq1_a_quick_return_to_the_tab_does_not_read_again', async () => {
    let hidden = false;
    const { services } = mount({ isHidden: () => hidden });
    await settle();
    hidden = true;
    await vi.advanceTimersByTimeAsync(10_000);
    hidden = false;
    document.dispatchEvent(new Event('visibilitychange'));
    await settle();
    // Less than a period since the last read: the return does not read.
    expect(services.reads).toBe(1);
  });

  it('winbox_areq1_a_refresh_moves_no_card_and_keeps_the_focus', async () => {
    const { vm, item } = mount(
      {
        reads: [
          [a, b, c],
          [d, c, a, b],
        ],
      },
      b.session.id,
    );
    await settle();
    expect(ids(vm)).toEqual(sessionIds([a, b, c]));
    expect(vm.pendingLabel()).toBeNull();

    await vi.advanceTimersByTimeAsync(INBOX_PAGE_REFRESH_MS);
    // The new item and the new order are held; the cards stay where they were.
    expect(ids(vm)).toEqual(sessionIds([a, b, c]));
    expect(vm.pending()).toEqual({ added: 1, reordered: true, left: 0 });
    expect(vm.pendingLabel()).toBe('1 new · order changed');
    expect(item()).toBe(b.session.id);

    vm.applyPending();
    expect(ids(vm)).toEqual(sessionIds([d, c, a, b]));
    expect(vm.pendingLabel()).toBeNull();
    // The focused card is still the focused card.
    expect(item()).toBe(b.session.id);
    expect(vm.focused()?.item.session.id).toBe(b.session.id);
  });

  it('winbox_areq1_an_item_that_left_stays_in_place_marked_until_applied', async () => {
    const fresher = { ...b, explanation: 'Urgent priority · waiting 1 min' };
    const { vm } = mount({
      reads: [
        [a, b, c],
        [fresher, c],
      ],
    });
    await settle();
    await vi.advanceTimersByTimeAsync(INBOX_PAGE_REFRESH_MS);
    expect(ids(vm)).toEqual(sessionIds([a, b, c]));
    // Updated in place, and the item that left is marked, not removed.
    expect(vm.cardFor(b.session.id)?.item.explanation).toBe(fresher.explanation);
    expect(vm.cardFor(a.session.id)?.waiting).toBe(false);
    expect(vm.pending()).toEqual({ added: 0, reordered: false, left: 1 });
    vm.applyPending();
    expect(ids(vm)).toEqual(sessionIds([b, c]));
  });

  it('winbox_areq1_an_empty_list_takes_a_read_as_it_comes', async () => {
    const { vm } = mount({ reads: [[], [a, b]] });
    await settle();
    expect(ids(vm)).toEqual([]);
    expect(vm.loaded()).toBe(true);
    await vi.advanceTimersByTimeAsync(INBOX_PAGE_REFRESH_MS);
    expect(ids(vm)).toEqual(sessionIds([a, b]));
    expect(vm.pendingLabel()).toBeNull();
  });

  it('winbox_areq1_a_failed_read_says_why_and_retry_reads_now', async () => {
    const services = createStandInInboxPageServices({
      sidebar: createStandInWorkspaceSidebarServices({ tree: createFixtureHomeApi(), pollMs: 0 }),
      fail: 'connection refused',
    });
    const { vm } = mount({ services });
    await settle();
    expect(vm.error()).toBe('connection refused');
    expect(vm.loading()).toBe(false);
    expect(vm.loaded()).toBe(false);
    services.readInbox = () =>
      Promise.resolve({ items: [a], generatedAt: new Date().toISOString() });
    await vm.refresh();
    expect(vm.error()).toBeNull();
    expect(ids(vm)).toEqual(sessionIds([a]));
  });

  it('winbox_areq1_an_in_place_refresh_keeps_the_same_keys', async () => {
    // The card list re-runs its reveal (a scroll to the focused card) when its
    // keys change: a read that only updates cards in place must not change them.
    const fresher = { ...b, explanation: 'Urgent priority · waiting 1 min' };
    const { vm } = mount(
      {
        reads: [
          [a, b, c],
          [a, fresher, c],
        ],
      },
      b.session.id,
    );
    await settle();
    const before = vm.keys();
    await vi.advanceTimersByTimeAsync(INBOX_PAGE_REFRESH_MS);
    expect(vm.cardFor(b.session.id)?.item.explanation).toBe(fresher.explanation);
    expect(vm.keys()).toBe(before);
  });

  it('winbox_areq1_failed_reads_back_off_and_retry_brings_the_minute_back', async () => {
    const services = createStandInInboxPageServices({
      sidebar: createStandInWorkspaceSidebarServices({ tree: createFixtureHomeApi(), pollMs: 0 }),
    });
    let reads = 0;
    let failing = true;
    services.readInbox = () => {
      reads += 1;
      return failing
        ? Promise.reject(new Error('connection refused'))
        : Promise.resolve({ items: [a], generatedAt: new Date().toISOString() });
    };
    const { vm } = mount({ services });
    await settle();
    expect(reads).toBe(1);
    // 60 s doubled: the next read waits 2 min, then 4, then the 5 min ceiling.
    await vi.advanceTimersByTimeAsync(INBOX_PAGE_REFRESH_MS);
    expect(reads).toBe(1);
    await vi.advanceTimersByTimeAsync(INBOX_PAGE_REFRESH_MS);
    expect(reads).toBe(2);
    await vi.advanceTimersByTimeAsync(4 * INBOX_PAGE_REFRESH_MS);
    expect(reads).toBe(3);
    await vi.advanceTimersByTimeAsync(INBOX_PAGE_BACKOFF_MAX_MS - 1_000);
    expect(reads).toBe(3);
    await vi.advanceTimersByTimeAsync(1_000);
    expect(reads).toBe(4);
    // Retry reads once, and the cadence is the minute again.
    failing = false;
    await vm.refresh();
    expect(reads).toBe(5);
    expect(vm.error()).toBeNull();
    expect(ids(vm)).toEqual(sessionIds([a]));
    await vi.advanceTimersByTimeAsync(INBOX_PAGE_REFRESH_MS);
    expect(reads).toBe(6);
  });

  it('winbox_areq1_keys_move_the_focus_and_enter_shows_the_contents', async () => {
    const { vm, item } = mount({ items: [a, b, c] });
    await settle();
    expect(vm.layout().isFilesVisible).toBe(false);
    expect(vm.onKey('j', false)).toBe('handled');
    expect(item()).toBe(a.session.id);
    vm.onKey('ArrowDown', false, 1);
    expect(item()).toBe(b.session.id);
    vm.onKey('k', false);
    expect(item()).toBe(a.session.id);
    // A key typed into a field is not the list's.
    expect(vm.onKey('j', true)).toBeNull();
    expect(item()).toBe(a.session.id);
    expect(vm.onKey('Enter', false)).toBe('handled');
    expect(vm.layout().isFilesVisible).toBe(true);
    expect(vm.onKey('Escape', false)).toBe('handled');
    expect(item()).toBeUndefined();
    // The page has no filter box: `/` is not the list's.
    expect(vm.onKey('/', false)).toBeNull();
  });

  it('winbox_areq1_open_session_opens_the_items_page', async () => {
    const { vm, services } = mount({ items: [a, b] });
    await settle();
    vm.openSession(b);
    expect((services as unknown as { opened: InboxItem[] }).opened).toEqual([b]);
    expect(vm.itemHref(b)).toBe(`/tasks/${b.session.id}`);
  });
});

describe('inbox page reconciliation', () => {
  it('winbox_areq1_counts_new_reordered_and_left_items', () => {
    expect(reconcileInbox([a, b], [a, b]).pending).toEqual({
      added: 0,
      reordered: false,
      left: 0,
    });
    expect(reconcileInbox([a, b], [b, a, c]).pending).toEqual({
      added: 1,
      reordered: true,
      left: 0,
    });
    expect(reconcileInbox([a, b, c], [a, c]).pending).toEqual({
      added: 0,
      reordered: false,
      left: 1,
    });
  });

  it('winbox_areq1_the_controls_text', () => {
    expect(pendingLabel({ added: 0, reordered: false, left: 0 })).toBeNull();
    expect(pendingLabel({ added: 3, reordered: false, left: 0 })).toBe('3 new');
    expect(pendingLabel({ added: 0, reordered: true, left: 2 })).toBe(
      'order changed · 2 no longer waiting',
    );
  });
});
