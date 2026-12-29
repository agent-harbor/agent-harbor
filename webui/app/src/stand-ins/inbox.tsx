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

import { inboxSearchMatcher } from '@agent-harbor/webui-shared/viewmodel/inbox-search';
import { createSignal, onCleanup, onMount, type JSX } from 'solid-js';
import type {
  ApprovalRequest,
  DomainApproval,
  FeedbackResponseItem,
  InboxItem,
  InboxResponse,
  LoginRequest,
  SessionEvent,
  SessionPriority,
  SudoApproval,
} from '@agent-harbor/rest-client';

import {
  InboxContext,
  listenForInboxKeys,
  type InboxContextValue,
  type InboxReadStatus,
} from '../contexts/InboxContext';
import type { InboxDegradedServer } from '@agent-harbor/webui-shared/viewmodel/inbox-vm';
import type { ChangesApi } from '../components/changes-sidebar/changes-api';
import type { InboxPageServices } from '../pages/inbox/services';
import type { InboxAgentQuestion, InboxCardServices } from '../pages/inbox/card-services';
import {
  passedOnQuestionExample,
  reframedQuestionExamples,
  relatedOptionsExample,
} from '../stories/fixtures/feedback';
import { mockSession } from '../stories/fixtures/task-details';
import { createMockChangesApi, createMockFixture } from './changes';
import { createRecordedTerminalSocket } from './task-details';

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
  const [search, setSearch] = createSignal('');
  const itemFor = (sessionId: string) =>
    items().find(item => item.session?.id === sessionId) ?? null;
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
          item.session?.id === sessionId
            ? { ...item, priority, effectivePriority: priority }
            : item,
        ),
      );
      return priority;
    },
    refresh: () => undefined,
    budgetItemFor: sessionId =>
      items().find(
        item =>
          item.kind === 'budget_approval_required' &&
          (item.session?.id === sessionId || item.budget?.pausedSessions.includes(sessionId)),
      ) ?? null,
    approveBudget: () => Promise.reject(new Error('No budget approvals in the stories')),
    readStatus: () => options.readStatus ?? { state: 'current' },
    loaded: () => options.loaded ?? true,
    localNow: () => Date.now(),
    // The search narrows the list as the app's does (WINBOX-REQ4); the
    // stand-in's Prev / Next walk every item.
    search,
    searchActive: () => inboxSearchMatcher(search()) !== null,
    setSearch,
    openSearch: setSearch,
    clearSearch: () => setSearch(''),
    matching: () => {
      const matcher = inboxSearchMatcher(search());
      return matcher ? items().filter(matcher) : items();
    },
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
// The inbox page (WINBOX-REQ1)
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

/**
 * An unreviewed rough note's item (specs/Inbox-Prioritization.md § Inbox
 * Items, `unreviewed_note`): no session, at the default `low`, named by its
 * note. `excerpt` null is a note whose transcription failed.
 */
export function storyNoteItem(
  noteId: string,
  excerpt: string | null,
  now: number = Date.now(),
  waitedMinutes = 120,
): InboxItem {
  const captured = new Date(now - waitedMinutes * 60_000).toISOString();
  const name = excerpt === null ? "Note · couldn't transcribe" : `Note · ${excerpt}`;
  return {
    id: `note:${noteId}`,
    kind: 'unreviewed_note',
    priority: 'low',
    effectivePriority: 'low',
    position: 1,
    explanation: `${name} · waiting ${Math.floor(waitedMinutes / 60)} hours`,
    enteredAt: captured,
    note: { id: noteId, capturedAt: captured, surface: 'phone-app', excerpt },
  };
}

/** A `GET /api/v1/inbox` answer over `items`, generated now. */
export function storyInboxResponse(items: InboxItem[], now: number = Date.now()): InboxResponse {
  return {
    items: items.map((item, index) => ({ ...item, position: index + 1 })),
    generatedAt: new Date(now).toISOString(),
  };
}

// -----------------------------------------------------------------------------
// A Manager-active inbox (WINBOX-REQ2): mostly reframed questions and
// approvals, a few ended turns, a security approval, an interactive command.
// -----------------------------------------------------------------------------

const MANAGER_NOTE_AT = '2026-12-03T10:00:00Z';

const disposition = (
  kind: 'reframed' | 'passed_on' | 'proposed',
  reason: string,
  reframedRequestId?: string,
): NonNullable<InboxItem['managerDisposition']> => ({
  kind,
  at: MANAGER_NOTE_AT,
  forkSessionId: 'mgr-1-fork',
  reason,
  specRefs: ['specs/Auth.md#token-storage'],
  sources: [],
  ...(reframedRequestId ? { reframedRequestId } : {}),
});

