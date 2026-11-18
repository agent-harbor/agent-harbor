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
  diffSessionFile: vi.fn(),
  listSessionFiles: vi.fn(),
  getSemanticSearchStatus: vi.fn(),
  stopSession: vi.fn(),
  promptSession: vi.fn(),
  exportConversationDocument: vi.fn(),
  subscribeToSessionEvents: vi.fn(),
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
  // The sidebar's history query lives in `?q=`; these tests start without one.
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

vi.mock('../../../components/task-details/ActivityTimeline', () => ({
  ActivityTimeline: (props: { sessionId: string }) => (
    <div data-testid="activity-timeline">activity:{props.sessionId}</div>
  ),
}));

function testIdForPath(path: string): string {
  return path.replace(/[^a-zA-Z0-9]/g, '-').toLowerCase();
}

vi.mock('../../../components/task-details/ModifiedFiles', () => ({
  ModifiedFiles: (props: {
    files: Array<{ path: string }>;
    onFileSelect: (file: { path: string }) => void;
  }) => (
    <div data-testid="modified-files">
      {props.files.map(file => (
        <button
          type="button"
          data-testid={`modified-file-${testIdForPath(file.path)}`}
          onClick={() => props.onFileSelect(file)}
        >
          {file.path}
        </button>
      ))}
    </div>
  ),
}));

vi.mock('../../../components/task-details/InstructionsCard', () => ({
  InstructionsCard: () => <div data-testid="instructions-card" />,
}));

vi.mock('../../../components/task-details/FileDiff', () => ({
  FileDiff: (props: {
    file: { path: string };
    diffContent: string;
    onLoadDiff?: (file: { path: string }) => void;
  }) => (
    <div data-testid={`file-diff-${testIdForPath(props.file.path)}`}>
      <span data-testid={`file-diff-content-${testIdForPath(props.file.path)}`}>
        {props.diffContent}
      </span>
      <button
        type="button"
        data-testid={`load-diff-${testIdForPath(props.file.path)}`}
        onClick={() => props.onLoadDiff?.(props.file)}
      >
        load
      </button>
    </div>
  ),
}));

vi.mock('../../../components/task-details/TaskDiffSummary', () => ({
  TaskDiffSummary: () => <div data-testid="task-diff-summary" />,
}));

