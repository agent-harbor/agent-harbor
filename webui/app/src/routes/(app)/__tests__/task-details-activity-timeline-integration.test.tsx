/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import type { JSX } from 'solid-js';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const navigateMock = vi.hoisted(() => vi.fn());
const setBreadcrumbsMock = vi.hoisted(() => vi.fn());
const clearBreadcrumbsMock = vi.hoisted(() => vi.fn());
const apiClientMock = vi.hoisted(() => ({
  getTaskSessions: vi.fn(),
  listSessions: vi.fn(),
  getSession: vi.fn(),
  listAgentHarborFsBranches: vi.fn(),
  getSessionTimeline: vi.fn(),
  listSessionFsSnapshots: vi.fn(),
  getTaskMilestones: vi.fn(),
  listFeedback: vi.fn(),
  diffSession: vi.fn(),
  listSessionFiles: vi.fn(),
  getSemanticSearchStatus: vi.fn(),
  stopSession: vi.fn(),
  promptSession: vi.fn(),
  answerQuestion: vi.fn(),
  exportConversationDocument: vi.fn(),
  subscribeToSessionEvents: vi.fn(),
  // The workspace switcher's counters: none here (WSIX-AREQ2 shows no counts).
  getWorkspaceIndex: vi.fn(() => Promise.reject(new Error('no workspace index'))),
}));

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

vi.mock('@solidjs/router', () => ({
  A: (props: { href: string; children: unknown }) => (
    <a href={props.href}>{props.children as never}</a>
  ),
  useLocation: () => ({ pathname: '/tasks/x' }),
  useNavigate: () => navigateMock,
  useParams: () => ({ id: 'task-loop-1' }),
  // The page reads `?at=` (a moment of the session); these tests start without one.
  useSearchParams: () => [{}, () => undefined],
}));

vi.mock('../../../contexts/BreadcrumbContext', () => ({
  useBreadcrumbs: () => ({
    setBreadcrumbs: setBreadcrumbsMock,
    clearBreadcrumbs: clearBreadcrumbsMock,
  }),
}));

vi.mock('../../../contexts/PlatformContext', () => ({
  usePlatform: () => ({
    webSession: () => null,
    capabilities: () => ({
      mode: 'local',
      auth: false,
      billing: false,
      teams: false,
      managedExecutors: false,
      pdfExport: false,
      commercialAnalytics: false,
      promptFeed: false,
    }),
  }),
}));

vi.mock('../../../lib/api.js', () => ({
  ApiClientError: class ApiClientError extends Error {
    apiError?: { detail?: string };
  },
  apiClient: apiClientMock,
}));

// Isolate each test's API stream; the production manager intentionally caches
// recent SSE events across route remounts, which would leak between test cases.
vi.mock('../../../lib/sse-manager.js', () => ({
  subscribeToSession: (id: string, callback: (event: unknown) => void) => {
    const subscription = apiClientMock.subscribeToSessionEvents(id, callback);
    return () => subscription.close();
  },
}));

vi.mock('../../../hooks/useModifiedFiles', () => ({
  useModifiedFiles: () => ({
    updateTrigger: vi.fn(),
    modifiedFiles: () => ({
      hasFiles: false,
      filteredFiles: [],
      setFilterQuery: vi.fn(),
      setStatusFilter: vi.fn(),
    }),
  }),
}));

vi.mock('../../../hooks/useContextFiles', () => ({
  useContextFiles: () => ({
    updateTrigger: vi.fn(),
    contextFiles: () => ({ grouped: [], totalCount: 0 }),
  }),
}));

vi.mock('../../../hooks/useTokenUsage', () => ({
  useTokenUsage: vi.fn(),
}));

vi.mock('../../../hooks/useManagerFollowup', () => ({
  useManagerFollowup: () => ({
    activeAgents: () => [],
    focusedAgentId: () => null,
    isPopupOpen: () => false,
    setFocusedAgentId: vi.fn(),
    togglePopup: vi.fn(),
    closePopup: vi.fn(),
    openPopup: vi.fn(),
    focusTextarea: vi.fn(),
    managerAgent: () => null,
    submitManagerInstruction: vi.fn(),
    registerTextarea: vi.fn(),
    submissionState: () => 'idle',
    lastError: () => null,
  }),
}));

vi.mock('../../../hooks/useSudoApprovals', () => ({
  useSudoApprovals: () => ({
    hasPending: () => false,
    sync: vi.fn(),
    vm: {},
  }),
}));

