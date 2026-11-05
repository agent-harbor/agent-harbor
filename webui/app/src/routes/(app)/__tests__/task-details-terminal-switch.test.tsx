/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Viewer-UI-Extensions M8 — WebUI center-panel Activity ⇄ Terminal
 * switch + terminal-size-aware column layout.
 *
 * These render the REAL Task Details route (`tasks/[id]`) with the REAL
 * `TaskDetailsShell`, so the switch and the files-sidebar collapse/restore are
 * exercised in the actual center panel — not a parallel test-only component.
 * `@xterm/xterm` is mocked (jsdom has no canvas) and the terminal WebSocket is
 * never opened (jsdom has no `WebSocket`), so no resize is ever sent to the
 * agent PTY when switching views.
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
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

vi.mock('@solidjs/router', () => ({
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

function seedRunningSession(): void {
  apiClientMock.getTaskSessions.mockResolvedValue({
    task_id: 'task-loop-1',
    total: 1,
    sessions: [
      {
        id: 'implementation-session',
        role: 'implementation',
        status: 'running',
        started_at: '2026-07-05T08:03:05Z',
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
    workspace: { snapshotProvider: 'in_place', mountPath: '/work/agent-harbor' },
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
  apiClientMock.listSessionFiles.mockResolvedValue({ items: [] });
  apiClientMock.getSemanticSearchStatus.mockResolvedValue({ exists: false });
  apiClientMock.subscribeToSessionEvents.mockReturnValue({ close: vi.fn() });
  apiClientMock.getSessionTerminalWsUrl.mockReturnValue(
    'ws://localhost/api/v1/sessions/implementation-session/terminal',
  );
}

// jsdom ships a `WebSocket` backed by the `ws` package that throws in the
// browser environment. The panel opens a real socket in production; under
// jsdom we swap in an inert fake so no connection is attempted (the switch and
// layout behavior is what these tests assert; the real WS is covered by the
// Rust integration tests and the Playwright E2E).
class FakeWebSocket {
  constructor(public url: string) {}
  addEventListener(): void {}
  send(): void {}
  close(): void {}
}

describe('M8 center-panel Activity ⇄ Terminal switch', () => {
  beforeEach(() => {
    for (const fn of Object.values(apiClientMock)) {
      fn.mockReset();
    }
    navigateMock.mockReset();
    terminalWriteMock.mockReset();
    vi.stubGlobal('WebSocket', FakeWebSocket);
    window.localStorage.clear();
    seedRunningSession();
  });

  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
  });

  it('test_webui_center_panel_switches_activity_and_terminal', async () => {
    render(() => <TaskDetailsPage />);

    // The Terminal is the default view for a session that has one (the
    // terminal bridge, specs/WebUI-PRD.md "View switch").
    await waitFor(() => expect(screen.queryByTestId('center-view-terminal')).not.toBeNull());
    expect(screen.queryByTestId('activity-timeline')).toBeNull();
    expect(screen.getByTestId('center-view-tab-terminal').getAttribute('aria-selected')).toBe(
      'true',
    );
    // Opening on the terminal collapses the files sidebar, as switching to it does.
    expect(screen.queryByTestId('task-details-files-panel')).toBeNull();
    // The real terminal panel (xterm mounted) is present and interactive
    // (running session => not observer/read-only).
    const panel = screen.getByTestId('terminal-panel');
    expect(panel.getAttribute('data-readonly')).toBe('false');
    expect(apiClientMock.getSessionTerminalWsUrl).toHaveBeenCalledWith('implementation-session', {
      observer: false,
    });

    // Switch to Activity.
    fireEvent.click(screen.getByTestId('center-view-tab-activity'));
    await waitFor(() => expect(screen.queryByTestId('activity-timeline')).not.toBeNull());
    expect(screen.queryByTestId('center-view-terminal')).toBeNull();

    // And back to Terminal.
    fireEvent.click(screen.getByTestId('center-view-tab-terminal'));
    await waitFor(() => expect(screen.queryByTestId('center-view-terminal')).not.toBeNull());
  });

  it('remembers the chosen view for the next session page', async () => {
    const first = render(() => <TaskDetailsPage />);
    await waitFor(() => expect(screen.queryByTestId('center-view-terminal')).not.toBeNull());
    fireEvent.click(screen.getByTestId('center-view-tab-activity'));
    await waitFor(() => expect(screen.queryByTestId('activity-timeline')).not.toBeNull());
    expect(window.localStorage.getItem('ah.taskDetails.centerView')).toBe('activity');
    first.unmount();

    render(() => <TaskDetailsPage />);
    await waitFor(() => expect(screen.queryByTestId('activity-timeline')).not.toBeNull());
    expect(screen.queryByTestId('center-view-terminal')).toBeNull();
  });

  it('watch only reopens a live terminal read-only and back (Self-Hosted-Fleet M15)', async () => {
    window.localStorage.setItem('ah.taskDetails.centerView', 'activity');
    render(() => <TaskDetailsPage />);
    await waitFor(() => expect(screen.queryByTestId('activity-timeline')).not.toBeNull());
    // Not offered outside the terminal view.
    expect(screen.queryByTestId('terminal-watch-only-toggle')).toBeNull();

    fireEvent.click(screen.getByTestId('center-view-tab-terminal'));
    await waitFor(() => expect(screen.queryByTestId('terminal-panel')).not.toBeNull());
    expect(screen.getByTestId('terminal-panel').getAttribute('data-readonly')).toBe('false');
    const toggle = screen.getByTestId('terminal-watch-only-toggle');
    expect(toggle.getAttribute('aria-pressed')).toBe('false');

    fireEvent.click(toggle);
    await waitFor(() =>
      expect(screen.getByTestId('terminal-panel').getAttribute('data-readonly')).toBe('true'),
    );
    expect(toggle.getAttribute('aria-pressed')).toBe('true');
    expect(screen.queryByTestId('terminal-readonly-reason')).not.toBeNull();
    expect(apiClientMock.getSessionTerminalWsUrl).toHaveBeenLastCalledWith(
      'implementation-session',
      { observer: true },
    );

    fireEvent.click(toggle);
    await waitFor(() =>
      expect(screen.getByTestId('terminal-panel').getAttribute('data-readonly')).toBe('false'),
    );
    expect(screen.queryByTestId('terminal-readonly-reason')).toBeNull();
    expect(apiClientMock.getSessionTerminalWsUrl).toHaveBeenLastCalledWith(
      'implementation-session',
      { observer: false },
    );
  });

  it('test_webui_terminal_view_resizes_column_to_fixed_grid', async () => {
    window.localStorage.setItem('ah.taskDetails.centerView', 'activity');
    render(() => <TaskDetailsPage />);

    // Files sidebar is visible in the default Activity view.
    await waitFor(() => expect(screen.queryByTestId('task-details-files-panel')).not.toBeNull());

    // Switch to Terminal: the files sidebar collapses to widen the center
    // column, and the center sizes itself to the agent's fixed 80x24 grid.
    fireEvent.click(screen.getByTestId('center-view-tab-terminal'));

    await waitFor(() => expect(screen.queryByTestId('center-view-terminal')).not.toBeNull());
    // Sidebar collapsed (column widened for the grid).
    expect(screen.queryByTestId('task-details-files-panel')).toBeNull();

    const terminalHost = screen.getByTestId('center-view-terminal');
    expect(terminalHost.getAttribute('data-terminal-grid-cols')).toBe('80');
    expect(terminalHost.getAttribute('data-terminal-grid-rows')).toBe('24');
    // 80 cols * 8px + 16px padding = 656px min-width (see terminal-layout.ts).
    expect(terminalHost.getAttribute('style')).toContain('656px');

    // The agent PTY is never resized to fit the browser: switching views sends
    // no keystroke/resize (no WebSocket opened in jsdom; nothing written back).
    expect(terminalWriteMock).not.toHaveBeenCalled();

    // Switch back to Activity: the files sidebar is restored.
    fireEvent.click(screen.getByTestId('center-view-tab-activity'));
    await waitFor(() => expect(screen.queryByTestId('task-details-files-panel')).not.toBeNull());
  });
});
