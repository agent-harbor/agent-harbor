/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Fake task details page services over fixtures (specs/WebUI-Testing-
 * Architecture.md, WTA-AREQ5 and WTA-AREQ8). Storybook page stories and tests
 * render the production `TaskDetailsPageView` through
 * `createTaskDetailsPageVM(createMockTaskDetailsServices(fixture))`: "StoryBook
 * is supposed to mock only services used by the ViewModels" (operator,
 * 2026-11-05), and this module is that mock, the only one.
 *
 * Three rules keep it honest:
 *  - every read the fixture answers returns the same shape the server does;
 *  - a call the fixture does not answer REJECTS with a message naming the call,
 *    so a page that starts reading something new fails loudly instead of
 *    showing an empty panel;
 *  - nothing touches the network, the browser storage or the router.
 *
 * The session event stream replays the fixture's events once, asynchronously,
 * to each subscriber, as the SSE manager would deliver them.
 */

import type {
  AgentHarborFsBranchDiffResponse,
  ContextBreakdown,
  MilestoneProgressResponse,
  Session,
  SessionEvent,
  SessionTimelineResponse,
  SessionUsageSummary,
  TaskSessionsResponse,
} from '@agent-harbor/rest-client';
import { ApiClientError } from '@agent-harbor/rest-client';
import type { StatusChipsServices } from '@agent-harbor/webui-shared/viewmodel/status-chips-vm';
import { emptyHistoryFacets } from '@agent-harbor/webui-shared/lib/history-completion';

import { createSessionListStore } from '../../state/session-list-store';
import { createSessionLinkDirectoryStore } from '../../state/session-link-directory-store';
import type { ChatHistorySessionItemDto } from '../../pages/task-details/history-types';
import type { CenterView } from '../../viewmodel/center-view-vm';
import type { PlatformCapabilities } from '../../contexts/PlatformContext';
import type {
  SessionEvents,
  TaskDetailsApi,
  TaskDetailsServices,
} from '../../pages/task-details/services';
import {
  mockBranchMaintenanceStatus,
  mockEvents,
  mockFileDiffs,
  mockSession,
  mockStartingPointImageGcStatus,
  mockTaskList,
} from '../fixtures/task-details';

/** Everything a story varies: the task, its sessions, its events and its neighbours. */
export interface TaskDetailsFixture {
  /** The route's id (a task or a session). */
  taskId: string;
  /** The session the page focuses. */
  session: Session;
  /** The task's session graph. */
  sessions: TaskSessionsResponse;
  /** Events replayed to every subscriber, in order. */
  events: SessionEvent[];
  /** The unified diff of each modified file, by path. */
  fileDiffs: Record<string, string>;
  /** The left sidebar's other sessions. */
  sidebar: ChatHistorySessionItemDto[];
  /** Which centre view opens. */
  centerView: CenterView;
  /** Capabilities of the deployment. */
  capabilities: PlatformCapabilities;
  /**
   * The `summary` frames of the session's usage-summary stream, delivered once in order
   * on connect; none (the default) is a session with no usage source, which shows no chip.
   */
  usageSummaries?: SessionUsageSummary[];
  /** The answer of the context popup's ask; none (the default) refuses it as `not available`. */
  contextBreakdown?: ContextBreakdown;
  /** The stored `show_real_cost` preference; unset reads as on. */
  showRealCost?: boolean;
  /** The recorded timeline (the activity strip under the top bar); none draws no strip. */
  timeline?: SessionTimelineResponse;
  /** The task's milestone plan (the breadcrumb's "2/5" progress); none hides it. */
  milestones?: MilestoneProgressResponse;
  /** The terminal's text as the recording replays it (the Terminal view's .txt download). */
  terminalLines?: string[];
}

const MIN_MS = 60_000;

/**
 * A recorded timeline over the last 95 minutes: a start, a commit, a question
 * the operator answered after a wait, a snapshot moment (a branch point), a
 * compaction, a sub-agent and a turn end. Relative to now so the running
 * session's strip reaches the present.
 */