vi.mock('../../../components/task-details/TaskDetailsShell', () => ({
  TaskDetailsSidebarToggleButton: (props: { side: string }) => (
    <button data-testid={`sidebar-toggle-${props.side}`} />
  ),
  TaskDetailsShell: (props: { taskList: JSX.Element; center: JSX.Element; files: JSX.Element }) => (
    <div data-testid="task-details-shell">
      <section data-testid="task-list-slot">{props.taskList}</section>
      <section data-testid="center-slot">{props.center}</section>
      <section data-testid="files-slot">{props.files}</section>
    </div>
  ),
}));

vi.mock('../../../components/task-details/ModifiedFiles', () => ({
  ModifiedFiles: () => <div data-testid="modified-files" />,
}));

vi.mock('../../../components/task-details/InstructionsCard', () => ({
  InstructionsCard: () => <div data-testid="instructions-card" />,
}));

vi.mock('../../../components/task-details/FileDiff', () => ({
  FileDiff: () => <div data-testid="file-diff" />,
}));

vi.mock('../../../components/task-details/TaskDiffSummary', () => ({
  TaskDiffSummary: () => <div data-testid="task-diff-summary" />,
}));

vi.mock('../../../components/task-details/FeedbackBadge', () => ({
  FeedbackBadge: () => <button data-testid="feedback-badge" />,
}));

vi.mock('../../../components/task-details/FeedbackResponse', () => ({
  FeedbackResponse: () => <div data-testid="feedback-response" />,
}));

vi.mock('../../../components/task-details/SemanticSearchPanel', () => ({
  SemanticSearchPanel: () => <div data-testid="semantic-search-panel" />,
}));

vi.mock('../../../components/task-details/ContextFilesPanel', () => ({
  ContextFilesPanel: () => <div data-testid="context-files-panel" />,
}));

vi.mock('../../../components/task-details/SessionBreadcrumbs', () => ({
  SessionBreadcrumbs: (props: { currentSessionId: string }) => (
    <div data-testid="session-breadcrumbs">current:{props.currentSessionId}</div>
  ),
}));

vi.mock('../../../components/task-details/ManagerPopupHeader', () => ({
  ManagerPopupHeader: () => <div data-testid="manager-popup-header" />,
}));

vi.mock('../../../components/task-details/SessionTimelineScrubber', () => ({
  SessionTimelineScrubber: () => <div data-testid="session-timeline-scrubber" />,
}));

vi.mock('../../../components/task-details/OpenInIdeButton', () => ({
  OpenInIdeButton: () => <button data-testid="open-in-ide" />,
}));

vi.mock('../../../components/task-details/SnapshotBrowser', () => ({
  SnapshotBrowser: () => <div data-testid="snapshot-browser" />,
}));

vi.mock('../../../components/task-details/TaskHealthChips', () => ({
  TaskHealthChips: () => <div data-testid="task-health-chips" />,
}));

vi.mock('../../../components/task-details/cards/SudoApprovalCard', () => ({
  SudoApprovalCard: () => <div data-testid="sudo-approval-card" />,
}));

import TaskDetailsPage from '../tasks/[id]';
import { CENTER_VIEW_STORAGE_KEY, writeCenterViewPreference } from '~/viewmodel/center-view-vm';