/** A base item; `position` is set by {@link storyInboxResponse}. */
function managerItem(
  index: number,
  kind: InboxItem['kind'],
  title: string,
  now: number,
  extra: Partial<InboxItem> = {},
): InboxItem {
  const waited = 1 + index * 2;
  const priority: SessionPriority = index < 2 ? 'high' : 'normal';
  return {
    id: `sess-mgr-${index + 1}@${now - waited * 60_000}`,
    kind,
    session: {
      id: `sess-mgr-${index + 1}`,
      title,
      agent: index % 2 ? 'codex' : 'claude',
      status: kind === 'async_feedback' ? 'running' : 'paused',
    },
    priority,
    effectivePriority: priority,
    position: index + 1,
    explanation: `${priority === 'high' ? 'High' : 'Normal'} priority · waiting ${waited} min`,
    enteredAt: new Date(now - waited * 60_000).toISOString(),
    ...extra,
  } as InboxItem;
}

/** The kinds the Manager-active inbox holds, in its order (one item per row). */
export const MANAGER_INBOX_KINDS = [
  'reframed-question',
  'areq-approval',
  'reframed-matrix',
  'approval-request',
  'passed-on-question',
  'security-sudo',
  'blocked-question',
  'interactive-command',
  'ended-turn',
  'security-egress',
  'areq-approval-2',
  'async-feedback',
  'permission-gate',
  'budget',
  'login',
  'ended-turn-2',
] as const;

/**
 * A Manager-active inbox in the server's order: reframed questions and
 * approvals first, a few ended turns, a security approval and an
 * interactive command among them (WINBOX-REQ2).
 */
export function managerActiveInboxItems(now: number = Date.now()): InboxItem[] {
  const items: InboxItem[] = [
    managerItem(0, 'blocked_question', 'Refresh tokens for the OAuth2 flow', now, {
      question: 'Should I store the refresh tokens in Postgres or in Redis?',
      managerDisposition: disposition(
        'reframed',
        "The specs settle access tokens but not refresh tokens; asked in the specs' terms.",
        'fb-reframed-token-store',
      ),
    }),
    managerItem(1, 'areq_approval', 'Manager: plan for stuck-plan escalation', now, {
      areq: {
        key: 'proposal:operator-notified-on-stuck-plans',
        title: 'A plan waiting on an approval is raised to the operator',
      },
      managerDisposition: disposition(
        'proposed',
        'Three plans have waited on approvals for over three days.',
      ),
    }),
    managerItem(2, 'async_feedback', 'Retry budget for the scheduler', now, {
      question: 'Where does the retry budget apply?',
      managerDisposition: disposition(
        'reframed',
        'Two options require choices in the other question: asked as a matrix.',
        'fb-related-matrix',
      ),
    }),
    managerItem(3, 'approval_request', 'Vendor enquiry for the hardware order', now, {
      question: 'Send an enquiry to the counterparty',
    }),
    managerItem(4, 'blocked_question', 'Dev server port', now, {
      question: 'The dev server on 3000 is taken by something else here. Which port should I use?',
      managerDisposition: disposition(
        'passed_on',
        'This is about your machine, not the specs: left to you, with a draft.',
      ),
    }),
    managerItem(5, 'security_approval', 'Install the build toolchain', now, {
      security: { gate: 'sudo', requestId: 41, summary: 'apt-get install -y build-essential' },
    }),
    managerItem(6, 'blocked_question', 'Migration order on staging', now, {
      question:
        'The migration drops two unused columns. Run it on the staging copy first, or go straight to production?',
    }),
    managerItem(7, 'interactive_command', 'Scaffold the web package', now, {
      command: {
        id: 'cmd-456',
        commandLine: 'npm init',
        classification: 'interactive',
        reason: 'npm asks for the package name and licence; these are yours to choose.',
        lastOutput: ['package name: (web) '],
        pty: 'sess-mgr-8/pty',
      },
    }),
    managerItem(8, 'ended_turn', 'Spec audit of the REST service', now),
    managerItem(9, 'security_approval', 'Fetch the crate index', now, {
      security: { gate: 'egress', requestId: 7, summary: 'index.crates.io:443' },
    }),
    managerItem(10, 'areq_approval', 'Manager: changes sidebar scope', now, {
      areq: {
        key: 'proposal:changes-sidebar-follows-scope',
        title: 'The changes sidebar follows the page scope',
      },
    }),
    managerItem(11, 'async_feedback', 'Token rotation window', now, {
      question: 'How long may a rotated refresh token still be accepted?',
    }),
    managerItem(12, 'permission_gate', 'Rewrite the git history of the branch', now, {
      question: 'Allow `git push --force-with-lease origin ux-inbox`?',
    }),
    managerItem(13, 'budget_approval_required', 'Fleet pulse: idle hosts', now, {
      question: 'The session reached its $5.00 cap.',
    }),
    managerItem(14, 'login_request', 'Publish the release notes', now),
    managerItem(15, 'ended_turn', 'Terminal predictive echo', now),
  ];
  return items.map((item, index) => ({ ...item, position: index + 1 }));
}

