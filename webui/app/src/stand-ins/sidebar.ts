/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The left sidebar's stand-in services (WTA-AREQ10/11): the home fixture's
 * tree, a history list with finished coding sessions and chats that the
 * search narrows, the plans the progress popup draws, and the dashboard
 * session cards' data (each fixture session's record with its recent events, a
 * live event stream that Stop and Cancel answer on, a change summary and share
 * links), so the cards the widened sidebar shows work. The home page's and
 * the task page's stories inject the same stand-in, so both pages show the
 * same sidebar; the tests use it too. Stateful: a conversation started over
 * the same fixture shows in the tree on its next read.
 */

import type { ExecutorSummaryService } from '../services/executor-summary';
import type { Session, SessionEvent, SessionPriority } from '@agent-harbor/rest-client';
import { emptyHistoryFacets } from '@agent-harbor/webui-shared/lib/history-completion';

import { createFixtureHomeApi } from './home';
import type { FleetPulseServices } from '../components/fleet-pulse/fleet-pulse-services';
import { createStandInFleetPulseServices, type StandInFleetOptions } from './fleet-pulse';
import { isFinished } from '../pages/home/home-tree';
import type { TreeSession } from '../pages/home/types';
import type { ChatHistorySessionItemDto } from '../pages/task-details/history-types';
import { createSessionListStore, type ListReadResult } from '../state/session-list-store';
import type {
  SidebarCardServices,
  SidebarUrlQuery,
  WorkspaceSidebarServices,
  WorkspaceTreeApi,
} from '../components/sidebar/workspace-sidebar-services';
import { campaignPlan, initiativePlan, planFromCounts } from '../components/sidebar/workspace-tree';

/** The history entries the stand-in's search finds: chats and an indexed coding session. */
export function standInHistoryItems(): ChatHistorySessionItemDto[] {
  const item = (
    id: string,
    sessionKind: 'coding' | 'chat',
    provider: string,
    title: string,
    updatedAt: string,
  ): ChatHistorySessionItemDto => ({
    id,
    sessionKind,
    provider,
    externalId: id,
    title,
    createdAt: updatedAt,
    updatedAt,
    turnCount: 12,
    encryptedAtRest: sessionKind === 'chat',
  });
  return [
    item(
      'chat-inbox-triage',
      'chat',
      'claude',
      'Triage rules for the inbox',
      '2026-11-17T16:40:00Z',
    ),
    item(
      'chat-keychain',
      'chat',
      'chatgpt',
      'macOS Keychain prompts in CI',
      '2026-11-16T09:12:00Z',
    ),
    item(
      'sess-archived-rename',
      'coding',
      'codex',
      'Rename the crates to ah-*',
      '2026-11-02T11:00:00Z',
    ),
  ];
}

/** The plan titles of the stand-in's sessions that work through one. */
const SESSION_PLANS: Record<string, string[]> = {
  'sess-ux-home': [
    'WHOME1: the route',
    'WHOME2: the tree',
    'WHOME3: full-screen mode',
    'WHOME4: the input',
    'WHOME5: Send to',
    'WHOME6: the changes sidebar',
    'WHOME7: polling',
    'WHOME8: e2e',
  ],
  'sess-ux-ledger': [
    'L1: the record',
    'L2: the store',
    'L3: the REST routes',
    'L4: the TUI view',
    'L5: the WebUI view',
    'L6: migration',
  ],
  'sess-inbox': [
    'M11: priorities',
    'M12: the badge',
    'M13: Next and Prev',
    'M14: snooze',
    'M15: feedback routing',
  ],
};

