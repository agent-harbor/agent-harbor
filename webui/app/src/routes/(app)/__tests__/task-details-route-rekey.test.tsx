/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ14 (specs/WebUI-Task-Details-Page.md): moving between two task pages is a
 * client-side route change, so the page itself must show the second session and
 * none of the first. The inbox used to work around the page keeping the first
 * session's resources by reloading the document (`window.location.assign`);
 * that reload restarted the sessions sidebar from empty on every Next.
 *
 * The REAL Task Details route renders with a route parameter that changes under
 * it. Mocks (as in `task-details-terminal-switch.test.tsx`): xterm.js (jsdom has
 * no canvas), the terminal WebSocket (inert), and child panels that are covered
 * by their own tests. The API client is a mock because the daemon is a network
 * boundary; the two tasks have unrelated session ids, so a leak is visible.
 */

import { cleanup, render, screen, waitFor } from '@solidjs/testing-library';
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
  exportConversationDocument: vi.fn(),
  subscribeToSessionEvents: vi.fn(),
  getSessionTerminalWsUrl: vi.fn(),
}));

// xterm.js is a browser/canvas library; mock it so the panel mounts under jsdom.
const terminalWriteMock = vi.hoisted(() => vi.fn());
vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    write = terminalWriteMock;
    onData = vi.fn();
    resize = vi.fn();
    loadAddon = vi.fn();
    open = vi.fn();
    dispose = vi.fn();
  },
}));
vi.mock('@xterm/addon-fit', () => ({
  FitAddon: class {
    activate = vi.fn();
    dispose = vi.fn();
    fit = vi.fn();
  },
}));
vi.mock('@xterm/xterm/css/xterm.css', () => ({}));

// The route parameter is a signal the test moves; `useParams` reads it, so the
// page sees a real reactive route change, as under the router.
const routeControl = vi.hoisted(() => ({ set: undefined as undefined | ((id: string) => void) }));
vi.mock('@solidjs/router', async () => {
  const { createSignal } = await import('solid-js');
  const [id, setId] = createSignal('task-A');
  routeControl.set = setId;
  return {
    A: (props: { href: string; children: unknown }) => (
      <a href={props.href}>{props.children as never}</a>
    ),
    useLocation: () => ({ pathname: '/tasks/x' }),
    useNavigate: () => navigateMock,
    useParams: () => ({
      get id() {
        return id();
      },
    }),
    // The sidebar's history query lives in `?q=`; these tests start without one.
    useSearchParams: () => [{}, () => undefined],
  };
});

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

// NOTE: TaskDetailsShell is intentionally NOT mocked so the real three-column
// layout (and its files-panel collapse) is exercised.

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
  TaskListItem: (props: { sessionId?: string }) => (
    <div data-testid="task-list-item">session:{props.sessionId}</div>
  ),
}));

vi.mock('../../../components/task-details/cards/SudoApprovalCard', () => ({
  SudoApprovalCard: () => <div data-testid="sudo-approval-card" />,
}));

// The real ActivityTimeline pulls the SSE manager; stub it to a marker so the
// switch is easy to observe. (The real timeline is covered by its own tests.)
vi.mock('../../../components/task-details/ActivityTimeline', () => ({
  ActivityTimeline: (props: { sessionId: string }) => (
    <div data-testid="activity-timeline" data-session-id={props.sessionId} />
  ),
}));

import TaskDetailsPage from '../tasks/[id]';

// jsdom ships a `WebSocket` backed by the `ws` package that throws in the
// browser environment. The panel opens a real socket in production; under
// jsdom we swap in an inert fake so no connection is attempted (the switch and
// layout behavior is what these tests assert; the real WS is covered by the
// Rust integration tests and the Playwright E2E).
// Records every socket the page opens and closes, so the test can see which
// session's terminal is attached after a route change.
const sockets: Array<{ url: string; closed: boolean }> = [];
class FakeWebSocket {
  private readonly record: { url: string; closed: boolean };
  constructor(public url: string) {
    this.record = { url, closed: false };
    sockets.push(this.record);
  }
  addEventListener(): void {}
  send(): void {}
  close(): void {
    this.record.closed = true;
  }
}