export function recentTimeline(
  sessionId: string,
  nowMs: number = Date.now(),
): SessionTimelineResponse {
  const at = (minutesAgo: number) => nowMs - minutesAgo * MIN_MS;
  const moment = (
    id: string,
    minutesAgo: number,
    label: string,
    extra: Partial<SessionTimelineResponse['moments'][number]> = {},
  ): SessionTimelineResponse['moments'][number] => ({
    id,
    ts: at(minutesAgo),
    label,
    kind: 'event',
    type: 'event',
    ...extra,
  });
  return {
    sessionId,
    durationSec: 95 * 60,
    currentTime: 95 * 60,
    moments: [
      moment('m-start', 95, 'Session started', { fsSnapshotId: 'snap-start' }),
      moment('m-commit-1', 78, 'Orchestration commit', {
        description: 'Commit 3f9a2c1: OAuth2 client scaffolding',
      }),
      moment('m-question', 64, 'Orchestration agent_question', {
        description: 'Which token store should refresh tokens use?',
      }),
      moment('m-resumed', 52, 'Orchestration session_resumed'),
      moment('m-before-refresh', 41, 'Before the refresh-token rewrite', {
        fsSnapshotId: 'snap-41',
      }),
      moment('m-compaction', 30, 'Orchestration compaction'),
      moment('m-sub-agent', 22, 'Orchestration sub_agent_started', {
        description: 'security reviewer',
      }),
      moment('m-commit-2', 12, 'Orchestration commit', {
        description: 'Commit 9b07d4e: refresh tokens with rotation',
      }),
      moment('m-tests', 5, 'Tests pass', { fsSnapshotId: 'snap-5' }),
    ],
    fsSnapshots: [],
  };
}

/** The OAuth2 task's plan: two of five milestones done, the third under way. */
export const oauth2Milestones: MilestoneProgressResponse = {
  taskId: 'task-oauth2',
  pendingFeedback: [],
  files: [
    {
      path: 'specs/OAuth2.milestones.org',
      title: 'OAuth2 authentication',
      status: 'in_progress',
      currentMilestone: 'M2',
      milestones: [
        {
          id: 'M0',
          title: 'Environment setup',
          status: 'completed',
          deliverables: { done: 3, total: 3 },
          verifications: { passing: 2, failing: 0, pending: 0 },
        },
        {
          id: 'M1',
          title: 'OAuth2 client and token exchange',
          status: 'completed',
          deliverables: { done: 4, total: 4 },
          verifications: { passing: 5, failing: 0, pending: 0 },
        },
        {
          id: 'M2',
          title: 'Refresh tokens with rotation',
          status: 'in_progress',
          deliverables: { done: 2, total: 5 },
          verifications: { passing: 3, failing: 1, pending: 2 },
        },
        {
          id: 'M3',
          title: 'Session revocation',
          status: 'planned',
          deliverables: { done: 0, total: 3 },
          verifications: { passing: 0, failing: 0, pending: 3 },
        },
        {
          id: 'M4',
          title: 'Security review',
          status: 'planned',
          deliverables: { done: 0, total: 2 },
          verifications: { passing: 0, failing: 0, pending: 1 },
        },
      ],
      summary: {
        totalMilestones: 5,
        completedMilestones: 2,
        progressPercent: 40,
        currentMilestoneTitle: 'Refresh tokens with rotation',
      },
    },
  ],
};

const terminalTranscript = [
  '$ claude --continue',
  '╭─ Claude Code ─────────────────────────────────╮',
  '│ Implement OAuth2 authentication               │',
  '╰───────────────────────────────────────────────╯',
  '> Running the auth tests',
  '$ npx vitest run tests/auth.test.ts',
  ' ✓ tests/auth.test.ts (12 tests) 412ms',
  '',
  ' Test Files  1 passed (1)',
  '      Tests  12 passed (12)',
];

