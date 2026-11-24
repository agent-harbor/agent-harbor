/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A fake inbox for the page stories, so the top bar's ‹ Prev, bell and Next ›
 * show as they do in the app (InboxNavigation draws nothing outside an
 * inbox). Two items wait: a blocked question and a feedback request. Next and
 * Prev (and Alt+] / Alt+[) walk the items (the position and the buttons follow), opening one from
 * the bell makes it current, and a priority change is kept on its item.
 */

import { createSignal, onCleanup, onMount, type JSX } from 'solid-js';
import type { InboxItem, SessionPriority } from '@agent-harbor/rest-client';

import {
  InboxContext,
  listenForInboxKeys,
  type InboxContextValue,
} from '../../contexts/InboxContext';

const minutesAgo = (minutes: number) => new Date(Date.now() - minutes * 60_000).toISOString();

export const STORY_INBOX_ITEMS: InboxItem[] = [
  {
    id: 'inbox-1',
    kind: 'blocked_question',
    session: {
      id: 'sess-ux-changes',
      title: 'ux-changes: the changes sidebar',
      agent: 'codex',
      status: 'paused',
    },
    priority: 'high',
    effectivePriority: 'high',
    position: 1,
    explanation: 'High priority · asked 12 min ago',
    enteredAt: minutesAgo(12),
    question: 'Should the pinned file list stay visible when the diff is narrower than 640px?',
  },
  {
    id: 'inbox-2',
    kind: 'async_feedback',
    session: {
      id: 'sess-inbox',
      title: 'Inbox M15: feedback routing',
      agent: 'codex',
      status: 'running',
    },
    priority: 'normal',
    effectivePriority: 'normal',
    position: 2,
    explanation: 'Normal priority · agent still working',
    enteredAt: minutesAgo(40),
  },
];

/**
 * `count` waiting items for the status bar's stories (0, 1, 12, …): the two
 * above first, then feedback requests on numbered sessions.
 */
export function storyInboxItems(count: number): InboxItem[] {
  return Array.from({ length: count }, (_, index) => {
    const base = STORY_INBOX_ITEMS[index];
    if (base) return base;
    return {
      id: `inbox-${index + 1}`,
      kind: 'async_feedback',
      session: {
        id: `sess-story-${index + 1}`,
        title: `Story session ${index + 1}`,
        agent: 'codex',
        status: 'running',
      },
      priority: 'normal',
      effectivePriority: 'normal',
      position: index + 1,
      explanation: 'Normal priority · agent still working',
      enteredAt: minutesAgo(index * 5),
    } satisfies InboxItem;
  });
}

export function createFakeInbox(initial: InboxItem[] = STORY_INBOX_ITEMS): InboxContextValue {
  const [items, setItems] = createSignal<InboxItem[]>(initial);
  // The index of the item on screen, and the ones visited before it (Prev walks back).
  const [current, setCurrent] = createSignal<number | null>(null);
  const [visited, setVisited] = createSignal<number[]>([]);
  const itemFor = (sessionId: string) =>
    items().find(item => item.session.id === sessionId) ?? null;
  const go = (index: number) => {
    const at = current();
    if (at !== null) setVisited(list => [...list, at]);
    setCurrent(index);
  };
  const nextIndex = () => {
    const at = current();
    const next = at === null ? 0 : at + 1;
    return next < items().length ? next : null;
  };
  return {
    items,
    current: () => {
      const at = current();
      return at === null ? null : (items()[at] ?? null);
    },
    degraded: () => [],
    // Every session's wait is known: no indexing line.
    completeness: () => ({ backfill: null, unknown: 0 }),
    itemFor,
    position: () => {
      const at = current();
      return at === null ? null : { index: at + 1, total: items().length };
    },
    arrivedByNavigation: () => current() !== null,
    canNext: () => nextIndex() !== null,
    // No page is kept warm for Next (TDP-AREQ1): the stand-in's Next walks the
    // items without opening their pages, so there is nothing to pre-render.
    nextSessionId: () => null,
    openingSessionId: () => null,
    prevSessionId: () => null,
    canPrev: () => visited().length > 0,
    next: () => {
      const next = nextIndex();
      if (next !== null) go(next);
    },
    prev: () => {
      const back = visited().at(-1);
      if (back === undefined) return;
      setVisited(list => list.slice(0, -1));
      setCurrent(back);
    },
    open: item => {
      const index = items().findIndex(candidate => candidate.id === item.id);
      if (index >= 0) go(index);
    },
    show: () => undefined,
    serverNow: () => Date.now(),
    setPriority: async (sessionId: string, priority: SessionPriority) => {
      setItems(list =>
        list.map(item =>
          item.session.id === sessionId ? { ...item, priority, effectivePriority: priority } : item,
        ),
      );
      return priority;
    },
    refresh: () => undefined,
    budgetItemFor: () => null,
    approveBudget: () => Promise.reject(new Error('No budget approvals in the stories')),
    readStatus: () => ({ state: 'current' }),
    loaded: () => true,
    localNow: () => Date.now(),
  };
}

/** Provides {@link createFakeInbox} to the story's page. */
export function FakeInboxProvider(props: { items?: InboxItem[]; children: JSX.Element }) {
  const inbox = createFakeInbox(props.items);
  // Alt+[ and Alt+] walk it as they walk the app's inbox.
  onMount(() =>
    onCleanup(listenForInboxKeys(step => (step === 'next' ? inbox.next() : inbox.prev()))),
  );
  return <InboxContext.Provider value={inbox}>{props.children}</InboxContext.Provider>;
}