const sessionOf = (id: string, prompt: string) => ({
  id,
  status: 'running',
  createdAt: '2026-07-05T08:03:05Z',
  prompt,
  vcs: {},
  runtime: { type: 'local' },
  workspace: { snapshotProvider: 'in_place', mountPath: `/work/${id}` },
  agent: { type: 'codex', version: 'latest', count: 1 },
  links: {
    self: `/api/v1/sessions/${id}`,
    events: `/api/v1/sessions/${id}/events`,
    logs: `/api/v1/sessions/${id}/logs`,
  },
});

/** Two tasks with unrelated session ids; task B's session list never arrives until released. */
function seedTwoTasks(): { releaseB: () => void } {
  let releaseB: () => void = () => undefined;
  apiClientMock.getTaskSessions.mockImplementation((taskId: string) => {
    if (taskId === 'task-A') {
      return Promise.resolve({
        task_id: 'task-A',
        total: 1,
        sessions: [
          {
            id: 'session-of-A',
            role: 'implementation',
            status: 'running',
            started_at: '2026-07-05T08:03:05Z',
            prompt: 'Prompt of A',
          },
        ],
      });
    }
    return new Promise(resolve => {
      releaseB = () =>
        resolve({
          task_id: 'task-B',
          total: 1,
          sessions: [
            {
              id: 'session-of-B',
              role: 'implementation',
              status: 'running',
              started_at: '2026-07-05T09:00:00Z',
              prompt: 'Prompt of B',
            },
          ],
        });
    });
  });
  apiClientMock.getSession.mockImplementation((id: string) =>
    Promise.resolve(sessionOf(id, `Prompt of ${id}`)),
  );
  apiClientMock.listSessions.mockResolvedValue({ items: [], total: 0 });
  apiClientMock.listAgentHarborFsBranches.mockResolvedValue({ branches: [] });
  apiClientMock.getSessionTimeline.mockImplementation((id: string) =>
    Promise.resolve({ sessionId: id, moments: [], durationSec: 0 }),
  );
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
  apiClientMock.getSessionTerminalWsUrl.mockImplementation(
    (id: string) => `ws://localhost/api/v1/sessions/${id}/terminal`,
  );
  return { releaseB: () => releaseB() };
}

describe('TDP-AREQ14 the page follows the route without a reload', () => {
  beforeEach(() => {
    for (const fn of Object.values(apiClientMock)) fn.mockReset();
    navigateMock.mockReset();
    sockets.length = 0;
    vi.stubGlobal('WebSocket', FakeWebSocket);
    window.localStorage.clear();
  });

  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    routeControl.set?.('task-A');
  });

  it('tdp_areq14_navigating_between_two_sessions_shows_the_second_sessions_data', async () => {
    const { releaseB } = seedTwoTasks();
    render(() => <TaskDetailsPage />);
    await waitFor(() =>
      expect(screen.getByTestId('session-breadcrumbs').textContent).toBe('current:session-of-A'),
    );

    // A client-side route change to a task whose session list is still loading.
    routeControl.set!('task-B');

    // The failure the document reload worked around: the first session's
    // resources linger (`resource.latest` keeps the old value while the new
    // one loads), so the page keeps showing session A under task B's route.
    await waitFor(() => expect(screen.queryByTestId('session-breadcrumbs')).toBeNull());
    expect(document.body.textContent).not.toContain('session-of-A');

    releaseB();
    await waitFor(() =>
      expect(screen.getByTestId('session-breadcrumbs').textContent).toBe('current:session-of-B'),
    );
    // The terminal follows the route too: A's socket is closed, B's is open.
    await waitFor(() =>
      expect(sockets.some(s => s.url.includes('session-of-B') && !s.closed)).toBe(true),
    );
    expect(sockets.filter(s => s.url.includes('session-of-A')).every(s => s.closed)).toBe(true);
    // Nothing of the first session is requested for the second task's page.
    const sessionIdsAskedForTimeline = apiClientMock.getSessionTimeline.mock.calls.map(
      call => call[0],
    );
    expect(sessionIdsAskedForTimeline.at(-1)).toBe('session-of-B');
  });
});