/** What the stand-in's running sessions were last seen doing (their cards' activity rows). */
const RECENT_EVENTS: Record<string, unknown[]> = {
  'sess-ux-home': [
    { type: 'thinking', thought: 'The sidebar reflows into the dashboard cards as it widens' },
    { type: 'tool_execution', tool_name: 'Read', tool_output: 'WorkspaceSidebar.tsx' },
    {
      type: 'file_edit',
      file_path: 'src/components/sidebar/WorkspaceSidebar.tsx',
      lines_added: 48,
      lines_removed: 12,
    },
  ],
  'sess-ux-changes': [
    { type: 'thinking', thought: 'Waiting for the operator to pick the diff layout' },
  ],
  'sess-ux-ledger': [
    { type: 'tool_execution', tool_name: 'Bash', tool_output: 'cargo test -p ah-ledger' },
    { type: 'thinking', thought: 'The AREQ ledger stores one record per requirement' },
  ],
};

/**
 * The REST record a fixture session's dashboard card draws: its repository,
 * branch, agent, start time and, while it runs, what it did last.
 */
export function standInSessionRecord(node: TreeSession, index = 0): Session {
  const created = new Date(Date.UTC(2026, 10, 18, 9, 0) - index * 7 * 60_000).toISOString();
  const branch = node.id.replace(/^sess-/, '');
  return {
    id: node.id,
    status: node.status as Session['status'],
    prompt: node.title,
    createdAt: created,
    updatedAt: created,
    vcs: { repo_url: 'https://github.com/agent-harbor/agent-harbor.git', branch },
    agent: { type: node.agent ?? 'claude', version: 'latest' },
    runtime: { type: 'local' },
    agentharborfsBranchId: `ahfs-${branch}`,
    awaiting_input: node.inbox > 0,
    ...(node.inbox > 0 ? { awaiting_input_source: 'request' } : {}),
    recent_events: isFinished(node.status)
      ? []
      : (RECENT_EVENTS[node.id] ?? [
          { type: 'thinking', thought: `Working on: ${node.title}` },
          { type: 'tool_execution', tool_name: 'Bash', tool_output: 'just test' },
        ]),
    links: {
      self: `/api/v1/sessions/${node.id}`,
      events: `/api/v1/sessions/${node.id}/events`,
      logs: `/api/v1/sessions/${node.id}/logs`,
    },
  } as unknown as Session;
}

/** The tree's reads with every session carrying its card's record. */
function withSessionRecords(tree: WorkspaceTreeApi): WorkspaceTreeApi {
  return {
    listConversations: () => tree.listConversations(),
    listInitiatives: () => tree.listInitiatives(),
    listSessions: async () =>
      (await tree.listSessions()).map((s, i) => ({
        ...s,
        record: s.record ?? standInSessionRecord(s, i),
      })),
  };
}

/**
 * The session cards' stand-in: an event stream per session that Stop and
 * Cancel answer on with the session's new status (as the server's SSE does),
 * a change summary for a finished session, and share links.
 */
export function createStandInCardServices(): SidebarCardServices & {
  /** The actions taken, for a test to read. */
  actions: { kind: 'stop' | 'cancel' | 'share'; id: string }[];
} {
  const listeners = new Map<string, Set<(event: SessionEvent) => void>>();
  const actions: { kind: 'stop' | 'cancel' | 'share'; id: string }[] = [];
  const emit = (id: string, status: string) =>
    listeners.get(id)?.forEach(listener => listener({ type: 'status', status } as SessionEvent));
  return {
    actions,
    events: (id, listener) => {
      const set = listeners.get(id) ?? new Set();
      set.add(listener);
      listeners.set(id, set);
      return () => set.delete(listener);
    },
    diffSession: async () => ({ filesChanged: 3, linesAdded: 42, linesRemoved: 18 }) as never,
    createShare: async request => {
      actions.push({ kind: 'share', id: request.identifier });
      return { url: `agent-harbor://fs/${request.identifier}?ttl=${request.ttl}` } as never;
    },
    stop: async id => {
      actions.push({ kind: 'stop', id });
      emit(id, 'stopped');
    },
    cancel: async id => {
      actions.push({ kind: 'cancel', id });
      emit(id, 'cancelled');
    },
  };
}

