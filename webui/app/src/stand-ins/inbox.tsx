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
import type { InboxItem, InboxResponse, SessionPriority } from '@agent-harbor/rest-client';

import {
  InboxContext,
  listenForInboxKeys,
  type InboxContextValue,
  type InboxReadStatus,
} from '../contexts/InboxContext';
import type { InboxDegradedServer } from '@agent-harbor/webui-shared/viewmodel/inbox-vm';
import type { ChangesApi } from '../components/changes-sidebar/changes-api';
import type { InboxPageServices } from '../pages/inbox/services';
import { createMockChangesApi } from './changes';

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

/** A budget pause waiting for its top-up (a campaign over its USD limit, two sessions paused). */
export function storyBudgetPauseItem(): InboxItem {
  return {
    id: 'sess-budget@1',
    kind: 'budget_approval_required',
    priority: 'high',
    effectivePriority: 'high',
    session: {
      id: 'sess-budget',
      title: 'Migrate billing to usage metering',
      status: 'paused_by_budget',
    },
    position: 1,
    explanation: 'Paused: the campaign reached its $10.00 budget',
    enteredAt: minutesAgo(3),
    budget: {
      pause: {
        trippedAtMs: Date.now() - 180_000,
        scope: 'campaign',
        window: 'per_campaign',
        unit: 'usd',
        limitValue: 10_000_000,
        spentValue: 10_040_000,
        suggestedTopUp: 2_540_000,
      },
      campaignId: 'task-billing',
      pausedSessions: ['sess-budget', 'sess-budget-2'],
      cacheExpiresInSecs: 220,
      spend: {
        tokens: { uncachedInput: 1_010, cacheRead: 5_000, cacheWrite: 500, output: 1_040 },
        costMicrodollars: 10_290_000,
        unpricedTurns: 0,
        topSessions: [
          { id: 'sess-budget', tokens: 2_000, costMicrodollars: 10_040_000 },
          { id: 'sess-budget-2', tokens: 5_550, costMicrodollars: 250_000 },
        ],
        topModels: [{ id: 'claude-sonnet-4-5', tokens: 7_550, costMicrodollars: 10_290_000 }],
      },
    },
  } as InboxItem;
}

/** How the stand-in inbox's read goes, beside its items. */
export interface StandInInboxOptions {
  /** The read's state (default: current). */
  readStatus?: InboxReadStatus;
  /** Connected servers whose items are missing (default: none). */
  degraded?: InboxDegradedServer[];
  /** Whether a first read has answered (default: true). */
  loaded?: boolean;
}

export function createFakeInbox(
  initial: InboxItem[] = STORY_INBOX_ITEMS,
  options: StandInInboxOptions = {},
): InboxContextValue {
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
    degraded: () => options.degraded ?? [],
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
    budgetItemFor: sessionId =>
      items().find(
        item =>
          item.kind === 'budget_approval_required' &&
          (item.session.id === sessionId || item.budget?.pausedSessions.includes(sessionId)),
      ) ?? null,
    approveBudget: () => Promise.reject(new Error('No budget approvals in the stories')),
    readStatus: () => options.readStatus ?? { state: 'current' },
    loaded: () => options.loaded ?? true,
    localNow: () => Date.now(),
  };
}

/** Provides {@link createFakeInbox} to the story's page. */
export function FakeInboxProvider(props: {
  items?: InboxItem[];
  options?: StandInInboxOptions;
  children: JSX.Element;
}) {
  const inbox = createFakeInbox(props.items, props.options);
  // Alt+[ and Alt+] walk it as they walk the app's inbox.
  onMount(() =>
    onCleanup(listenForInboxKeys(step => (step === 'next' ? inbox.next() : inbox.prev()))),
  );
  return <InboxContext.Provider value={inbox}>{props.children}</InboxContext.Provider>;
}

// -----------------------------------------------------------------------------
// The inbox page (WINBOX-AREQ1)
// -----------------------------------------------------------------------------

const PAGE_TITLES = [
  'Rework the vault unsealing',
  'Inbox M15: feedback routing',
  'ux-changes: the changes sidebar',
  'Migrate billing to usage metering',
  'Fleet pulse: idle hosts',
  'Session handles in the CLI',
  'Spec audit of the REST service',
  'Terminal predictive echo',
];
const PAGE_HOSTS = ['nixos-ci-bare-002', 'gpu-server-001', 'mac-studio', undefined];
const PAGE_PRIORITIES: SessionPriority[] = ['urgent', 'high', 'normal', 'normal', 'low'];
const PAGE_QUESTIONS = [
  'Should the pinned file list stay visible when the diff is narrower than 640px?',
  'The migration drops two unused columns. Run it on the staging copy first, or go straight to production?',
  'Two specs disagree on the session label (API.md says `<display> · <title>`, the PRD says the title alone). Which one wins?',
];