describe('TaskDetails durable activity timeline integration', () => {
  beforeEach(() => {
    // These tests are about the Activity feed: the viewer chose it (a coding
    // session otherwise opens on its terminal, specs/WebUI-PRD.md "View switch").
    writeCenterViewPreference('activity');
    for (const fn of Object.values(apiClientMock)) {
      fn.mockReset();
    }
    navigateMock.mockReset();
    setBreadcrumbsMock.mockReset();
    clearBreadcrumbsMock.mockReset();

    apiClientMock.getTaskSessions.mockResolvedValue({
      task_id: 'task-loop-1',
      total: 2,
      sessions: [
        {
          id: 'startup-session',
          role: 'startup',
          status: 'completed',
          started_at: '2026-07-05T08:03:04Z',
          prompt: 'Campaign prompt',
        },
        {
          id: 'implementation-session',
          role: 'implementation',
          status: 'running',
          started_at: '2026-07-05T08:03:05Z',
          parentSessionIds: ['startup-session'],
          prompt: 'Implementation prompt',
        },
      ],
    });
    apiClientMock.getSession.mockResolvedValue({
      id: 'implementation-session',
      status: 'running',
      createdAt: '2026-07-05T08:03:05Z',
      prompt: '',
      vcs: {},
      runtime: { type: 'local' },
      workspace: {
        snapshotProvider: 'in_place',
        mountPath: '/work/agent-harbor',
      },
      agent: { type: 'codex', version: 'latest', count: 1 },
      links: {
        self: '/api/v1/sessions/implementation-session',
        events: '/api/v1/sessions/implementation-session/events',
        logs: '/api/v1/sessions/implementation-session/logs',
      },
    });
    apiClientMock.listSessions.mockResolvedValue({ items: [], total: 0 });
    apiClientMock.listAgentHarborFsBranches.mockResolvedValue({ branches: [] });
    apiClientMock.getSessionTimeline.mockResolvedValue({
      sessionId: 'implementation-session',
      moments: [
        {
          id: 'event-1',
          ts: 1,
          label: '[codex:agent] Durable route timeline activity rendered',
          kind: 'event',
          type: 'log',
          description: '[codex:agent] Durable route timeline activity rendered',
          eventIndex: 1,
          eventTimestamp: 1783293431460,
        },
      ],
      durationSec: 1,
    });
    apiClientMock.listSessionFsSnapshots.mockResolvedValue({
      snapshots: [],
      footprint: { snapshotCount: 0, totalNominalBytes: 0 },
    });
    apiClientMock.getTaskMilestones.mockResolvedValue({ files: [] });
    apiClientMock.listFeedback.mockResolvedValue({ items: [] });
    apiClientMock.diffSession.mockResolvedValue({ diff: '', files: [], stat: '' });
    apiClientMock.listSessionFiles.mockResolvedValue({ items: [] });
    apiClientMock.getSemanticSearchStatus.mockResolvedValue({ exists: false });
    apiClientMock.subscribeToSessionEvents.mockReturnValue({ close: vi.fn() });
  });

  afterEach(() => {
    cleanup();
    window.localStorage.removeItem(CENTER_VIEW_STORAGE_KEY);
  });

  it('hydrates the real activity feed from the focused session REST timeline', async () => {
    const logPath = writeTestLog(
      'task-details-durable-activity-timeline',
      [
        'route=/tasks/task-loop-1',
        'focused_session=implementation-session',
        'timeline_moment_type=log',
        'expected=real ActivityFeed renders REST timeline activity after the route resolves',
      ].join('\n'),
    );

    render(() => <TaskDetailsPage />);

    await waitFor(() => {
      expect(apiClientMock.getSessionTimeline, `log: ${logPath}`).toHaveBeenCalledWith(
        'implementation-session',
      );
    });

    // The durable record is a technical event: the feed holds it behind its
    // hidden marker (activity-feed-gui.md FST-B-5), one card in the model.
    await waitFor(() => {
      expect(
        screen.getByTestId('activity-timeline').getAttribute('data-event-count'),
        `log: ${logPath}`,
      ).toBe('1');
    });
    expect(screen.getByTestId('activity-timeline').textContent, `log: ${logPath}`).toContain(
      '1 hidden event',
    );
    const activityTimeline = screen.getByTestId('activity-timeline');
    expect(activityTimeline.getAttribute('data-session-id'), `log: ${logPath}`).toBe(
      'implementation-session',
    );
    expect(activityTimeline.getAttribute('data-card-count'), `log: ${logPath}`).toBe('1');
    expect(activityTimeline.getAttribute('data-loading'), `log: ${logPath}`).toBe('false');
    expect(screen.queryByTestId('loading-indicator'), `log: ${logPath}`).toBeNull();
    expect(apiClientMock.subscribeToSessionEvents, `log: ${logPath}`).toHaveBeenCalledWith(
      'implementation-session',
      expect.any(Function),
    );
  });

  it('renders completed activity without opening SSE or exposing a stop action', async () => {
    const logPath = writeTestLog(
      'task-details-terminal-session-live-gate',
      [
        'route=/tasks/task-loop-1',
        'focused_session=implementation-session',
        'authoritative_status=completed',
        'recent_event=active-looking tool_execution',
        'expected=durable activity renders while all live SSE and stop actions remain disabled',
      ].join('\n'),
    );
    const runningToolEvent = {
      type: 'tool_execution',
      sessionId: 'implementation-session',
      tool_name: 'bash',
      tool_args: { command: 'sleep 60' },
      ts: '2026-07-05T08:03:06Z',
    };
    apiClientMock.getTaskSessions.mockResolvedValue({
      task_id: 'task-loop-1',
      total: 1,
      sessions: [
        {
          id: 'implementation-session',
          role: 'implementation',
          status: 'completed',
          started_at: '2026-07-05T08:03:05Z',
          prompt: 'Implementation prompt',
        },
      ],
    });
    apiClientMock.getSession.mockResolvedValue({
      id: 'implementation-session',
      status: 'completed',
      createdAt: '2026-07-05T08:03:05Z',
      prompt: 'Implementation prompt',
      vcs: {},
      runtime: { type: 'local' },
      workspace: {
        snapshotProvider: 'in_place',
        mountPath: '/work/agent-harbor',
      },
      agent: { type: 'codex', version: 'latest', count: 1 },
      links: {
        self: '/api/v1/sessions/implementation-session',
        events: '/api/v1/sessions/implementation-session/events',
        logs: '/api/v1/sessions/implementation-session/logs',
      },
      recent_events: [runningToolEvent],
    });

    render(() => <TaskDetailsPage />);

    await waitFor(() => {
      expect(screen.getAllByTestId('command-display')[0], `log: ${logPath}`).toBeTruthy();
    });
    expect(
      screen.getByTestId('task-details').getAttribute('data-session-status'),
      `log: ${logPath}`,
    ).toBe('completed');
    expect(apiClientMock.subscribeToSessionEvents, `log: ${logPath}`).not.toHaveBeenCalled();
    expect(screen.queryByTestId('hero-stop-button'), `log: ${logPath}`).toBeNull();
    expect(apiClientMock.stopSession, `log: ${logPath}`).not.toHaveBeenCalled();
  });

  it('omits the milestone sidebar when the task has no associated milestone files', async () => {
    const logPath = writeTestLog(
      'task-details-empty-milestones-hidden',
      [
        'route=/tasks/task-loop-1',
        'milestone_response_files=0',
        'expected=left task sidebar does not render a noisy empty milestone panel',
      ].join('\n'),
    );

    render(() => <TaskDetailsPage />);

    await waitFor(() => {
      expect(apiClientMock.getTaskMilestones, `log: ${logPath}`).toHaveBeenCalledWith(
        'task-loop-1',
      );
    });

    expect(screen.queryByTestId('milestone-detail'), `log: ${logPath}`).toBeNull();
  });
  it('answers a live question through the owner route', async () => {
    const logPath = writeTestLog(
      'owner-question-answer',
      'Real route, timeline and card; API and unrelated panels substituted.',
    );
    apiClientMock.answerQuestion.mockRejectedValueOnce(new Error('Answer delivery failed'));
    render(() => <TaskDetailsPage />);
    await waitFor(() => expect(apiClientMock.subscribeToSessionEvents).toHaveBeenCalled());
    const calls = apiClientMock.subscribeToSessionEvents.mock.calls;
    const receive = (event: unknown) => {
      for (const [, callback] of calls) callback(event);
    };
    receive({
      type: 'agent_question',
      request: 'q-owner',
      kind: 'single_choice',
      prompt: 'Choose storage',
      options: [{ id: 'pg', label: 'Postgres' }],
      timestamp: 1783293432000,
    });
    const radio = await screen.findByRole('radio', { name: 'Postgres' });
    fireEvent.click(radio);
    fireEvent.click(screen.getByTestId('agent-question-submit'));
    await screen.findByText('Answer delivery failed');
    fireEvent.click(screen.getByTestId('agent-question-submit'));
    await waitFor(() =>
      expect(apiClientMock.answerQuestion, `log: ${logPath}`).toHaveBeenCalledWith(
        'implementation-session',
        'q-owner',
        { optionIds: ['pg'] },
      ),
    );
    // The resolved card marks the chosen option (its row reads "label — Chosen").
    const chosenOptions = () =>
      [...document.querySelectorAll('[data-chosen]')].map(li => li.textContent ?? '');
    expect(chosenOptions()).toEqual([]);
    receive({ type: 'session_resumed', deliverer: 'human', timestamp: 1783293433000 });
    await waitFor(() => expect(chosenOptions()).toEqual(['Postgres — Chosen']));
    expect(apiClientMock.answerQuestion).toHaveBeenCalledTimes(2);
  });
});