vi.mock('../../../components/task-details/MilestoneProgress', () => ({
  MilestoneDetailView: () => <div data-testid="milestone-detail" />,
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

vi.mock('../../../components/task-details/TaskListItem', () => ({
  TaskListItem: (props: { sessionId?: string; prompt?: string }) => (
    <div data-testid="task-list-item">
      session:{props.sessionId}; prompt:{props.prompt}
    </div>
  ),
}));

vi.mock('../../../components/task-details/cards/SudoApprovalCard', () => ({
  SudoApprovalCard: () => <div data-testid="sudo-approval-card" />,
}));

import TaskDetailsPage from '../tasks/[id]';
import { CENTER_VIEW_STORAGE_KEY, writeCenterViewPreference } from '~/viewmodel/center-view-vm';

describe('TaskDetails route loading', () => {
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
          status: 'running',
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
      moments: [],
      durationSec: 0,
    });
    apiClientMock.listSessionFsSnapshots.mockResolvedValue({
      snapshots: [],
      footprint: { snapshotCount: 0, totalNominalBytes: 0 },
    });
    apiClientMock.getTaskMilestones.mockResolvedValue({ files: [] });
    apiClientMock.listFeedback.mockResolvedValue({ items: [] });
    apiClientMock.diffSession.mockResolvedValue({ diff: '', files: [], stat: '' });
    apiClientMock.diffSessionFile.mockResolvedValue({ diff: '@@ -1 +1 @@\n-old\n+new' });
    apiClientMock.listSessionFiles.mockResolvedValue({ items: [] });
    apiClientMock.getSemanticSearchStatus.mockResolvedValue({ exists: false });
    apiClientMock.subscribeToSessionEvents.mockReturnValue({ close: vi.fn() });
  });

  afterEach(() => {
    cleanup();
    window.localStorage.removeItem(CENTER_VIEW_STORAGE_KEY);
  });

  it('resolves a logical task route to its active implementation session', async () => {
    const logPath = writeTestLog(
      'task-details-logical-task-loading',
      'route=/tasks/task-loop-1\nexpected=render task details after task session graph resolves\n',
    );

    render(() => <TaskDetailsPage />);

    await waitFor(() => {
      expect(apiClientMock.getTaskSessions, `log: ${logPath}`).toHaveBeenCalledWith('task-loop-1');
    });
    await waitFor(() => {
      expect(apiClientMock.getSession, `log: ${logPath}`).toHaveBeenCalledWith(
        'implementation-session',
      );
    });
    await waitFor(() => {
      expect(screen.queryByTestId('task-details-loading'), `log: ${logPath}`).toBeNull();
      expect(screen.getByTestId('task-details'), `log: ${logPath}`).toBeTruthy();
    });

    expect(screen.getByTestId('activity-timeline').textContent, `log: ${logPath}`).toContain(
      'implementation-session',
    );
    expect(screen.getByTestId('session-breadcrumbs').textContent, `log: ${logPath}`).toContain(
      'implementation-session',
    );
    expect(apiClientMock.getTaskSessions, `log: ${logPath}`).toHaveBeenCalledTimes(1);
    expect(apiClientMock.listFeedback, `log: ${logPath}`).toHaveBeenCalledTimes(1);
    expect(apiClientMock.listFeedback, `log: ${logPath}`).toHaveBeenCalledWith('task-loop-1', {
      status: 'pending',
    });
  });

  it('keeps task context visible while the session graph is slow', async () => {
    const logPath = writeTestLog(
      'task-details-slow-session-graph-loading',
      [
        'route=/tasks/task-loop-1',
        'expected=render structured loading shell with route task id while task sessions are pending',
      ].join('\n'),
    );

    apiClientMock.getTaskSessions.mockImplementation(() => new Promise(() => undefined));

    render(() => <TaskDetailsPage />);

    await waitFor(() => {
      expect(apiClientMock.getTaskSessions, `log: ${logPath}`).toHaveBeenCalledWith('task-loop-1');
    });

    expect(screen.getByTestId('task-details-loading'), `log: ${logPath}`).toBeTruthy();
    expect(screen.getByTestId('task-details-loading-header'), `log: ${logPath}`).toBeTruthy();
    expect(screen.getByText('Loading task details'), `log: ${logPath}`).toBeTruthy();
    expect(screen.getByText('task-loop-1'), `log: ${logPath}`).toBeTruthy();
    expect(screen.queryByTestId('task-details-shell'), `log: ${logPath}`).toBeNull();
  });

  it('uses role labels for startup sessions with placeholder prompts', async () => {
    const logPath = writeTestLog(
      'task-details-startup-placeholder-label',
      'expected=startup task history item uses role label instead of Unknown task',
    );

    apiClientMock.getTaskSessions.mockResolvedValue({
      task_id: 'task-loop-1',
      total: 2,
      sessions: [
        {
          id: 'startup-session',
          role: 'startup',
          status: 'failed',
          started_at: '2026-07-05T08:03:04Z',
          prompt: 'Unknown task',
        },
        {
          id: 'implementation-session',
          role: 'implementation',
          status: 'failed',
          started_at: '2026-07-05T08:03:05Z',
          parentSessionIds: ['startup-session'],
          prompt: '# Curated-Backlog Iteration 1.123',
        },
      ],
    });

    render(() => <TaskDetailsPage />);

    await waitFor(() => {
      expect(screen.queryByTestId('task-details-loading'), `log: ${logPath}`).toBeNull();
    });

    const taskItems = screen.getAllByTestId('task-list-item').map(item => item.textContent ?? '');
    expect(taskItems.join('\n'), `log: ${logPath}`).toContain(
      'session:startup-session; prompt:Startup session',
    );
    expect(taskItems.join('\n'), `log: ${logPath}`).not.toContain('prompt:Unknown task');
  });

  it('does not eagerly fetch session diffs for every file', async () => {
    const logPath = writeTestLog(
      'task-details-lazy-session-file-diffs',
      [
        'route=/tasks/task-loop-1',
        'expected=list file metadata, avoid aggregate diff, and load one selected file diff on demand',
      ].join('\n'),
    );

    apiClientMock.listSessionFiles.mockResolvedValue({
      items: [
        {
          path: 'src/one.ts',
          status: 'modified',
          linesAdded: 3,
          linesRemoved: 1,
          binary: false,
        },
        {
          path: 'src/two.ts',
          status: 'modified',
          linesAdded: 2,
          linesRemoved: 0,
          binary: false,
        },
      ],
    });

    render(() => <TaskDetailsPage />);
    // The session's diff is the right sidebar's Code category (RS-AREQ9).
    fireEvent.click(await screen.findByTestId('changes-tab-code'));

    await waitFor(() => {
      expect(screen.getByTestId('load-diff-src-one-ts'), `log: ${logPath}`).toBeTruthy();
    });

    expect(apiClientMock.diffSession, `log: ${logPath}`).not.toHaveBeenCalled();
    expect(apiClientMock.diffSessionFile, `log: ${logPath}`).not.toHaveBeenCalled();

    await fireEvent.click(screen.getByTestId('load-diff-src-one-ts'));

    await waitFor(() => {
      expect(apiClientMock.diffSessionFile, `log: ${logPath}`).toHaveBeenCalledTimes(1);
    });
    expect(apiClientMock.diffSessionFile, `log: ${logPath}`).toHaveBeenCalledWith(
      'implementation-session',
      'src/one.ts',
      undefined,
    );
  });
});