/**
 * `count` waiting items in the server's order (positions 1..count), as varied
 * as the inbox gets: questions, ended turns, feedback requests and
 * permission gates, every priority, warm and cold caches, a few on fleet
 * servers.
 */
export function storyInboxPageItems(count: number, now: number = Date.now()): InboxItem[] {
  return Array.from({ length: count }, (_, index) => {
    const priority = PAGE_PRIORITIES[index % PAGE_PRIORITIES.length]!;
    const kinds = ['blocked_question', 'ended_turn', 'async_feedback', 'permission_gate'] as const;
    const kind = kinds[index % kinds.length]!;
    const host = PAGE_HOSTS[index % PAGE_HOSTS.length];
    const title = `${PAGE_TITLES[index % PAGE_TITLES.length]}${index >= PAGE_TITLES.length ? ` #${index + 1}` : ''}`;
    const waited = 2 + index * 3;
    const warm = index % 3 === 0;
    return {
      id: `sess-page-${index + 1}@${now - waited * 60_000}`,
      kind,
      session: {
        id: `sess-page-${index + 1}`,
        title,
        agent: index % 2 ? 'codex' : 'claude',
        status: kind === 'async_feedback' ? 'running' : 'paused',
        ...(host ? { host, label: `${title} (${host})` } : {}),
      },
      priority,
      effectivePriority: priority,
      position: index + 1,
      explanation: `${priority[0]!.toUpperCase()}${priority.slice(1)} priority${
        warm ? ' · cache warm, 4:40 left' : ''
      } · waiting ${waited} min`,
      enteredAt: new Date(now - waited * 60_000).toISOString(),
      ...(kind === 'blocked_question'
        ? { question: PAGE_QUESTIONS[index % PAGE_QUESTIONS.length]! }
        : {}),
      ...(warm
        ? {
            cacheWarmth: {
              state: 'warm',
              deadline: new Date(now + 280_000).toISOString(),
              confidence: 'exact',
            },
          }
        : {}),
      ...(index % 7 === 5 ? { server: 'hub-eu' } : {}),
    } as InboxItem;
  });
}

/** A `GET /api/v1/inbox` answer over `items`, generated now. */
export function storyInboxResponse(items: InboxItem[], now: number = Date.now()): InboxResponse {
  return {
    items: items.map((item, index) => ({ ...item, position: index + 1 })),
    generatedAt: new Date(now).toISOString(),
  };
}

export interface StandInInboxPageOptions {
  /** The items each read answers, in order (default: 24 varied items). */
  items?: InboxItem[];
  /** Each read answers the next list; the last one repeats (a refresh that changes the order). */
  reads?: InboxItem[][];
  /** The read fails with this message. */
  fail?: string;
  /** The read never answers (the loading state). */
  pending?: boolean;
  /** Navigation (the story's own router). */
  navigate?: InboxPageServices['navigate'];
  /** The sidebars' tree, the global search's source (a story passes the fixture home API). */
  sidebar: InboxPageServices['sidebar'];
  /** The changes sidebar's reads (default: the mock changes API). */
  changes?: ChangesApi;
  /** Whether the tab is hidden (tests). */
  isHidden?: () => boolean;
  now?: () => number;
}

/**
 * The inbox page's services over stand-in data, with no network: the reads
 * answer `items` (or the next of `reads`), opening an item records it.
 */
export function createStandInInboxPageServices(
  options: StandInInboxPageOptions,
): InboxPageServices & { readonly reads: number; readonly opened: InboxItem[] } {
  let reads = 0;
  const opened: InboxItem[] = [];
  const answers = options.reads ?? [options.items ?? storyInboxPageItems(24)];
  return {
    get reads() {
      return reads;
    },
    opened,
    readInbox: () => {
      reads += 1;
      if (options.pending) return new Promise<InboxResponse>(() => undefined);
      if (options.fail) return Promise.reject(new Error(options.fail));
      const items = answers[Math.min(reads - 1, answers.length - 1)] ?? [];
      return Promise.resolve(storyInboxResponse(items, options.now?.()));
    },
    openItem: item => void opened.push(item),
    approveBudget: () => Promise.reject(new Error('No budget approvals in the stories')),
    changes: options.changes ?? createMockChangesApi(),
    navigate: options.navigate ?? (() => undefined),
    sidebar: options.sidebar,
    ...(options.isHidden ? { isHidden: options.isHidden } : {}),
    ...(options.now ? { now: options.now } : {}),
  };
}