export const LOCAL_CAPABILITIES: PlatformCapabilities = {
  mode: 'local',
  auth: false,
  billing: false,
  teams: false,
  managedExecutors: false,
  pdfExport: false,
};

/** A sidebar item for a coding session, as the history API lists it. */
function sidebarItem(id: string, title: string, createdAt: string): ChatHistorySessionItemDto {
  return {
    id,
    sessionKind: 'coding',
    provider: 'agent-harbor',
    externalId: id,
    title,
    createdAt,
    updatedAt: createdAt,
    turnCount: 0,
    encryptedAtRest: false,
  };
}

/** The default fixture: the OAuth2 task of the Storybook design, running. */
export function defaultTaskDetailsFixture(
  overrides: Partial<TaskDetailsFixture> = {},
): TaskDetailsFixture {
  const sessionId = mockSession.id;
  return {
    taskId: 'task-oauth2',
    session: mockSession,
    sessions: {
      task_id: 'task-oauth2',
      total: 1,
      sessions: [
        {
          id: sessionId,
          role: 'implementation',
          status: 'running',
          started_at: mockSession.createdAt,
          prompt: mockSession.prompt,
        },
      ],
    } as TaskSessionsResponse,
    events: mockEvents,
    fileDiffs: mockFileDiffs,
    sidebar: mockTaskList
      .filter(entry => entry.sessionId !== sessionId)
      .map(entry =>
        sidebarItem(entry.sessionId ?? entry.prompt, entry.prompt, '2026-01-26T09:00:00Z'),
      ),
    centerView: 'activity',
    capabilities: LOCAL_CAPABILITIES,
    timeline: recentTimeline(sessionId),
    milestones: oauth2Milestones,
    terminalLines: terminalTranscript,
    ...overrides,
  };
}

/** A promise that rejects with a message naming the call the fixture does not answer. */
function notProvided(name: string): () => Promise<never> {
  return () =>
    Promise.reject(
      new Error(`mock services: ${name} is not provided by this fixture; add it to the fixture`),
    );
}

/**
 * The fake REST client. Every method the page or its hooks call is answered
 * from the fixture; any other method rejects (see the module comment).
 */
function createMockApi(fixture: TaskDetailsFixture): TaskDetailsApi {
  const sessionId = fixture.session.id;
  const answers: Record<string, (...args: never[]) => unknown> = {
    getTaskSessions: async () => fixture.sessions,
    getSession: async () => fixture.session,
    listSessions: async () => ({ items: [fixture.session], total: 1 }),
    // The traffic button's check: no report, so the button stays the link to the traffic page.
    getLlmTrafficAvailability: async () => ({
      state: 'unknown',
      reason: 'mock_services',
      detail: 'The fake services have no traffic report.',
      sources: [],
    }),
    listAgentHarborFsBranches: async () => ({ branches: [] }),
    getSessionTimeline: async () =>
      fixture.timeline ?? {
        sessionId,
        moments: [],
        durationSec: 0,
        currentTime: 0,
        fsSnapshots: [],
      },
    // The Terminal view's .txt download replays the recording to now.
    getTerminalAt: async () => ({
      anchorByte: 0,
      cols: 80,
      rows: 24,
      grid: fixture.terminalLines ?? [],
    }),
    listSessionFsSnapshots: async () => ({
      snapshots: [],
      footprint: { snapshotCount: 0, totalNominalBytes: 0 },
    }),
    getTaskMilestones: async () => fixture.milestones ?? { files: [] },
    listFeedback: async () => ({ items: [] }),
    listSessionFiles: async () => ({ items: [] }),
    diffSessionFile: async (_id: string, path: string) => ({
      diff: fixture.fileDiffs[path] ?? '',
    }),
    diffAgentHarborFsBranch: async () =>
      ({ diff: '', files: [], stat: '' }) as unknown as AgentHarborFsBranchDiffResponse,
    getSemanticSearchStatus: async () => ({ exists: false }),
    getStartingPointBranchMaintenanceStatus: async () => mockBranchMaintenanceStatus,
    getStartingPointImageGcStatus: async () => mockStartingPointImageGcStatus,
    getUserPreferences: async () => ({}),
    updateUserPreferences: async (preferences: unknown) => preferences,
    // The hooks the page composes.
    listSudoApprovals: async () => ({ items: [] }),
    listDomainApprovals: async () => ({ items: [] }),
    listSuggestions: async () => ({ items: [] }),
    listLoginRequests: async () => ({ items: [] }),
    listApprovalRequests: async () => ({ items: [], total: 0 }),
    // URLs are built, not fetched.
    getSessionTerminalWsUrl: (id: string) => `ws://mock.invalid/api/v1/sessions/${id}/terminal`,
    getSessionEventsUrl: (id: string) => `/api/v1/sessions/${id}/events`,
    // Actions a story may trigger; they succeed and change nothing.
    promptSession: async () => ({ accepted: true }),
    stopSession: async () => ({}),
  };
  return new Proxy({} as TaskDetailsApi, {
    get(_target, property) {
      if (typeof property !== 'string') return undefined;
      // `then` is probed by `await`; a fake client is not a promise.
      if (property === 'then') return undefined;
      return answers[property] ?? notProvided(`api.${property}`);
    },
  });
}