const LAST_MESSAGES: Record<string, string> = {
  'sess-mgr-9': [
    'I read specs/REST-Service/API.md against the routes in ah-rest-server.',
    '',
    'Three findings:',
    '1. § Inbox lists five kinds; the server sends seven (approval_request and budget_approval_required are missing).',
    '2. `GET /api/v1/changes/needs-you` is documented without its `scope` parameter.',
    "3. The session watch stream's `changed` frame is not in the event table.",
    '',
    'I fixed none of them yet. Shall I update the spec, or file issues for each?',
    'The first one also needs the CLI page (specs/CLI/inbox.md) updated.',
    'I can do both in one commit.',
  ].join('\n'),
  'sess-mgr-16': 'The echo predictor now ships behind `ui.predictiveEcho`. Tests pass. What next?',
};

/** A recorded terminal waiting at `npm init`'s prompt (no live socket). */
function npmInitFrames() {
  const text = [
    'This utility will walk you through creating a package.json file.\r\n',
    'Press ^C at any time to quit.\r\n',
    'package name: (web) ',
  ].join('');
  return [
    { type: 'terminal_resize' as const, cols: 80, rows: 12, timestamp: 0 },
    {
      type: 'terminal' as const,
      encoding: 'base64' as const,
      data: btoa(text),
      timestamp: 1,
    },
  ];
}

const sudoApproval = (sessionId: string, id: number): SudoApproval => ({
  id,
  sessionId,
  requester: { uid: 1000, gid: 1000 },
  command: 'apt-get install -y build-essential',
  reason: 'The C toolchain is needed to build the native module.',
  cwd: '/workspace/web',
  runAs: 'root',
  armed: false,
});

const domainApproval = (sessionId: string, id: number): DomainApproval =>
  ({
    id,
    sessionId,
    requester: { uid: 1000, gid: 1000 },
    host: 'index.crates.io',
    reason: 'cargo fetch needs the crate index.',
    cwd: '/workspace',
  }) as DomainApproval;

const approvalRequest = (sessionId: string): ApprovalRequest =>
  ({
    id: `apr-${sessionId}`,
    status: 'pending',
    category: 'publication.approve',
    step: {
      kind: 'message',
      summary: 'Send an enquiry to the counterparty',
      counterparty: 'sales@vendor.example',
      text: 'Hello, are the 12 units still available at the listed price?',
      details: [{ label: 'reference', value: 'PO-2291' }],
      amountMinor: 0,
      currency: 'USD',
    },
    evidence: [
      {
        kind: 'thread',
        label: 'Listing page',
        reference: 'https://vendor.example/item/1',
        excerpt: 'Listed as in stock',
      },
    ],
    requestedBy: `agent:${sessionId}`,
    sessionId,
    createdAt: new Date(Date.now() - 6 * 60_000).toISOString(),
    expiresAt: new Date(Date.now() + 60 * 60_000).toISOString(),
    audit: [],
    links: {
      self: `/api/v1/approval-requests/apr-${sessionId}`,
      decision: `/api/v1/approval-requests/apr-${sessionId}/decision`,
      withdraw: `/api/v1/approval-requests/apr-${sessionId}/withdraw`,
    },
  }) as ApprovalRequest;

const loginRequest = (sessionId: string): LoginRequest => ({
  id: `login-${sessionId}`,
  provider: 'github.com',
  status: 'pending',
  sessionId,
  profilePath: '/profiles/release-bot',
  createdAt: new Date(Date.now() - 8 * 60_000).toISOString(),
  expiresAt: new Date(Date.now() + 52 * 60_000).toISOString(),
  links: {
    self: `/api/v1/login-requests/login-${sessionId}`,
    transition: `/api/v1/login-requests/login-${sessionId}/transition`,
  },
});

/** What the stand-in card services were asked to do (tests read it). */
export interface StandInCardCalls {
  answers: { sessionId: string; request: string; answer: unknown }[];
  feedback: { sessionId: string; feedbackId: string; response: unknown }[];
  replies: { sessionId: string; text: string }[];
  withdrawn: string[];
  commands: { sessionId: string; action: 'interrupt' | 'kill' | 'hand-back' }[];
  /** Sessions whose events a peek read. */
  peeks: string[];
}

/**
 * The cards' reads and calls over stand-in data, no network
 * (WINBOX-REQ2/3): the task page's own fixtures for each kind.
 * `failAnswers`: every answer fails with this message.
 */
