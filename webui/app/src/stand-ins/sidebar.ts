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
import type {
  Session,
  SessionEvent,
  SessionLifecycleEvent,
  SessionLifecycleHandlers,
  SessionPriority,
  SessionStatus,
} from '@agent-harbor/rest-client';
import { emptyHistoryFacets } from '@agent-harbor/webui-shared/lib/history-completion';

import { createFixtureHomeApi } from './home';
import {
  createSessionLifecycleFeed,
  type SessionLifecycleFeed,
} from '../lib/session-lifecycle-feed';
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

/** The tree's reads with every session carrying its card's record, and one session's read. */
function withSessionRecords(tree: WorkspaceTreeApi): WorkspaceTreeApi {
  const listSessions = async () =>
    (await tree.listSessions()).map((s, i) => ({
      ...s,
      record: s.record ?? standInSessionRecord(s, i),
    }));
  return {
    listConversations: () => tree.listConversations(),
    listInitiatives: () => tree.listInitiatives(),
    listSessions,
    getSession: async id => {
      const found = (await listSessions()).find(s => s.id === id);
      if (!found) throw Object.assign(new Error(`No session ${id}.`), { status: 404 });
      return found;
    },
  };
}

/**
 * The session-lifecycle feed's stand-in (OBS-M16): the production feed
 * (`lib/session-lifecycle-feed.ts`) over a connection the stand-in answers,
 * with no network, and the tree it changes. A story or a test starts a
 * session, changes its status, ends or removes it, and the frames reach the
 * sidebar as the server's would; `available(false)` answers every connection
 * 501 (a server with no journal), so the sidebar falls back to its slow poll.
 */
export interface StandInLifecycle {
  feed: SessionLifecycleFeed;
  /** The tree with the sessions the stand-in started, changed and removed. */
  tree: WorkspaceTreeApi;
  /** A new session: it is in the tree's next read, and `session_created` is sent. */
  start(session: TreeSession): void;
  /** A status change (`session_completed` for a finished status). */
  setStatus(id: string, status: SessionStatus): void;
  /** The session is deleted (`session_removed`). */
  remove(id: string): void;
  /**
   * The session was renamed to `display` (`<host>:<name>`): a
   * `session_status_changed` frame with its status unchanged and the new
   * handle, as the server publishes a rename (SH-AREQ8). The tree's reads
   * keep the old handle, so a row that shows the new name took it from the
   * frame.
   */
  rename(id: string, display: string): void;
  /** The server asks the followers to rebuild (`resync`). */
  resync(): void;
  /** Whether the server serves the feed (false: 501); `false` also drops an open stream. */
  available(up: boolean): void;
  /** How many connections the feed opened. */
  connections(): number;
}

export function createStandInLifecycle(base: WorkspaceTreeApi): StandInLifecycle {
  const started: TreeSession[] = [];
  const statuses = new Map<string, SessionStatus>();
  const removed = new Set<string>();
  let seq = 0;
  let serving = true;
  let opened = 0;
  let current: SessionLifecycleHandlers | undefined;
  const cursor = () => `stand-in-${seq}`;
  const later = (run: () => void) => void Promise.resolve().then(run);

  const tree: WorkspaceTreeApi = {
    listConversations: () => base.listConversations(),
    listInitiatives: () => base.listInitiatives(),
    listSessions: async () =>
      [...(await base.listSessions()), ...started]
        .filter(s => !removed.has(s.id))
        .map(s => {
          const status = statuses.get(s.id);
          return status ? { ...s, status } : s;
        }),
  };

  const send = (event: Omit<SessionLifecycleEvent, 'at' | 'originFrontEnd'>) => {
    seq++;
    const frame: SessionLifecycleEvent = {
      ...event,
      originFrontEnd: 'webui',
      at: new Date().toISOString(),
    };
    const id = cursor();
    const handlers = current;
    if (handlers) later(() => handlers === current && handlers.onLifecycle(frame, id));
  };

  const feed = createSessionLifecycleFeed({
    connect: (handlers, options) => {
      opened++;
      current = handlers;
      later(() => {
        if (handlers !== current) return;
        if (!serving) {
          current = undefined;
          handlers.onError({ kind: 'unavailable', status: 501 });
        } else if (options.after === cursor()) {
          handlers.onCaughtUp?.({ cursor: cursor(), replayed: 0 });
        } else {
          handlers.onResync({
            cursor: cursor(),
            reason: options.after ? 'cursor_expired' : 'no_cursor',
          });
        }
      });
      return {
        close: () => {
          if (current === handlers) current = undefined;
        },
        cursor: cursor,
      };
    },
  });

  return {
    feed,
    tree,
    start(session) {
      started.push(session);
      send({
        kind: 'session_created',
        sessionId: session.id,
        status: session.status as SessionStatus,
      });
    },
    setStatus(id, status) {
      const previousStatus = statuses.get(id);
      statuses.set(id, status);
      send({
        kind: isFinished(status) ? 'session_completed' : 'session_status_changed',
        sessionId: id,
        status,
        ...(previousStatus ? { previousStatus } : {}),
        updatedAt: new Date().toISOString(),
      });
    },
    remove(id) {
      removed.add(id);
      send({ kind: 'session_removed', sessionId: id, status: statuses.get(id) ?? 'completed' });
    },
    rename(id, display) {
      const status =
        statuses.get(id) ?? (started.find(s => s.id === id)?.status as SessionStatus | undefined);
      if (!status) return;
      const colon = display.indexOf(':');
      send({
        kind: 'session_status_changed',
        sessionId: id,
        status,
        previousStatus: status,
        handle: {
          scope: 'host',
          qualifier: display.slice(0, colon),
          name: display.slice(colon + 1),
          display,
        },
      });
    },
    resync() {
      const handlers = current;
      if (handlers) later(() => handlers.onResync({ cursor: cursor(), reason: 'lagged' }));
    },
    available(up) {
      serving = up;
      const handlers = current;
      if (!up && handlers) {
        current = undefined;
        later(() => handlers.onError({ kind: 'closed' }));
      }
    },
    connections: () => opened,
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
  /** The slow poll's delay (0: read once on show); default 0. */
  pollMs?: number;
  /**
   * The session-lifecycle feed's stand-in; default: one over `tree`, serving.
   * `false`: no feed, the sessions are read with the other lists.
   */
  lifecycle?: StandInLifecycle | false;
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
  const base = options.tree ?? createFixtureHomeApi();
  const lifecycle =
    options.lifecycle === false ? undefined : (options.lifecycle ?? createStandInLifecycle(base));
  return {
    tree: withSessionRecords(lifecycle ? lifecycle.tree : base),
    ...(lifecycle ? { lifecycle: lifecycle.feed } : {}),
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
    ...(options.urlQuery ? { urlQuery: options.urlQuery } : {}),
  };
}