/** The fake event subscription: replays the fixture's events once, asynchronously. */
function createMockEvents(fixture: TaskDetailsFixture): SessionEvents {
  return (_sessionId, callback) => {
    let active = true;
    const timer = setTimeout(() => {
      for (const event of fixture.events) {
        if (!active) return;
        callback(event);
      }
    }, 0);
    return () => {
      active = false;
      clearTimeout(timer);
    };
  };
}

/** The fake status-row chips' services: the stored preference and the fixture's frames. */
function createMockStatusChips(fixture: TaskDetailsFixture): StatusChipsServices {
  return {
    readShowRealCost: async () => fixture.showRealCost,
    writeShowRealCost: async () => undefined,
    openStream: (_sessionId, handlers) => {
      let active = true;
      const timer = setTimeout(() => {
        for (const summary of fixture.usageSummaries ?? []) {
          if (!active) return;
          handlers.onSummary(summary);
        }
      }, 0);
      return () => {
        active = false;
        clearTimeout(timer);
      };
    },
  };
}

/** Fake services for `createTaskDetailsPageVM`. `navigated` records the page's navigations. */
export function createMockTaskDetailsServices(
  fixture: TaskDetailsFixture = defaultTaskDetailsFixture(),
  navigated: string[] = [],
): TaskDetailsServices {
  return {
    api: createMockApi(fixture),
    events: createMockEvents(fixture),
    history: {
      facets: async () => emptyHistoryFacets(),
      detail: async () => ({ detail: null, stepUp: null }),
    },
    sessionList: createSessionListStore<ChatHistorySessionItemDto>(async () => ({
      ok: true,
      items: fixture.sidebar,
    })),
    // The sessions terminal links may name; the fixture lists this task's own.
    terminalLinkDirectory: createSessionLinkDirectoryStore({
      listSessions: async () => [fixture.session],
    }),
    preferences: {
      readCenterView: () => fixture.centerView,
      writeCenterView: () => undefined,
    },
    statusChips: createMockStatusChips(fixture),
    contextBreakdown: {
      // The stories have no hub: an ask gets the fixture's answer, or is refused as a session the
      // caller may not read.
      fetchBreakdown: () =>
        fixture.contextBreakdown
          ? Promise.resolve(fixture.contextBreakdown)
          : Promise.reject(new ApiClientError('not available', 404)),
      now: () => Date.now(),
    },
    router: {
      routeId: () => fixture.taskId,
      navigate: path => {
        navigated.push(path);
      },
      searchParams: () => ({}),
      setSearchParams: () => undefined,
    },
    platform: { capabilities: () => fixture.capabilities },
  };
}