export function createStandInInboxCardServices(
  options: { failAnswers?: string } = {},
): InboxCardServices & { calls: StandInCardCalls } {
  const calls: StandInCardCalls = {
    answers: [],
    feedback: [],
    replies: [],
    withdrawn: [],
    commands: [],
    peeks: [],
  };
  const fail = () =>
    options.failAnswers ? Promise.reject(new Error(options.failAnswers)) : Promise.resolve();
  const changes = createMockFixture();
  return {
    calls,
    questionFor: async item => {
      if (!item.question) return undefined;
      const question: InboxAgentQuestion = {
        request: item.requestId ?? `req-${item.session.id}`,
        kind: item.kind === 'permission_gate' ? 'confirmation' : 'free_form',
        prompt: item.question,
        timestamp: item.enteredAt,
      };
      if (item.session.id === 'sess-mgr-7') {
        question.kind = 'single_choice';
        question.options = [
          {
            id: 'staging',
            label: 'Staging copy first',
            description: 'Adds a day; catches data the columns still hold.',
          },
          {
            id: 'production',
            label: 'Straight to production',
            description: 'The columns have been unused since September.',
          },
        ];
      }
      return question;
    },
    answerQuestion: async (item, request, answer) => {
      await fail();
      calls.answers.push({ sessionId: item.session.id, request, answer });
    },
    feedbackFor: async item => {
      const sessionId = item.session.id;
      let found: FeedbackResponseItem | undefined;
      if (item.managerDisposition?.reframedRequestId === 'fb-reframed-token-store') {
        found = reframedQuestionExamples(sessionId)[1];
      } else if (item.managerDisposition?.reframedRequestId === 'fb-related-matrix') {
        found = relatedOptionsExample('matrix', sessionId);
      } else if (item.managerDisposition?.kind === 'passed_on') {
        found = passedOnQuestionExample(sessionId);
      } else if (item.question) {
        found = {
          id: `fb-${sessionId}`,
          taskId: `task-${sessionId}`,
          sessionId,
          type: 'question',
          question: item.question,
          status: 'pending',
          createdAt: item.enteredAt,
          updatedAt: item.enteredAt,
          links: { self: '', respond: '' },
        } as FeedbackResponseItem;
      }
      return found;
    },
    respondToFeedback: async (item, feedbackId, response) => {
      await fail();
      calls.feedback.push({ sessionId: item.session.id, feedbackId, response });
    },
    withdrawAnswer: async item => void calls.withdrawn.push(item.session.id),
    lastMessage: async item => LAST_MESSAGES[item.session.id],
    reply: async (item, text) => {
      await fail();
      calls.replies.push({ sessionId: item.session.id, text });
    },
    approvalRequestsFor: async item => [approvalRequest(item.session.id)],
    decideApprovalRequest: async () => undefined,
    loginRequestsFor: async item => [loginRequest(item.session.id)],
    sudoApprovalsFor: async item => [sudoApproval(item.session.id, item.security?.requestId ?? 1)],
    resolveSudoApproval: async () => true,
    domainApprovalsFor: async item => [
      domainApproval(item.session.id, item.security?.requestId ?? 1),
    ],
    resolveDomainApproval: async () => true,
    areqFor: async item => changes.areqs.find(areq => areq.key === item.areq?.key),
    commandTerminal: item =>
      item.command
        ? {
            wsUrl: `ws://stand-in/${item.command.pty}`,
            createSocket: () => createRecordedTerminalSocket(npmInitFrames()),
          }
        : undefined,
    interruptCommand: async item =>
      void calls.commands.push({ sessionId: item.session.id, action: 'interrupt' }),
    killCommand: async item =>
      void calls.commands.push({ sessionId: item.session.id, action: 'kill' }),
    handBackCommand: async item =>
      void calls.commands.push({ sessionId: item.session.id, action: 'hand-back' }),
    // The peek's feed is the recorded events alone: no live stream in a story.
    subscribeToSessionEvents: () => () => undefined,
    sessionEvents: async sessionId => {
      calls.peeks.push(sessionId);
      return ((mockSession as { recent_events?: SessionEvent[] }).recent_events ?? []).slice(-40);
    },
  };
}

export interface StandInInboxPageOptions {
  /** The items each read answers, in order (default: the Manager-active inbox). */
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
  /** The cards' services (default: the stand-in ones); `null`: summary cards only. */
  cards?: InboxCardServices | null;
  /** The viewer's storage (default: none, nothing remembered). */
  storage?: InboxPageServices['storage'];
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
  const answers = options.reads ?? [options.items ?? managerActiveInboxItems()];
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
    ...(options.cards !== null ? { cards: options.cards ?? createStandInInboxCardServices() } : {}),
    ...(options.storage ? { storage: options.storage } : {}),
    ...(options.isHidden ? { isHidden: options.isHidden } : {}),
    ...(options.now ? { now: options.now } : {}),
  };
}