export interface StandInSidebarOptions {
  /** The tree's reads; default: a fresh home fixture. */
  tree?: WorkspaceTreeApi;
  navigate?: (path: string) => void;
  /** The history search's answer for `params`; default: `standInHistoryItems()` narrowed by `q`. */
  readHistory?: (
    params: Record<string, string>,
  ) => Promise<ListReadResult<ChatHistorySessionItemDto>>;
  pollMs?: number;
  mocked?: () => string[];
  /** The page URL's `?q=` (a test's signal); absent: none. */
  urlQuery?: SidebarUrlQuery;
  /** The session cards' reads and actions; default: `createStandInCardServices()`. */
  cards?: SidebarCardServices;
  /**
   * The inbox priority of each waiting session (the inbox's effective
   * priority), which orders the Active branches; absent: none, and a session
   * whose badge counts waiting requests is taken at `normal`.
   */
  inboxPriorities?: Readonly<Record<string, SessionPriority>>;
  /** The clock pacing the branches' re-sorting; default `Date.now`. */
  now?: () => number;
  /**
   * The fleet pulse's stand-in (`stand-ins/fleet-pulse.ts`): its options,
   * or `false` for a row with the + New button alone. Default: the
   * `onTarget` scenario.
   */
  fleet?: StandInFleetOptions | false;
  /** Fleet pulse services to use as they are (the simulated fleet of `fleet-sim.ts`). */
  fleetServices?: FleetPulseServices;
  /** The shell's executor-summary service, which the fleet pulse's executor count then reads. */
  executors?: ExecutorSummaryService;
}

export function createStandInWorkspaceSidebarServices(
  options: StandInSidebarOptions = {},
): WorkspaceSidebarServices {
  const items = standInHistoryItems();
  const readHistory =
    options.readHistory ??
    (async (params: Record<string, string>) => {
      const q = params['q']?.toLowerCase();
      const kinds = params['kind']?.split(',');
      return {
        ok: true as const,
        items: items.filter(
          i =>
            (!q || i.title.toLowerCase().includes(q)) && (!kinds || kinds.includes(i.sessionKind)),
        ),
      };
    });
  return {
    tree: withSessionRecords(options.tree ?? createFixtureHomeApi()),
    history: {
      list: createSessionListStore(readHistory),
      facets: async () => emptyHistoryFacets(),
    },
    milestones: async target => {
      switch (target.kind) {
        case 'session': {
          const progress = target.session.progress ?? { completed: 0, total: 0 };
          const titles = SESSION_PLANS[target.session.id];
          const plan = planFromCounts({
            ...progress,
            running: target.session.status === 'running',
          });
          return titles
            ? {
                ...plan,
                milestones: plan.milestones.map((m, i) => ({ ...m, title: titles[i] ?? m.title })),
              }
            : plan;
        }
        case 'campaign':
          return campaignPlan(target.campaign);
        case 'initiative':
          return initiativePlan(target.initiative);
      }
    },
    cards: options.cards ?? createStandInCardServices(),
    navigate: options.navigate ?? (() => undefined),
    ...(options.fleetServices
      ? { fleet: options.fleetServices }
      : options.fleet === false
        ? {}
        : {
            fleet: createStandInFleetPulseServices({
              ...(options.navigate ? { navigate: options.navigate } : {}),
              ...(options.executors ? { executors: options.executors } : {}),
              ...options.fleet,
            }),
          }),
    pollMs: options.pollMs ?? 0,
    ...(options.inboxPriorities
      ? { inboxPriority: (id: string) => options.inboxPriorities![id] }
      : {}),
    ...(options.now ? { now: options.now } : {}),
    ...(options.mocked ? { mocked: options.mocked } : {}),
    ...(options.urlQuery ? { urlQuery: options.urlQuery } : {}),
  };
}
